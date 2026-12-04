use super::*;
use axum::{routing::get, Router};
use tower::ServiceExt;

fn app(token: &str) -> Router {
    Router::new()
        .route("/protected", get(|| async { StatusCode::NO_CONTENT }))
        .layer(axum::middleware::from_fn_with_state(
            AccessToken::new(token.into(), AccessTokenSource::Generated),
            require,
        ))
}

fn request(peer: Option<&str>, authorization: Option<&str>) -> Request<Body> {
    let mut builder = Request::builder()
        .uri("/protected")
        .header(header::HOST, "127.0.0.1:4000");
    if let Some(authorization) = authorization {
        builder = builder.header(header::AUTHORIZATION, authorization);
    }
    let mut request = builder.body(Body::empty()).unwrap();
    if let Some(peer) = peer {
        request
            .extensions_mut()
            .insert(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
    }
    request
}

#[tokio::test]
async fn loopback_peers_pass_without_a_token() {
    for peer in [Some("127.0.0.1:5000"), Some("[::1]:5000")] {
        let response = app("secret").oneshot(request(peer, None)).await.unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT, "peer: {peer:?}");
    }
}

/// Both remote rejections carry the machine-readable code and the challenge a
/// client needs to retry with a Bearer token; a bare 401 is not the contract.
async fn assert_unauthorized(response: axum::response::Response, case: &str) {
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{case}");
    assert_eq!(
        response.headers()[header::WWW_AUTHENTICATE],
        "Bearer",
        "{case}: the 401 must name the Bearer challenge"
    );
    let body = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["code"], "unauthenticated", "{case}");
    assert_eq!(
        body["message"], "remote access requires Authorization: Bearer <access token>",
        "{case}"
    );
}

#[tokio::test]
async fn remote_peers_need_the_bearer_token() {
    let unauthorized = app("secret")
        .oneshot(request(Some("192.168.1.10:5000"), None))
        .await
        .unwrap();
    assert_unauthorized(unauthorized, "missing token").await;

    let wrong = app("secret")
        .oneshot(request(Some("192.168.1.10:5000"), Some("Bearer wrong")))
        .await
        .unwrap();
    assert_unauthorized(wrong, "wrong token").await;

    let authorized = app("secret")
        .oneshot(request(Some("192.168.1.10:5000"), Some("Bearer secret")))
        .await
        .unwrap();
    assert_eq!(authorized.status(), StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn regeneration_rotates_the_accepted_token() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("token.db").display()
    ))
    .await
    .unwrap();
    let token = AccessToken::resolve(&store, None).await.unwrap();
    assert_eq!(token.source(), AccessTokenSource::Generated);
    assert_eq!(token.current().len(), 64);
    // 重启后从库里读到同一个令牌。
    let reloaded = AccessToken::resolve(&store, None).await.unwrap();
    assert_eq!(reloaded.current(), token.current());

    let rotated = token.regenerate(&store).await.unwrap();
    assert_ne!(rotated, reloaded.current());
    assert_eq!(
        store.access_token().await.unwrap().as_deref(),
        Some(rotated.as_str())
    );
}

#[tokio::test]
async fn concurrent_regeneration_keeps_memory_and_storage_in_sync() {
    const CONCURRENCY: usize = 16;

    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("concurrent-token.db").display()
    ))
    .await
    .unwrap();
    let token = AccessToken::resolve(&store, None).await.unwrap();
    let barrier = Arc::new(tokio::sync::Barrier::new(CONCURRENCY));
    let mut tasks = tokio::task::JoinSet::new();

    for _ in 0..CONCURRENCY {
        let token = token.clone();
        let store = store.clone();
        let barrier = barrier.clone();
        tasks.spawn(async move {
            barrier.wait().await;
            token.regenerate(&store).await.unwrap()
        });
    }

    let mut generated = Vec::with_capacity(CONCURRENCY);
    while let Some(result) = tasks.join_next().await {
        generated.push(result.unwrap());
    }

    let current = token.current();
    assert!(generated.contains(&current));
    assert_eq!(
        store.access_token().await.unwrap().as_deref(),
        Some(current.as_str())
    );
}

#[tokio::test]
async fn environment_token_wins_and_cannot_be_regenerated() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let token = AccessToken::resolve(&store, Some("  fixed  ".into()))
        .await
        .unwrap();
    assert_eq!(token.source(), AccessTokenSource::Environment);
    assert_eq!(token.current(), "fixed");
    assert!(token.regenerate(&store).await.is_err());
    // 环境变量不写库。
    assert_eq!(store.access_token().await.unwrap(), None);
}
