use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    Router,
};
use serde_json::{json, Value};
use tower::ServiceExt;

use crate::store::Store;

async fn request(router: &Router, method: &str, body: Value) -> (StatusCode, Value) {
    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri("/__byok-api__/api/settings/ports")
                .header("authorization", "Bearer test")
                .header("content-type", "application/json")
                .body(if method == "GET" {
                    Body::empty()
                } else {
                    Body::from(body.to_string())
                })
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn router(store: Store, root: &std::path::Path) -> Router {
    crate::control::api_router(super::super::test_support::service_for(store, root))
}

#[tokio::test]
async fn ports_real_router_two_clients_merge_disjoint_edits_from_same_snapshot() {
    for reverse in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let store = Store::connect("sqlite::memory:").await.unwrap();
        let app = router(store.clone(), root.path());
        assert_eq!(
            request(
                &app,
                "PATCH",
                json!({"proxy_port": 41001, "service_port": 41002})
            )
            .await,
            (
                StatusCode::OK,
                json!({"proxy_port": 41001, "service_port": 41002})
            )
        );
        // Both current clients read the same original snapshot, then each
        // sends only its edited field. No timing or sleep-based race guessing.
        let a = request(&app, "GET", Value::Null).await;
        let b = request(&app, "GET", Value::Null).await;
        assert_eq!(a, b);
        let (first, second, intermediate) = if reverse {
            (
                json!({"service_port": 42002}),
                json!({"proxy_port": 42001}),
                json!({"proxy_port": 41001, "service_port": 42002}),
            )
        } else {
            (
                json!({"proxy_port": 42001}),
                json!({"service_port": 42002}),
                json!({"proxy_port": 42001, "service_port": 41002}),
            )
        };
        assert_eq!(
            request(&app, "PATCH", first).await,
            (StatusCode::OK, intermediate)
        );
        let expected = json!({"proxy_port": 42001, "service_port": 42002});
        assert_eq!(
            request(&app, "PATCH", second).await,
            (StatusCode::OK, expected.clone())
        );
        assert_eq!(
            request(&app, "GET", Value::Null).await,
            (StatusCode::OK, expected)
        );
        assert_eq!(store.port_settings().await.unwrap().proxy_port, 42001);
        // Same-field edits intentionally use last-write-wins semantics.
        assert_eq!(
            request(&app, "PATCH", json!({"proxy_port": 0})).await,
            (
                StatusCode::OK,
                json!({"proxy_port": 0, "service_port": 42002})
            )
        );
        assert_eq!(
            request(&app, "PATCH", json!({"proxy_port": 65535})).await,
            (
                StatusCode::OK,
                json!({"proxy_port": 65535, "service_port": 42002})
            )
        );
    }
}

#[tokio::test]
async fn ports_real_router_simultaneous_clients_preserve_disjoint_updates() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let app = router(store.clone(), root.path());
    let (a, b) = tokio::join!(
        request(&app, "PATCH", json!({"proxy_port": 42001})),
        request(&app, "PATCH", json!({"service_port": 42002}))
    );
    assert_eq!(a.0, StatusCode::OK);
    assert_eq!(b.0, StatusCode::OK);
    assert_eq!(
        request(&app, "GET", Value::Null).await,
        (
            StatusCode::OK,
            json!({"proxy_port": 42001, "service_port": 42002})
        )
    );
}

#[tokio::test]
async fn ports_real_router_and_runtime_setters_preserve_other_field_in_both_orders() {
    for runtime_first in [false, true] {
        for runtime_proxy in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let store = Store::connect("sqlite::memory:").await.unwrap();
            let app = router(store.clone(), root.path());
            let patch = if runtime_proxy {
                json!({"service_port": 42002})
            } else {
                json!({"proxy_port": 42001})
            };
            let runtime = || async {
                if runtime_proxy {
                    store.set_proxy_port(42001).await.unwrap();
                } else {
                    store.set_service_port(42002).await.unwrap();
                }
            };
            if runtime_first {
                runtime().await;
            }
            let (status, saved) = request(&app, "PATCH", patch).await;
            assert_eq!(status, StatusCode::OK);
            if runtime_first {
                assert_eq!(saved, json!({"proxy_port": 42001, "service_port": 42002}));
            }
            if !runtime_first {
                runtime().await;
            }
            assert_eq!(
                request(&app, "GET", Value::Null).await,
                (
                    StatusCode::OK,
                    json!({"proxy_port": 42001, "service_port": 42002})
                )
            );
        }
    }
}

#[tokio::test]
async fn ports_real_router_rejects_put_empty_and_invalid_ports_without_writing() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let app = router(store.clone(), root.path());
    let initial = request(&app, "GET", Value::Null).await;
    assert_eq!(
        request(&app, "PUT", json!({"proxy_port": 1, "service_port": 2}))
            .await
            .0,
        StatusCode::METHOD_NOT_ALLOWED
    );
    assert_eq!(
        request(&app, "PATCH", json!({})).await.0,
        StatusCode::BAD_REQUEST
    );
    for body in [
        json!({"proxy_port": -1}),
        json!({"service_port": 65536}),
        json!({"proxy_port": 1.5}),
        json!({"service_port": "80"}),
        json!({"proxy_port": null, "service_port": 20}),
        json!({"unknown_port": 1}),
    ] {
        assert_eq!(
            request(&app, "PATCH", body.clone()).await.0,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{body}"
        );
        assert_eq!(request(&app, "GET", Value::Null).await, initial);
    }
    assert_eq!(store.port_settings().await.unwrap(), Default::default());
}
