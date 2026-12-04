use super::*;
use crate::{local_app, network::NetworkClients, store::Store};
use axum::{
    body::to_bytes,
    extract::State,
    http::{header, HeaderMap, StatusCode},
    routing::post,
    Router,
};
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

const OFFICIAL_AUTHORIZATION: &str = "Bearer official-account-token";

#[derive(Clone)]
struct Captured {
    path: String,
    headers: HeaderMap,
    body: Vec<u8>,
}

#[derive(Clone)]
struct UpstreamState {
    status: StatusCode,
    reply: Vec<u8>,
    captures: Arc<Mutex<Vec<Captured>>>,
}

async fn capture(
    State(state): State<UpstreamState>,
    request: Request<Body>,
) -> (StatusCode, Vec<u8>) {
    let (parts, body) = request.into_parts();
    let body = to_bytes(body, 4096).await.unwrap().to_vec();
    state.captures.lock().unwrap().push(Captured {
        path: parts.uri.path().to_owned(),
        headers: parts.headers,
        body,
    });
    (state.status, state.reply)
}

async fn bootstrap_exchange(
    status: StatusCode,
    reply: Vec<u8>,
    authorization: Option<&str>,
    request_body: Vec<u8>,
) -> (Result<Response<Body>>, Vec<Captured>) {
    let captures = Arc::new(Mutex::new(Vec::new()));
    let state = UpstreamState {
        status,
        reply,
        captures: captures.clone(),
    };
    let app = Router::new()
        .route(BOOTSTRAP_STATSIG_PATH, post(capture))
        .with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let cancellation = CancellationToken::new();
    let stop = cancellation.clone();
    let server = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(stop.cancelled_owned())
            .await
            .unwrap();
    });
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let proxy = proxy::CursorProxy::for_test(
        NetworkClients::new(store.clone()),
        format!("http://{address}"),
    );
    let mut request = Request::post(BOOTSTRAP_STATSIG_PATH);
    if let Some(authorization) = authorization {
        request = request.header(header::AUTHORIZATION, authorization);
    }
    let result = bootstrap_statsig(
        Extension(proxy),
        request.body(Body::from(request_body)).unwrap(),
    )
    .await;
    cancellation.cancel();
    server.await.unwrap();
    store.pool.close().await;
    let captures = captures.lock().unwrap().clone();
    (result, captures)
}

async fn bootstrap_reply(status: StatusCode, body: Vec<u8>) -> Result<Response<Body>> {
    bootstrap_exchange(status, body, Some(OFFICIAL_AUTHORIZATION), Vec::new())
        .await
        .0
}

#[tokio::test]
async fn local_token_bootstrap_is_refused_before_any_upstream_call() {
    let local_authorization = local_app::local_cursor_authorization();
    let (result, captures) = bootstrap_exchange(
        StatusCode::OK,
        BootstrapStatsigResponse {
            config: json!({"hash_used":"none","has_updates":true,"feature_gates":{}}).to_string(),
            generated_at_ms: 1,
        }
        .encode_to_vec(),
        Some(&local_authorization),
        b"\x08\x01".to_vec(),
    )
    .await;
    let response = result.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/plain; charset=utf-8"
    );
    let expected = format!(
        "BYOK local mock does not proxy Cursor analytics endpoint: {BOOTSTRAP_STATSIG_PATH}"
    );
    assert_eq!(
        to_bytes(response.into_body(), 4096).await.unwrap().as_ref(),
        expected.as_bytes()
    );
    assert!(
        captures.is_empty(),
        "a local token must not reach the upstream"
    );
}

#[tokio::test]
async fn anonymous_bootstrap_is_refused_before_any_upstream_call() {
    let (result, captures) = bootstrap_exchange(StatusCode::OK, Vec::new(), None, Vec::new()).await;
    let response = result.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/plain; charset=utf-8"
    );
    assert!(
        captures.is_empty(),
        "an anonymous request must not reach the upstream"
    );
}

#[tokio::test]
async fn unauthorized_bootstrap_keeps_failure_status_and_body() {
    let response = bootstrap_reply(StatusCode::UNAUTHORIZED, b"authorization required".to_vec())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        to_bytes(response.into_body(), 1024).await.unwrap(),
        "authorization required"
    );
}

