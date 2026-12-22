use std::time::Duration;

use axum::{
    body::{to_bytes, Body},
    http::{HeaderMap, Request, StatusCode},
    Router,
};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tower::ServiceExt;

use crate::model::{
    HeaderTarget, HeaderTargetMap, PreserveHeaderOp, PreserveHeaderOperation, SecretOperation,
    REDACTED_SECRET,
};
use crate::store::Store;

use super::super::test_support::service_for;
use super::{model_discovery_url, ModelDiscoveryInput};

fn discovery_input(base_url: String, api_key: SecretOperation) -> ModelDiscoveryInput {
    ModelDiscoveryInput {
        base_url,
        api_key,
        model_hash: None,
        custom_headers_enabled: false,
        custom_headers: HeaderTargetMap::new(),
    }
}

fn literal_headers(entries: &[(&str, &str)]) -> HeaderTargetMap {
    entries
        .iter()
        .map(|(name, value)| {
            (
                (*name).to_owned(),
                HeaderTarget::Literal((*value).to_owned()),
            )
        })
        .collect()
}

fn preserve_header(name: &str) -> (String, HeaderTarget) {
    (
        name.to_owned(),
        HeaderTarget::Preserve(PreserveHeaderOperation {
            op: PreserveHeaderOp::Preserve,
        }),
    )
}

async fn stored_model(
    store: &Store,
    base_url: String,
    use_full_url: bool,
    custom_headers: serde_json::Value,
) -> crate::model::ModelConfig {
    crate::model_catalog::test_support::create_model(
        store,
        &crate::model::ModelConfigInput {
            model_id: "model-a".into(),
            fast_model_id: String::new(),
            display_name: "Model A".into(),
            group_name: None,
            base_url,
            use_full_url,
            api_key: "stored-key".into(),
            tooltip_data: "Model A".into(),
            sort_order: 0,
            default_context: None,
            default_effort: None,
            effort_options: Vec::new(),
            context_options: Vec::new(),
            openai_endpoint: "/v1/responses".into(),
            openai_extra_params_enabled: false,
            openai_extra_params: json!({}),
            custom_headers_enabled: true,
            custom_headers,
            context_window_tokens: None,
            max_completion_tokens: None,
            supports_images: false,
        },
    )
    .await
    .unwrap()
}

async fn discovery_service() -> (tempfile::TempDir, Store, crate::control::ControlService) {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("discovery.db").display()
    ))
    .await
    .unwrap();
    let service = service_for(store.clone(), directory.path());
    (directory, store, service)
}

type CaptureReceiver = mpsc::UnboundedReceiver<HeaderMap>;

async fn capture_server() -> (
    std::net::SocketAddr,
    CaptureReceiver,
    tokio::task::JoinHandle<()>,
) {
    async fn models(
        axum::extract::State(sender): axum::extract::State<mpsc::UnboundedSender<HeaderMap>>,
        request: axum::extract::Request,
    ) -> axum::Json<Value> {
        sender.send(request.headers().clone()).unwrap();
        axum::Json(json!({ "data": [{ "id": "model-a" }] }))
    }
    let (sender, requests) = mpsc::unbounded_channel();
    let app = Router::new()
        .route("/custom/models", axum::routing::get(models))
        .route("/new/models", axum::routing::get(models))
        .route("/other/models", axum::routing::get(models))
        .with_state(sender);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (address, requests, server)
}

struct HeldServer {
    sender: mpsc::UnboundedSender<HeaderMap>,
    release: std::sync::Arc<tokio::sync::Notify>,
}

async fn held_server() -> (
    std::net::SocketAddr,
    CaptureReceiver,
    std::sync::Arc<tokio::sync::Notify>,
    tokio::task::JoinHandle<()>,
) {
    async fn models(
        axum::extract::State(state): axum::extract::State<std::sync::Arc<HeldServer>>,
        request: axum::extract::Request,
    ) -> axum::Json<Value> {
        state.sender.send(request.headers().clone()).unwrap();
        state.release.notified().await;
        axum::Json(json!({ "data": [{ "id": "model-a" }] }))
    }
    let (sender, requests) = mpsc::unbounded_channel();
    let release = std::sync::Arc::new(tokio::sync::Notify::new());
    let state = std::sync::Arc::new(HeldServer {
        sender,
        release: release.clone(),
    });
    let app = Router::new()
        .route("/custom/models", axum::routing::get(models))
        .with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (address, requests, release, server)
}

