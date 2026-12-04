use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

use super::*;

async fn fake_upstream(
    status: axum::http::StatusCode,
    body: Vec<u8>,
    calls: Arc<AtomicUsize>,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = axum::Router::new().fallback(move || {
        let calls = calls.clone();
        let body = body.clone();
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            (status, body)
        }
    });
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{address}"), server)
}

fn request(authorization: Option<&str>) -> Request<Body> {
    let mut builder = Request::post("/aiserver.v1.ServerConfigService/GetServerConfig");
    if let Some(authorization) = authorization {
        builder = builder.header(header::AUTHORIZATION, authorization);
    }
    builder.body(Body::empty()).unwrap()
}

async fn body(response: Response<Body>) -> Vec<u8> {
    axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec()
}

#[test]
fn forces_agent_cli_to_use_the_selected_legacy_endpoint() {
    let config = server_config();
    assert_eq!(config.http2_config, HTTP2_CONFIG_FORCE_ALL_DISABLED);
    assert_eq!(config.cli_sandbox_default_enabled, Some(true));
}

/// Walks the encoded proto and returns every field number it contains.
fn wire_tags(payload: &[u8]) -> Vec<u64> {
    let mut tags = Vec::new();
    let mut rest = payload;
    while !rest.is_empty() {
        let (key, consumed) = read_varint(rest);
        tags.push(key >> 3);
        rest = &rest[consumed..];
        let wire_type = key & 7;
        let len = match wire_type {
            0 => read_varint(rest).1,
            1 => 8,
            2 => {
                let (len, prefix) = read_varint(rest);
                let start = prefix;
                rest = &rest[start..];
                len as usize
            }
            5 => 4,
            other => panic!("unexpected wire type {other}"),
        };
        assert!(rest.len() >= len, "truncated field {key}");
        rest = &rest[len..];
    }
    tags
}

fn read_varint(bytes: &[u8]) -> (u64, usize) {
    let mut value = 0_u64;
    for (index, byte) in bytes.iter().enumerate() {
        value |= u64::from(byte & 0x7f) << (7 * index);
        if byte & 0x80 == 0 {
            return (value, index + 1);
        }
    }
    panic!("unterminated varint")
}

/// The local config is exactly the three fields this server implements.
/// Any official field added here would be invented data for a local account.
#[test]
fn local_config_contains_only_the_three_implemented_fields() {
    let payload = server_config().encode_to_vec();
    assert_eq!(wire_tags(&payload), vec![6, 7, 28]);
    assert_eq!(
        ServerConfigResponse::decode(payload.as_slice()).unwrap(),
        server_config()
    );
}

#[test]
fn official_config_without_http2_gets_the_field_without_reencoding_unknown_fields() {
    let mut official = ServerConfigResponse {
        config_version: "official-config".into(),
        http2_config: 0,
        cli_sandbox_default_enabled: None,
    }
    .encode_to_vec();
    official.extend_from_slice(&[0xa2, 0x06, 0x03, b'f', b'o', b'o']); // unknown field 100
    let mut expected = official.clone();
    expected.extend_from_slice(&[0x38, 0x01]);
    assert_eq!(normalize_official_config(&official).unwrap(), expected);
}

#[tokio::test]
async fn local_identity_serves_the_local_config_without_contacting_official() {
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let (address, server) = fake_upstream(
        axum::http::StatusCode::OK,
        b"official-config".to_vec(),
        calls.clone(),
    )
    .await;
    let proxy = proxy::CursorProxy::for_test(crate::network::NetworkClients::new(store), address);
    for authorization in [
        None,
        Some("Bearer ".to_owned()),
        Some(crate::local_app::local_cursor_authorization()),
    ] {
        let response = get(Extension(proxy.clone()), request(authorization.as_deref()))
            .await
            .unwrap();
        let config = ServerConfigResponse::decode(body(response).await.as_slice()).unwrap();
        assert_eq!(config.config_version, server_config().config_version);
        assert_eq!(config.http2_config, HTTP2_CONFIG_FORCE_ALL_DISABLED);
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    server.abort();
}

#[tokio::test]
async fn official_identity_forces_http1_and_preserves_unknown_config_fields() {
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let mut official = ServerConfigResponse {
        config_version: "official-config".into(),
        http2_config: 2,
        cli_sandbox_default_enabled: None,
    }
    .encode_to_vec();
    official.extend_from_slice(&[0x98, 0x06, 0x07]); // unknown field 99 = 7
    let (address, server) =
        fake_upstream(axum::http::StatusCode::OK, official.clone(), calls.clone()).await;
    let proxy = proxy::CursorProxy::for_test(crate::network::NetworkClients::new(store), address);
    let response = get(Extension(proxy), request(Some("Bearer real-account-token")))
        .await
        .unwrap();
    let payload = body(response).await;
    let config = ServerConfigResponse::decode(payload.as_slice()).unwrap();
    assert_eq!(config.config_version, "official-config");
    assert_eq!(config.http2_config, HTTP2_CONFIG_FORCE_ALL_DISABLED);
    assert_eq!(wire_tags(&payload), vec![6, 7, 99]);
    assert!(payload.ends_with(&[0x98, 0x06, 0x07]));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    server.abort();
}

#[tokio::test]
async fn official_config_failure_is_not_replaced_with_the_local_config() {
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let official_error = b"official config unavailable".to_vec();
    let (address, server) = fake_upstream(
        axum::http::StatusCode::SERVICE_UNAVAILABLE,
        official_error.clone(),
        calls.clone(),
    )
    .await;
    let proxy = proxy::CursorProxy::for_test(crate::network::NetworkClients::new(store), address);
    let response = get(Extension(proxy), request(Some("Bearer real-account-token")))
        .await
        .unwrap();
    assert_eq!(
        response.status(),
        axum::http::StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(body(response).await, official_error);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    server.abort();
}
