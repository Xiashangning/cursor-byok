use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

use axum::{routing::get, Json, Router};

use super::*;

async fn endpoint(app: Router) -> (String, tokio::task::JoinHandle<()>) {
    endpoint_at("/models", app).await
}

async fn endpoint_at(path: &str, app: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}{path}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, task)
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

#[tokio::test]
async fn overall_deadline_bounds_pagination_that_keeps_advancing() {
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    let (url, task) = endpoint_at(
        "/v1/models",
        Router::new().route(
            "/v1/models",
            get(move || {
                let index = observed.fetch_add(1, Ordering::SeqCst);
                async move {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    Json(serde_json::json!({
                        "data": [],
                        "has_more": true,
                        "last_id": format!("cursor-{index}"),
                    }))
                }
            }),
        ),
    )
    .await;
    let started = std::time::Instant::now();
    let error = discover_models_with_deadline(
        &client(),
        ProviderType::Anthropic,
        url.trim_end_matches("/models"),
        "",
        &serde_json::json!({}),
        Duration::from_secs(1),
    )
    .await
    .unwrap_err();
    let elapsed = started.elapsed();
    task.abort();
    let _ = task.await;
    assert!(error.to_string().contains("overall deadline"), "{error}");
    // The handler sleeps 50 ms per page, so a 1 s budget is structural on the
    // low side (the run cannot end earlier) and 1.5 s leaves scheduler
    // headroom. Pinning only the upper bound would accept a regression to a
    // much shorter hard-coded deadline.
    assert!(
        (Duration::from_millis(900)..Duration::from_millis(1500)).contains(&elapsed),
        "the 1s budget must not end pagination after {elapsed:?}"
    );
    assert!(
        calls.load(Ordering::SeqCst) >= 2,
        "the deadline must cover real pagination, not a single request"
    );
}

#[tokio::test]
async fn has_more_without_a_usable_cursor_fails_instead_of_repeating() {
    let (url, task) = endpoint(Router::new().route(
        "/models",
        get(|| async { Json(serde_json::json!({"data": [], "has_more": true})) }),
    ))
    .await;
    let result =
        anthropic_models_at(&client(), url.parse().unwrap(), "", &serde_json::json!({})).await;
    task.abort();
    let _ = task.await;
    let error = result.unwrap_err();
    assert!(error.to_string().contains("cursor"), "{error}");
}

#[tokio::test]
async fn provider_error_bodies_are_quoted_but_bounded() {
    let body = format!("<html>{}</html>", "x".repeat(ERROR_BODY_LIMIT * 4));
    let (url, task) = endpoint(Router::new().route(
        "/models",
        get(move || {
            let body = body.clone();
            async move { (axum::http::StatusCode::BAD_GATEWAY, body) }
        }),
    ))
    .await;
    let error = openai_models_at(&client(), url.parse().unwrap(), "", &serde_json::json!({}))
        .await
        .unwrap_err();
    task.abort();
    let _ = task.await;
    let message = error.to_string();
    assert!(message.contains("502"), "{message}");
    assert!(message.contains("<html>"), "{message}");
    assert!(message.contains("(truncated)"), "{message}");
    assert!(message.len() < ERROR_BODY_LIMIT * 2, "{}", message.len());
}

#[tokio::test]
async fn oversized_streamed_bodies_are_rejected_before_parsing() {
    let (url, task) = endpoint(Router::new().route(
        "/models",
        get(|| async {
            let chunk = vec![b'x'; RESPONSE_BODY_LIMIT + 1];
            axum::body::Body::from_stream(futures_util::stream::iter([Ok::<_, std::io::Error>(
                chunk,
            )]))
        }),
    ))
    .await;
    let error = openai_models_at(&client(), url.parse().unwrap(), "", &serde_json::json!({}))
        .await
        .unwrap_err();
    task.abort();
    let _ = task.await;
    let message = error.to_string();
    assert!(message.contains("limit"), "{message}");
    assert!(
        message.contains(&RESPONSE_BODY_LIMIT.to_string()),
        "{message}"
    );
}

#[tokio::test]
async fn declared_content_length_over_the_limit_is_rejected() {
    let (url, task) = endpoint(Router::new().route(
        "/models",
        get(|| async { vec![b'x'; RESPONSE_BODY_LIMIT + 1] }),
    ))
    .await;
    let error = openai_models_at(&client(), url.parse().unwrap(), "", &serde_json::json!({}))
        .await
        .unwrap_err();
    task.abort();
    let _ = task.await;
    let message = error.to_string();
    // The precheck reports the declared byte count; the streaming path reports
    // only that the accumulated body exceeded the limit.
    assert!(message.contains("bytes exceeds"), "{message}");
    assert!(
        message.contains(&RESPONSE_BODY_LIMIT.to_string()),
        "{message}"
    );
}

#[tokio::test]
async fn invalid_json_success_reports_the_status_and_body() {
    let (url, task) = endpoint(Router::new().route(
        "/models",
        get(|| async { (axum::http::StatusCode::OK, "not json") }),
    ))
    .await;
    let error = openai_models_at(&client(), url.parse().unwrap(), "", &serde_json::json!({}))
        .await
        .unwrap_err();
    task.abort();
    let _ = task.await;
    let message = error.to_string();
    assert!(message.contains("200"), "{message}");
    assert!(message.contains("not json"), "{message}");
}