#[test]
fn model_discovery_url_appends_to_path() {
    let cases = [
        (
            "https://api.deepseek.com",
            "https://api.deepseek.com/v1/models",
        ),
        (
            "https://open.bigmodel.cn/api/proxy",
            "https://open.bigmodel.cn/api/proxy/v1/models",
        ),
        (
            "https://api.kimi.com/coding",
            "https://api.kimi.com/coding/v1/models",
        ),
        (
            "https://api.moonshot.cn/v1",
            "https://api.moonshot.cn/v1/models",
        ),
        (
            "https://ark.cn-beijing.volces.com/api/v3",
            "https://ark.cn-beijing.volces.com/api/v3/models",
        ),
        (
            "https://open.bigmodel.cn/api/coding/paas/v4/chat/completions",
            "https://open.bigmodel.cn/api/coding/paas/v4/models",
        ),
        (
            "https://example.com:8443/arbitrary/v1/chat/completions",
            "https://example.com:8443/arbitrary/v1/models",
        ),
    ];
    for (base, expected) in cases {
        assert_eq!(
            model_discovery_url(base).unwrap().as_str(),
            expected,
            "base: {base}"
        );
    }
}

#[test]
fn model_discovery_uses_one_deterministic_catalog_url() {
    for (base, expected) in [
        (
            "https://example.com/proxy",
            "https://example.com/proxy/v1/models",
        ),
        (
            "https://example.com/proxy/model",
            "https://example.com/proxy/model",
        ),
        (
            "https://example.com/proxy/Models",
            "https://example.com/proxy/Models",
        ),
        (
            "https://example.com/proxy/MODEL?old=1",
            "https://example.com/proxy/MODEL",
        ),
        (
            "https://example.com/proxy/models",
            "https://example.com/proxy/models",
        ),
        (
            "https://example.com/v1/responses",
            "https://example.com/v1/models",
        ),
    ] {
        assert_eq!(model_discovery_url(base).unwrap().as_str(), expected);
    }
}

