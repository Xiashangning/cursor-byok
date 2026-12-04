use super::*;
use axum::{routing::get, Json, Router};

async fn endpoint(app: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/models", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, task)
}

#[tokio::test]
async fn discovery_reports_http_status_before_decoding_html() {
    let (url, task) = endpoint(Router::new().route(
        "/models",
        get(|| async {
            (
                axum::http::StatusCode::BAD_GATEWAY,
                "<html>upstream unavailable</html>",
            )
        }),
    ))
    .await;
    let error = openai_models_at(
        &reqwest::Client::builder().no_proxy().build().unwrap(),
        url.parse().unwrap(),
        "",
        &serde_json::json!({}),
    )
    .await
    .unwrap_err();
    task.abort();
    let _ = task.await;
    let message = error.to_string();
    assert!(message.contains("502"), "{message}");
    assert!(message.contains("upstream unavailable"), "{message}");
}

#[tokio::test]
async fn anthropic_discovery_rejects_repeated_and_cyclic_cursors() {
    for cursors in [vec!["same", "same"], vec!["a", "b", "a"]] {
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observed = calls.clone();
        let limit = cursors.len();
        let (url, task) =
            endpoint(Router::new().route(
                "/models",
                get(move || {
                    let index = observed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let cursor = cursors[index.min(cursors.len() - 1)];
                    async move {
                        Json(serde_json::json!({"data": [], "has_more": true, "last_id": cursor}))
                    }
                }),
            ))
            .await;
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            anthropic_models_at(
                &reqwest::Client::builder().no_proxy().build().unwrap(),
                url.parse().unwrap(),
                "",
                &serde_json::json!({}),
            ),
        )
        .await;
        task.abort();
        let _ = task.await;
        let error = result.expect("cursor loop must terminate").unwrap_err();
        assert!(error.to_string().contains("cursor"), "{error}");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), limit);
    }
}

#[tokio::test]
async fn discovery_does_not_probe_an_alternate_endpoint_after_failure() {
    let alternate_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let observed = alternate_calls.clone();
    let app = Router::new()
        .route(
            "/v1/models",
            get(|| async { (axum::http::StatusCode::BAD_GATEWAY, "primary failed") }),
        )
        .route(
            "/models",
            get(move || {
                observed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                async { Json(serde_json::json!({"data": ["alternate"]})) }
            }),
        );
    let (url, task) = endpoint(app).await;
    let base = url.trim_end_matches("/models");
    let result = discover_models_from_endpoint(
        &reqwest::Client::builder().no_proxy().build().unwrap(),
        ProviderType::OpenAiResponses,
        base,
        "",
        &serde_json::json!({}),
    )
    .await;
    task.abort();
    let _ = task.await;
    assert!(result.unwrap_err().to_string().contains("502"));
    assert_eq!(alternate_calls.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[tokio::test]
async fn discovery_request_has_an_explicit_deadline() {
    let (url, task) = endpoint(Router::new().route(
        "/models",
        get(|| async { std::future::pending::<Json<serde_json::Value>>().await }),
    ))
    .await;
    let result = openai_models_at(
        &reqwest::Client::builder().no_proxy().build().unwrap(),
        url.parse().unwrap(),
        "",
        &serde_json::json!({}),
    )
    .await;
    task.abort();
    let _ = task.await;
    match result.unwrap_err() {
        Error::Http(error) => assert!(error.is_timeout(), "{error:?}"),
        error => panic!("expected an HTTP deadline error, got {error:?}"),
    }
}