#[tokio::test]
async fn malformed_success_does_not_become_a_synthetic_bootstrap() {
    use axum::response::IntoResponse;
    for body in [
        b"not a protobuf".to_vec(),
        BootstrapStatsigResponse {
            config: "{".into(),
            generated_at_ms: 123,
        }
        .encode_to_vec(),
    ] {
        let response = bootstrap_reply(StatusCode::OK, body)
            .await
            .unwrap_err()
            .into_response();
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        let body = to_bytes(response.into_body(), 4096).await.unwrap();
        let error: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(error["code"], "unavailable");
    }
}

#[tokio::test]
async fn non_object_roots_and_invalid_known_hash_gates_are_bad_gateway() {
    use axum::response::IntoResponse;
    for config in [
        "[]",
        "\"x\"",
        "42",
        "null",
        "true",
        r#"{"hash_used":"none","feature_gates":[]}"#,
    ] {
        let message = BootstrapStatsigResponse {
            config: config.into(),
            generated_at_ms: 123,
        };
        let response = bootstrap_reply(StatusCode::OK, message.encode_to_vec())
            .await
            .unwrap_err()
            .into_response();
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY, "{config}");
        let body = to_bytes(response.into_body(), 4096).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap()["code"],
            "unavailable"
        );
    }
}

#[tokio::test]
async fn unavailable_bootstrap_returns_error_instead_of_successful_empty_gates() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let upstream_failure = tokio::spawn(async move {
        let (connection, _) =
            tokio::time::timeout(std::time::Duration::from_secs(3), listener.accept())
                .await
                .expect("bootstrap must connect to its upstream")
                .unwrap();
        drop(connection);
    });
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let proxy = proxy::CursorProxy::for_test(
        NetworkClients::new(store.clone()),
        format!("http://{address}"),
    );
    let result = bootstrap_statsig(
        Extension(proxy),
        Request::post(BOOTSTRAP_STATSIG_PATH)
            .header(header::AUTHORIZATION, OFFICIAL_AUTHORIZATION)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert!(result.is_err());
    upstream_failure.await.unwrap();
    store.pool.close().await;
}

#[tokio::test]
async fn empty_gate_set_is_a_valid_upstream_update() {
    let request_body = b"\x08\x01".to_vec();
    let (result, captures) = bootstrap_exchange(
        StatusCode::OK,
        BootstrapStatsigResponse {
            config: json!({"hash_used":"none","has_updates":true,"feature_gates":{}}).to_string(),
            generated_at_ms: 123,
        }
        .encode_to_vec(),
        Some(OFFICIAL_AUTHORIZATION),
        request_body.clone(),
    )
    .await;
    let response = result.unwrap();
    let decoded =
        BootstrapStatsigResponse::decode(to_bytes(response.into_body(), 4096).await.unwrap())
            .unwrap();
    let config: Value = serde_json::from_str(&decoded.config).unwrap();
    assert_eq!(config["feature_gates"]["nal_agent_retries"]["value"], true);
    assert_eq!(
        config["feature_gates"]["agent_host_local_loop"]["value"],
        false
    );
    assert_eq!(config["feature_gates"]["cursor_agent_host"]["value"], false);
    assert_eq!(
        config["feature_gates"]["nal_websocket_client"]["value"],
        false
    );
    assert_eq!(config["feature_gates"]["long_running_jobs"]["value"], true);
    assert_eq!(config["feature_gates"]["desktop_bridge"]["value"], true);
    assert_eq!(
        config["feature_gates"]["agent_context_injection"]["value"],
        true
    );
    assert_eq!(
        config["feature_gates"]["subagent_support_interrupt"]["value"],
        true
    );
    assert_eq!(captures.len(), 1);
    assert_eq!(captures[0].path, BOOTSTRAP_STATSIG_PATH);
    assert_eq!(
        captures[0].headers[header::AUTHORIZATION],
        OFFICIAL_AUTHORIZATION
    );
    assert_eq!(captures[0].body, request_body);
}