#[tokio::test]
async fn openai_model_discovery_uses_an_explicit_catalog_url() {
    let app = Router::new().route(
        "/proxy/models",
        axum::routing::get(|| async { axum::Json(json!({ "data": [{ "id": "model-a" }] })) }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let models = super::openai_models_at(
        &reqwest::Client::builder().no_proxy().build().unwrap(),
        model_discovery_url(&format!("http://{address}/proxy/models")).unwrap(),
        "secret",
        &json!({}),
    )
    .await
    .unwrap();

    assert_eq!(models, vec!["model-a"]);
    server.abort();
}

#[tokio::test]
async fn model_discovery_uses_custom_user_agent_without_request_body() {
    type CapturedRequest = (axum::http::Method, axum::http::Uri, HeaderMap, bytes::Bytes);

    async fn models(
        axum::extract::State(sender): axum::extract::State<mpsc::UnboundedSender<CapturedRequest>>,
        request: axum::extract::Request,
    ) -> axum::Json<Value> {
        let (parts, body) = request.into_parts();
        let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
        sender
            .send((parts.method, parts.uri, parts.headers, body))
            .unwrap();
        axum::Json(json!({ "data": [{ "id": "model-a" }] }))
    }

    let (sender, mut requests) = mpsc::unbounded_channel();
    let app = Router::new()
        .route("/custom/models", axum::routing::get(models))
        .with_state(sender);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let (_root, _store, service) = discovery_service().await;
    let result = service
        .discover_models(&ModelDiscoveryInput {
            base_url: format!("http://{address}/custom/responses"),
            api_key: SecretOperation::Replace {
                value: "secret".into(),
            },
            model_hash: None,
            custom_headers_enabled: true,
            custom_headers: literal_headers(&[
                ("uSeR-aGeNt", "inherited-user-agent"),
                ("x-tenant", "tenant-a"),
            ]),
        })
        .await
        .unwrap();

    assert_eq!(result.models, vec!["model-a"]);
    let (method, uri, headers, body) = requests.recv().await.unwrap();
    assert_eq!(method, axum::http::Method::GET);
    // /custom/responses 剥掉端点段后是 /custom，发现地址为 /custom/models
    assert_eq!(uri.path(), "/custom/models");
    assert!(body.is_empty());
    assert_eq!(
        headers.get(axum::http::header::USER_AGENT).unwrap(),
        "inherited-user-agent"
    );
    assert_eq!(headers.get("x-tenant").unwrap(), "tenant-a");
    assert_eq!(
        headers.get(axum::http::header::AUTHORIZATION).unwrap(),
        "Bearer secret"
    );
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn discovery_preserves_stored_credentials_only_for_the_canonical_base_url() {
    let (address, mut requests, server) = capture_server().await;
    let base_url = format!("http://{address}/custom/responses");
    let (_root, store, service) = discovery_service().await;
    let created = stored_model(
        &store,
        base_url.clone(),
        false,
        json!({
            "X-Api-Key": "stored-header-value",
            "X-Tenant": "tenant-a",
            "X-Removed": "drop-me"
        }),
    )
    .await;

    let mut headers = literal_headers(&[("X-Tenant", "tenant-a")]);
    headers.extend([preserve_header("x-api-key")]);
    let input = ModelDiscoveryInput {
        base_url: format!("  HTTP://{address}/custom/responses/  "),
        api_key: SecretOperation::Preserve,
        model_hash: Some(created.model_hash.clone()),
        custom_headers_enabled: true,
        custom_headers: headers,
    };
    let result = service.discover_models(&input).await.unwrap();
    assert_eq!(result.models, vec!["model-a"]);
    let received = requests.recv().await.unwrap();
    assert_eq!(
        received.get(axum::http::header::AUTHORIZATION).unwrap(),
        "Bearer stored-key"
    );
    assert_eq!(received.get("x-api-key").unwrap(), "stored-header-value");
    assert_eq!(received.get("x-tenant").unwrap(), "tenant-a");
    assert!(received.get("x-removed").is_none());

    let changed_base_url = format!("http://{address}/other/responses");
    let rejected = service
        .discover_models(&ModelDiscoveryInput {
            base_url: changed_base_url.clone(),
            ..input.clone()
        })
        .await;
    assert!(
        matches!(rejected, Err(crate::Error::ModelValidation(_))),
        "{rejected:?}"
    );

    let missing_hash = service
        .discover_models(&ModelDiscoveryInput {
            model_hash: None,
            ..input
        })
        .await;
    assert!(
        matches!(missing_hash, Err(crate::Error::ModelValidation(_))),
        "{missing_hash:?}"
    );

    let missing_source = service
        .discover_models(&ModelDiscoveryInput {
            base_url: changed_base_url,
            model_hash: Some("missing-hash".into()),
            api_key: SecretOperation::Preserve,
            custom_headers_enabled: false,
            custom_headers: HeaderTargetMap::new(),
        })
        .await;
    assert!(
        matches!(missing_source, Err(crate::Error::ModelNotFound(_))),
        "{missing_source:?}"
    );
    assert!(
        requests.try_recv().is_err(),
        "rejected guards must not reach the network"
    );
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn discovery_validates_base_url_before_credential_and_header_operations() {
    let (_root, _store, service) = discovery_service().await;
    let cases = [
        ModelDiscoveryInput {
            base_url: "not-a-url".into(),
            api_key: SecretOperation::Clear,
            model_hash: None,
            custom_headers_enabled: false,
            custom_headers: HeaderTargetMap::new(),
        },
        ModelDiscoveryInput {
            base_url: "ftp://example.com/v1/responses".into(),
            api_key: SecretOperation::Replace {
                value: "fresh-key".into(),
            },
            model_hash: None,
            custom_headers_enabled: true,
            custom_headers: [preserve_header("X-New")].into_iter().collect(),
        },
    ];
    for input in cases {
        let error = service.discover_models(&input).await.unwrap_err();
        assert!(
            matches!(error, crate::Error::ModelValidation(_)),
            "{error:?}"
        );
        let message = error.to_string();
        assert!(
            message.contains("model request URL"),
            "malformed URL must take precedence, got: {message}"
        );
        assert!(!message.contains("cannot clear"), "{message}");
        assert!(!message.contains("source model"), "{message}");
    }
}

#[tokio::test]
async fn discovery_rejects_api_key_clear_and_treats_literal_redaction_marker_as_input() {
    let (address, mut requests, server) = capture_server().await;
    let (_root, _store, service) = discovery_service().await;
    let base_url = format!("http://{address}/custom/responses");

    let cleared = service
        .discover_models(&discovery_input(base_url.clone(), SecretOperation::Clear))
        .await;
    assert!(
        matches!(cleared, Err(crate::Error::ModelValidation(_))),
        "{cleared:?}"
    );
    for value in ["", "   "] {
        let empty = service
            .discover_models(&discovery_input(
                base_url.clone(),
                SecretOperation::Replace {
                    value: value.into(),
                },
            ))
            .await;
        assert!(
            matches!(empty, Err(crate::Error::ModelValidation(_))),
            "{empty:?}"
        );
    }
    assert!(requests.try_recv().is_err());

    let literal = ModelDiscoveryInput {
        base_url: base_url.clone(),
        api_key: SecretOperation::Replace {
            value: REDACTED_SECRET.into(),
        },
        model_hash: None,
        custom_headers_enabled: true,
        custom_headers: literal_headers(&[("X-Marker", REDACTED_SECRET)]),
    };
    let result = service.discover_models(&literal).await.unwrap();
    assert_eq!(result.models, vec!["model-a"]);
    let received = requests.recv().await.unwrap();
    assert_eq!(
        received.get(axum::http::header::AUTHORIZATION).unwrap(),
        &format!("Bearer {REDACTED_SECRET}")
    );
    assert_eq!(received.get("x-marker").unwrap(), REDACTED_SECRET);

    let missing_header = service
        .discover_models(&ModelDiscoveryInput {
            model_hash: Some("missing".into()),
            custom_headers_enabled: true,
            custom_headers: [preserve_header("X-New")].into_iter().collect(),
            ..literal
        })
        .await;
    assert!(
        matches!(missing_header, Err(crate::Error::ModelNotFound(_))),
        "{missing_header:?}"
    );
    assert!(requests.try_recv().is_err());
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn discovery_header_operations_preserve_replace_and_clear_sensitive_headers() {
    let (address, mut requests, server) = capture_server().await;
    let base_url = format!("http://{address}/custom/responses");
    let (_root, store, service) = discovery_service().await;
    let created = stored_model(
        &store,
        base_url.clone(),
        false,
        json!({
            "X-Api-Key": "stored-header-key",
            "X-Tenant": "tenant-a",
            "X-Old": "stored-old"
        }),
    )
    .await;

    let mut headers = HeaderTargetMap::new();
    headers.extend([preserve_header("x-api-key")]);
    headers.insert("X-New".into(), HeaderTarget::Literal("new-value".into()));
    headers.insert("X-Tenant".into(), HeaderTarget::Literal("tenant-b".into()));
    let result = service
        .discover_models(&ModelDiscoveryInput {
            base_url: base_url.clone(),
            api_key: SecretOperation::Preserve,
            model_hash: Some(created.model_hash.clone()),
            custom_headers_enabled: true,
            custom_headers: headers,
        })
        .await
        .unwrap();
    assert_eq!(result.models, vec!["model-a"]);
    let received = requests.recv().await.unwrap();
    assert_eq!(
        received.get(axum::http::header::AUTHORIZATION).unwrap(),
        "Bearer stored-key"
    );
    assert_eq!(received.get("x-api-key").unwrap(), "stored-header-key");
    assert_eq!(received.get("x-new").unwrap(), "new-value");
    assert_eq!(received.get("x-tenant").unwrap(), "tenant-b");
    assert!(
        received.get("x-old").is_none(),
        "omitted stored headers are cleared"
    );

    // A changed URL rejects a preserved sensitive header, but ordinary header
    // preserve does not bind to the URL.
    let mut changed_url_headers = HeaderTargetMap::new();
    changed_url_headers.extend([preserve_header("x-api-key")]);
    let rejected = service
        .discover_models(&ModelDiscoveryInput {
            base_url: format!("http://{address}/other/responses"),
            api_key: SecretOperation::Replace {
                value: "fresh-key".into(),
            },
            model_hash: Some(created.model_hash.clone()),
            custom_headers_enabled: true,
            custom_headers: changed_url_headers,
        })
        .await;
    assert!(
        matches!(rejected, Err(crate::Error::ModelValidation(_))),
        "{rejected:?}"
    );

    let ordinary_headers = [preserve_header("X-Tenant")].into_iter().collect();
    let result = service
        .discover_models(&ModelDiscoveryInput {
            base_url: format!("http://{address}/other/responses"),
            api_key: SecretOperation::Replace {
                value: "fresh-key".into(),
            },
            model_hash: Some(created.model_hash.clone()),
            custom_headers_enabled: true,
            custom_headers: ordinary_headers,
        })
        .await
        .unwrap();
    assert_eq!(result.models, vec!["model-a"]);
    let received = requests.recv().await.unwrap();
    assert_eq!(
        received.get(axum::http::header::AUTHORIZATION).unwrap(),
        "Bearer fresh-key"
    );
    assert_eq!(received.get("x-tenant").unwrap(), "tenant-a");
    assert!(received.get("x-new").is_none());

    let missing_header = [preserve_header("X-Missing")].into_iter().collect();
    let rejected = service
        .discover_models(&ModelDiscoveryInput {
            base_url,
            api_key: SecretOperation::Replace {
                value: "fresh-key".into(),
            },
            model_hash: Some(created.model_hash.clone()),
            custom_headers_enabled: true,
            custom_headers: missing_header,
        })
        .await;
    assert!(
        matches!(rejected, Err(crate::Error::ModelValidation(_))),
        "{rejected:?}"
    );

    let invalid = service
        .discover_models(&ModelDiscoveryInput {
            base_url: format!("http://{address}/custom/responses"),
            api_key: SecretOperation::Replace {
                value: "fresh-key".into(),
            },
            model_hash: None,
            custom_headers_enabled: true,
            custom_headers: [(
                "Bad Header".into(),
                HeaderTarget::Literal("secret-value".into()),
            )]
            .into_iter()
            .collect(),
        })
        .await
        .unwrap_err();
    let message = invalid.to_string();
    assert!(
        matches!(invalid, crate::Error::ModelValidation(_)),
        "{message}"
    );
    assert!(!message.contains("secret-value"), "{message}");
    assert!(requests.try_recv().is_err());
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn discovery_ignores_disabled_headers_before_url_guard() {
    let (address, mut requests, server) = capture_server().await;
    let (_root, store, service) = discovery_service().await;
    let created = stored_model(
        &store,
        format!("http://{address}/custom/responses"),
        true,
        json!({
            "Authorization": "Bearer stored-header",
            "X-Tenant": "tenant-a"
        }),
    )
    .await;
    let ignored_headers: HeaderTargetMap = [
        preserve_header("Authorization"),
        (
            "Bad Header".into(),
            HeaderTarget::Literal("never-sent".into()),
        ),
    ]
    .into_iter()
    .collect();

    let allowed = service
        .discover_models(&ModelDiscoveryInput {
            base_url: format!("http://{address}/new/responses"),
            api_key: SecretOperation::Replace {
                value: "fresh-key".into(),
            },
            model_hash: Some(created.model_hash.clone()),
            custom_headers_enabled: false,
            custom_headers: ignored_headers.clone(),
        })
        .await
        .unwrap();
    assert_eq!(allowed.models, vec!["model-a"]);
    let received = requests.recv().await.unwrap();
    assert_eq!(
        received.get(axum::http::header::AUTHORIZATION).unwrap(),
        "Bearer fresh-key"
    );
    assert!(received.get("x-tenant").is_none());
    assert!(received.get("bad header").is_none());

    let rejected = service
        .discover_models(&ModelDiscoveryInput {
            base_url: format!("http://{address}/other/responses"),
            api_key: SecretOperation::Preserve,
            model_hash: Some(created.model_hash.clone()),
            custom_headers_enabled: false,
            custom_headers: ignored_headers,
        })
        .await;
    assert!(
        matches!(rejected, Err(crate::Error::ModelValidation(_))),
        "{rejected:?}"
    );
    assert!(requests.try_recv().is_err());
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn discovery_guard_keeps_query_and_full_url_trailing_slash_significant() {
    let (_root, store, service) = discovery_service().await;
    let query_source = stored_model(
        &store,
        "https://api.example.com/v1/responses?route=a/".into(),
        false,
        json!({}),
    )
    .await;
    let catalog = service.catalog();
    let empty = HeaderTargetMap::new();

    let rejected = catalog
        .resolve_discovery_credentials(
            Some(&query_source.model_hash),
            "https://api.example.com/v1/responses?route=a",
            &SecretOperation::Preserve,
            false,
            &empty,
        )
        .await;
    assert!(
        matches!(rejected, Err(crate::Error::ModelValidation(_))),
        "{rejected:?}"
    );
    assert!(catalog
        .resolve_discovery_credentials(
            Some(&query_source.model_hash),
            "  HTTPS://API.EXAMPLE.COM:443/v1/responses/?route=a/  ",
            &SecretOperation::Preserve,
            false,
            &empty,
        )
        .await
        .is_ok());

    let full_url = stored_model(
        &store,
        "https://api.example.com/v1/responses/".into(),
        true,
        json!({}),
    )
    .await;
    let rejected = catalog
        .resolve_discovery_credentials(
            Some(&full_url.model_hash),
            "https://api.example.com/v1/responses",
            &SecretOperation::Preserve,
            false,
            &empty,
        )
        .await;
    assert!(
        matches!(rejected, Err(crate::Error::ModelValidation(_))),
        "{rejected:?}"
    );
    assert!(catalog
        .resolve_discovery_credentials(
            Some(&full_url.model_hash),
            "  HTTPS://API.EXAMPLE.COM:443/v1/responses/  ",
            &SecretOperation::Preserve,
            false,
            &empty,
        )
        .await
        .is_ok());
}

#[tokio::test]
async fn discovery_resolution_waits_for_held_gate_and_network_runs_outside_gate() {
    let (address, mut requests, release, server) = held_server().await;
    let base_url = format!("http://{address}/custom/responses");
    let (_root, store, service) = discovery_service().await;
    let created = stored_model(
        &store,
        base_url.clone(),
        false,
        json!({ "X-Api-Key": "stored-header" }),
    )
    .await;
    let mut headers = HeaderTargetMap::new();
    headers.extend([preserve_header("X-Api-Key")]);
    let input = ModelDiscoveryInput {
        base_url,
        api_key: SecretOperation::Preserve,
        model_hash: Some(created.model_hash.clone()),
        custom_headers_enabled: true,
        custom_headers: headers,
    };

    let gate = service.plugins.lock_model_writes().await;
    let mut waiting = Box::pin(service.discover_models(&input));
    assert!(
        futures_util::poll!(waiting.as_mut()).is_pending(),
        "preserved credentials must wait for the shared gate"
    );
    drop(gate);
    let request = requests.recv();
    tokio::pin!(request);
    let headers = tokio::select! {
        headers = &mut request => headers.unwrap(),
        result = &mut waiting => panic!("discovery completed before the held network request: {result:?}"),
    };
    let mut acquire = Box::pin(service.plugins.lock_model_writes());
    assert!(
        futures_util::poll!(acquire.as_mut()).is_ready(),
        "the shared gate must be released before the discovery network call"
    );
    drop(acquire);
    release.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(5), waiting)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result.models, vec!["model-a"]);
    assert_eq!(
        headers.get(axum::http::header::AUTHORIZATION).unwrap(),
        "Bearer stored-key"
    );
    assert_eq!(headers.get("x-api-key").unwrap(), "stored-header");
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn discovery_without_preserve_never_takes_the_shared_gate() {
    let (address, _requests, server) = capture_server().await;
    let (_root, _store, service) = discovery_service().await;
    let gate = service.plugins.lock_model_writes().await;
    let input = discovery_input(
        format!("http://{address}/custom/responses"),
        SecretOperation::Replace {
            value: "fresh-key".into(),
        },
    );
    let result = tokio::time::timeout(Duration::from_secs(5), service.discover_models(&input))
        .await
        .expect("replacement-only discovery must not wait for the shared gate")
        .unwrap();
    assert_eq!(result.models, vec!["model-a"]);
    drop(gate);
    server.abort();
    let _ = server.await;
}

async fn discover_request(router: Router, body: Value) -> (StatusCode, Value) {
    let response = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/__byok-api__/api/models/discover")
                .header("authorization", "Bearer test")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn discovery_http_contract_uses_explicit_operations_and_structured_errors() {
    let (address, mut requests, server) = capture_server().await;
    let base_url = format!("http://{address}/custom/responses");
    let (_root, store, service) = discovery_service().await;
    let created = stored_model(
        &store,
        base_url.clone(),
        false,
        json!({ "X-Api-Key": "stored-header" }),
    )
    .await;
    let router = crate::control::api_router(service.clone());

    let (status, body) = discover_request(
        router.clone(),
        json!({
            "base_url": base_url,
            "api_key": {"op": "preserve"},
            "model_hash": created.model_hash,
            "custom_headers_enabled": true,
            "custom_headers": {"X-Api-Key": {"op": "preserve"}}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({ "models": ["model-a"] }));
    let received = requests.recv().await.unwrap();
    assert_eq!(
        received.get(axum::http::header::AUTHORIZATION).unwrap(),
        "Bearer stored-key"
    );
    assert_eq!(received.get("x-api-key").unwrap(), "stored-header");

    for (label, payload, expected_status, expected_code) in [
        (
            "legacy string secret",
            json!({
                "base_url": base_url,
                "api_key": "sk-legacy-secret",
                "model_hash": null,
                "custom_headers_enabled": false,
                "custom_headers": {}
            }),
            StatusCode::BAD_REQUEST,
            "invalid_argument",
        ),
        (
            "unknown type field",
            json!({
                "base_url": base_url,
                "api_key": {"op": "replace", "value": "fresh-key"},
                "model_hash": null,
                "custom_headers_enabled": false,
                "custom_headers": {},
                "type": "openai"
            }),
            StatusCode::BAD_REQUEST,
            "invalid_argument",
        ),
        (
            "api key clear",
            json!({
                "base_url": base_url,
                "api_key": {"op": "clear"},
                "model_hash": null,
                "custom_headers_enabled": false,
                "custom_headers": {}
            }),
            StatusCode::BAD_REQUEST,
            "invalid_argument",
        ),
        (
            "missing preserve source hash",
            json!({
                "base_url": base_url,
                "api_key": {"op": "preserve"},
                "model_hash": null,
                "custom_headers_enabled": false,
                "custom_headers": {}
            }),
            StatusCode::BAD_REQUEST,
            "invalid_argument",
        ),
        (
            "missing source model",
            json!({
                "base_url": base_url,
                "api_key": {"op": "preserve"},
                "model_hash": "missing-hash",
                "custom_headers_enabled": false,
                "custom_headers": {}
            }),
            StatusCode::NOT_FOUND,
            "not_found",
        ),
    ] {
        let (status, body) = discover_request(router.clone(), payload).await;
        assert_eq!(status, expected_status, "{label}: {body}");
        assert_eq!(body["code"], expected_code, "{label}: {body}");
        assert!(
            !body.to_string().contains("sk-legacy-secret"),
            "{label}: error must not echo secrets: {body}"
        );
    }
    assert!(requests.try_recv().is_err());
    server.abort();
    let _ = server.await;
    service.plugins.shutdown().await.unwrap();
}
