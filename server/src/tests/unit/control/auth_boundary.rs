//! Browser-origin and simple-request boundaries on the real control router.
use super::*;
use crate::store::{AppApiSettings, Store};
use axum::{body::Body, http::header, Router};
use tower::ServiceExt;

fn request(
    method: &str,
    path: &str,
    host: &str,
    origin: Option<&str>,
    fetch_site: Option<&str>,
) -> Request<Body> {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, host);
    if let Some(origin) = origin {
        builder = builder.header(header::ORIGIN, origin);
    }
    if let Some(site) = fetch_site {
        builder = builder.header("sec-fetch-site", site);
    }
    let mut request = builder.body(Body::empty()).unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo("127.0.0.1:5000".parse::<SocketAddr>().unwrap()));
    request
}

async fn test_app() -> (tempfile::TempDir, Store, Router) {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let service = super::super::test_support::service_for(store.clone(), directory.path());
    let app = super::super::api_router(service);
    (directory, store, app)
}

#[tokio::test]
async fn simple_cross_origin_post_cannot_regenerate_the_access_token() {
    let (_directory, store, app) = test_app().await;
    let before = store.access_token().await.unwrap();
    for (host, origin) in [
        ("evil.example:4000", "http://evil.example:4000"),
        ("localhost:4000", "http://localhost:4001"),
        ("127.0.0.1:4000", "http://127.0.0.1:4001"),
    ] {
        let response = app
            .clone()
            .oneshot(request(
                "POST",
                "/__byok-api__/api/settings/access-token/regenerate",
                host,
                Some(origin),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{host} {origin}");
    }
    assert_eq!(store.access_token().await.unwrap(), before);
    store.pool().close().await;
}

#[tokio::test]
async fn cross_site_metadata_without_origin_cannot_reach_a_handler() {
    let (_directory, store, app) = test_app().await;
    let response = app
        .clone()
        .oneshot(request(
            "POST",
            "/__byok-api__/api/harness/cursor/ca/initialize",
            "localhost:4000",
            None,
            Some("cross-site"),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    // Native CLI requests carry neither Origin nor fetch metadata.
    let response = app
        .oneshot(request(
            "GET",
            "/__byok-api__/api/settings/observability",
            "localhost:4000",
            None,
            None,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    store.pool().close().await;
}

#[tokio::test]
async fn app_api_forwards_only_after_the_same_origin_check() {
    let (_directory, store, app) = test_app().await;
    store
        .set_app_api_settings(AppApiSettings { enabled: true })
        .await
        .unwrap();
    let cross_origin = app
        .clone()
        .oneshot(request(
            "GET",
            "/byok/app/v1/settings/observability",
            "evil.example:4000",
            Some("http://evil.example:4000"),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(cross_origin.status(), StatusCode::FORBIDDEN);

    let local = app
        .oneshot(request(
            "GET",
            "/byok/app/v1/settings/observability",
            "localhost:4000",
            Some("http://localhost:4000"),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(local.status(), StatusCode::OK);
    store.pool().close().await;
}