#[tokio::test]
async fn non_local_bearer_candidates_are_forwarded_as_official_without_validation() {
    // `cursor_identity` only recognizes the injected local token. Any other
    // non-empty Bearer candidate is forwarded for the upstream to accept or
    // reject; no JWT signature, issuer, or expiry validation happens locally.
    for authorization in ["Bearer x", "Bearer a.b.c", "Bearer a b"] {
        let request_body = b"\x08\x01".to_vec();
        let (result, captures) = bootstrap_exchange(
            StatusCode::OK,
            BootstrapStatsigResponse {
                config: json!({
                    "hash_used": "none",
                    "has_updates": true,
                    "feature_gates": {},
                })
                .to_string(),
                generated_at_ms: 7,
            }
            .encode_to_vec(),
            Some(authorization),
            request_body.clone(),
        )
        .await;
        let response = result.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{authorization}");
        assert_eq!(captures.len(), 1, "{authorization}");
        assert_eq!(captures[0].path, BOOTSTRAP_STATSIG_PATH);
        assert_eq!(captures[0].headers[header::AUTHORIZATION], authorization);
        assert_eq!(captures[0].body, request_body);
    }
}

#[tokio::test]
async fn no_update_bootstrap_is_preserved_byte_for_byte() {
    let message = BootstrapStatsigResponse {
        config: json!({"has_updates":false,"feature_gates":{}}).to_string(),
        generated_at_ms: 123,
    };
    let body = message.encode_to_vec();
    let response = bootstrap_reply(StatusCode::OK, body.clone()).await.unwrap();
    assert_eq!(to_bytes(response.into_body(), 4096).await.unwrap(), body);
}

#[tokio::test]
async fn valid_upstream_update_keeps_existing_gates_and_selects_renderer_tasks() {
    let message = BootstrapStatsigResponse {
        config: json!({"hash_used":"djb2","has_updates":true,"feature_gates":{"existing":{"value":true}}}).to_string(),
        generated_at_ms: 123,
    };
    let response = bootstrap_reply(StatusCode::OK, message.encode_to_vec())
        .await
        .unwrap();
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    let decoded = BootstrapStatsigResponse::decode(body).unwrap();
    let config: Value = serde_json::from_str(&decoded.config).unwrap();
    assert_eq!(decoded.generated_at_ms, 123);
    assert_eq!(config["feature_gates"]["existing"]["value"], true);
    assert_eq!(config["feature_gates"]["101914982"]["value"], true);
    assert_eq!(config["feature_gates"]["2516219691"]["value"], false);
    assert_eq!(config["feature_gates"]["1967931573"]["value"], false);
    assert_eq!(config["feature_gates"]["119294905"]["value"], true);
    assert_eq!(config["feature_gates"]["552075513"]["value"], true);
    assert_eq!(config["feature_gates"]["3243374860"]["value"], true);
    assert_eq!(config["feature_gates"]["3029184397"]["value"], true);
}

#[test]
fn retry_gate_uses_plain_and_client_hash_keys_without_losing_other_gates() {
    for (hash, expected) in [("none", "nal_agent_retries"), ("djb2", "101914982")] {
        let mut config = json!({"hash_used":hash,"feature_gates":{"existing":{"value":true}}});
        enable_agent_retries(&mut config).unwrap();
        assert_eq!(config["feature_gates"][expected]["value"], true);
        assert_eq!(config["feature_gates"]["existing"]["value"], true);
        assert_eq!(config["feature_gates"].as_object().unwrap().len(), 2);
    }
}

#[tokio::test]
async fn unknown_hash_scheme_preserves_the_complete_upstream_bytes() {
    let message = BootstrapStatsigResponse {
        config: r#"{ "hash_used":"sha256", "feature_gates":{"opaque-key":{"value":true}}, "unknown":{"future":42} }"#.into(),
        generated_at_ms: 123,
    };
    let body = message.encode_to_vec();
    let response = bootstrap_reply(StatusCode::OK, body.clone()).await.unwrap();
    assert_eq!(to_bytes(response.into_body(), 4096).await.unwrap(), body);
}
