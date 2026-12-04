use super::*;
use axum::{routing::post, Router};
use std::sync::atomic::{AtomicUsize, Ordering};
use tower::ServiceExt;

#[tokio::test]
async fn browser_origin_is_checked_before_a_write_reaches_the_handler() {
    let writes = Arc::new(AtomicUsize::new(0));
    let captured = writes.clone();
    let app = Router::new()
        .route(
            "/write",
            post(move || {
                let writes = captured.clone();
                async move {
                    writes.fetch_add(1, Ordering::SeqCst);
                    StatusCode::NO_CONTENT
                }
            }),
        )
        .layer(axum::middleware::from_fn_with_state(
            AccessToken::new("secret".into(), AccessTokenSource::Generated),
            require,
        ));
    for (origin, expected) in [
        (Some("https://attacker.example"), StatusCode::FORBIDDEN),
        (Some("https://127.0.0.1:4000"), StatusCode::NO_CONTENT),
        (Some("http://127.0.0.1:4001"), StatusCode::FORBIDDEN),
        (Some("null"), StatusCode::FORBIDDEN),
        (Some("http://127.0.0.1:4000"), StatusCode::NO_CONTENT),
        (None, StatusCode::NO_CONTENT),
    ] {
        let mut request = Request::builder()
            .method("POST")
            .uri("/write")
            .header(header::HOST, "127.0.0.1:4000");
        if let Some(origin) = origin {
            request = request.header(header::ORIGIN, origin);
        }
        let mut request = request.body(Body::empty()).unwrap();
        request
            .extensions_mut()
            .insert(ConnectInfo("127.0.0.1:5000".parse::<SocketAddr>().unwrap()));
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), expected, "origin={origin:?}");
    }
    assert_eq!(writes.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn browser_cross_origin_cannot_read_loopback_credentials() {
    let app = Router::new()
        .route(
            "/token",
            axum::routing::get(|| async { StatusCode::NO_CONTENT }),
        )
        .layer(axum::middleware::from_fn_with_state(
            AccessToken::new("secret".into(), AccessTokenSource::Generated),
            require,
        ));
    let request = Request::builder()
        .uri("/token")
        .header(header::HOST, "localhost:4000")
        .header(header::ORIGIN, "http://localhost:4001")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.oneshot(request).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn real_api_rejects_rebinding_authority_even_from_loopback_without_mutating_settings() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect("sqlite::memory:").await.unwrap();
    store.set_detailed_logging(false).await.unwrap();
    let service = super::super::test_support::service_for(store.clone(), directory.path());
    let app = super::super::api_router(service);
    for origin in [Some("http://evil.example:4000"), None] {
        for method in ["GET", "PUT"] {
            let mut request = Request::builder()
                .method(method)
                .uri("/__byok-api__/api/settings/observability")
                .header(header::HOST, "evil.example:4000")
                .header("sec-fetch-site", "same-origin")
                .header("x-forwarded-host", "127.0.0.1:4000")
                .header("forwarded", "host=localhost:4000;proto=http")
                .header(header::CONTENT_TYPE, "application/json");
            if let Some(origin) = origin {
                request = request.header(header::ORIGIN, origin);
            }
            let mut request = request.body(Body::from(r#"{"detailed":true}"#)).unwrap();
            request
                .extensions_mut()
                .insert(ConnectInfo("127.0.0.1:5000".parse::<SocketAddr>().unwrap()));
            assert_eq!(
                app.clone().oneshot(request).await.unwrap().status(),
                StatusCode::FORBIDDEN
            );
            assert!(!store.detailed_logging().await.unwrap());
        }
    }
    for (host, origin, peer, token, status) in [
        (
            "127.0.0.1:4000",
            "http://127.0.0.1:4000",
            "127.0.0.1:5000",
            None,
            StatusCode::OK,
        ),
        (
            "[::1]:4000",
            "http://[::1]:4000",
            "[::1]:5000",
            None,
            StatusCode::OK,
        ),
        (
            "console.example",
            "https://console.example",
            "127.0.0.1:5000",
            Some("Bearer test"),
            StatusCode::OK,
        ),
        (
            "console.example",
            "https://console.example",
            "192.0.2.1:5000",
            None,
            StatusCode::UNAUTHORIZED,
        ),
        (
            "console.example",
            "https://console.example",
            "192.0.2.1:5000",
            Some("Bearer test"),
            StatusCode::OK,
        ),
    ] {
        let mut request = Request::builder()
            .uri("/__byok-api__/api/settings/access-token")
            .header(header::HOST, host)
            .header(header::ORIGIN, origin);
        if let Some(token) = token {
            request = request.header(header::AUTHORIZATION, token);
        }
        let mut request = request.body(Body::empty()).unwrap();
        request
            .extensions_mut()
            .insert(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
        assert_eq!(
            app.clone().oneshot(request).await.unwrap().status(),
            status,
            "{host} {peer}"
        );
    }
    store.pool().close().await;
}

#[tokio::test]
async fn native_capability_requires_a_real_local_peer_and_literal_local_authority() {
    let router = Router::new()
        .route("/native", post(|| async { StatusCode::NO_CONTENT }))
        .layer(axum::middleware::from_fn(require_local));
    for (host, peer, status) in [
        ("127.0.0.1:4000", "127.0.0.1:5000", StatusCode::NO_CONTENT),
        ("evil.example:4000", "127.0.0.1:5000", StatusCode::FORBIDDEN),
        ("127.0.0.1:4000", "192.0.2.1:5000", StatusCode::FORBIDDEN),
    ] {
        let mut request = Request::builder()
            .method("POST")
            .uri("/native")
            .header(header::HOST, host)
            .header(header::ORIGIN, format!("http://{host}"))
            .header(header::AUTHORIZATION, "Bearer test")
            .body(Body::empty())
            .unwrap();
        request
            .extensions_mut()
            .insert(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
        assert_eq!(
            router.clone().oneshot(request).await.unwrap().status(),
            status
        );
    }
}
