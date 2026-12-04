use crate::model::ModelType;
use crate::store::Store;

use super::super::test_support::service_for;
use super::model_discovery_url;

#[test]
fn model_discovery_url_appends_to_path() {
    let cases = [
        (
            "https://api.deepseek.com",
            "https://api.deepseek.com/v1/models",
        ),
        (
            "https://open.bigmodel.cn/api/anthropic",
            "https://open.bigmodel.cn/api/anthropic/v1/models",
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
    let app = axum::Router::new().route(
        "/proxy/models",
        axum::routing::get(|| async {
            axum::Json(serde_json::json!({ "data": [{ "id": "model-a" }] }))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let models = super::openai_models_at(
        &reqwest::Client::builder().no_proxy().build().unwrap(),
        model_discovery_url(&format!("http://{address}/proxy/models")).unwrap(),
        "secret",
        &serde_json::json!({}),
    )
    .await
    .unwrap();

    assert_eq!(models, vec!["model-a"]);
    server.abort();
}

#[tokio::test]
async fn model_discovery_uses_custom_user_agent_without_request_body() {
    type CapturedRequest = (
        axum::http::Method,
        axum::http::Uri,
        axum::http::HeaderMap,
        bytes::Bytes,
    );

    async fn models(
        axum::extract::State(sender): axum::extract::State<
            tokio::sync::mpsc::UnboundedSender<CapturedRequest>,
        >,
        request: axum::extract::Request,
    ) -> axum::Json<serde_json::Value> {
        let (parts, body) = request.into_parts();
        let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
        sender
            .send((parts.method, parts.uri, parts.headers, body))
            .unwrap();
        axum::Json(serde_json::json!({ "data": [{ "id": "model-a" }] }))
    }

    let (sender, mut requests) = tokio::sync::mpsc::unbounded_channel();
    let app = axum::Router::new()
        .route("/custom/models", axum::routing::get(models))
        .with_state(sender);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("discovery.db").display()
    ))
    .await
    .unwrap();
    let service = service_for(store, directory.path());
    let result = service
        .discover_models(&super::ModelDiscoveryInput {
            model_type: ModelType::OpenAi,
            base_url: format!("http://{address}/custom/responses"),
            api_key: "secret".into(),
            model_hash: None,
            custom_headers_enabled: true,
            custom_headers: serde_json::json!({
                "uSeR-aGeNt": "inherited-user-agent",
                "x-tenant": "tenant-a"
            }),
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

/// 回填存储密钥时,目标 URL 必须仍是模型自己配置的地址,
/// 否则存储的密钥会被发往调用方指定的任意服务器。
#[tokio::test]
async fn discovery_with_stored_credentials_requires_the_configured_base_url() {
    type CapturedRequest = axum::http::HeaderMap;

    async fn models(
        axum::extract::State(sender): axum::extract::State<
            tokio::sync::mpsc::UnboundedSender<CapturedRequest>,
        >,
        request: axum::extract::Request,
    ) -> axum::Json<serde_json::Value> {
        sender.send(request.headers().clone()).unwrap();
        axum::Json(serde_json::json!({ "data": [{ "id": "model-a" }] }))
    }

    let (sender, mut requests) = tokio::sync::mpsc::unbounded_channel();
    let app = axum::Router::new()
        .route("/custom/models", axum::routing::get(models))
        .with_state(sender);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("discovery-gate.db").display()
    ))
    .await
    .unwrap();
    let service = service_for(store.clone(), directory.path());
    let mut input = super::super::test_support::model_with_headers(&store)
        .await
        .into_input();
    input.base_url = format!("http://{address}/custom/responses");
    let created = store.create_model(&input).await.unwrap();

    let discover = |base_url: String, api_key: String| super::ModelDiscoveryInput {
        model_type: ModelType::OpenAi,
        base_url,
        api_key,
        model_hash: Some(created.model_hash.clone()),
        custom_headers_enabled: false,
        custom_headers: serde_json::json!({}),
    };

    // 改了 base_url、密钥保留占位符(等回填)→ 拒绝。
    let rejected = service
        .discover_models(&discover(
            "https://attacker.example.com/v1/responses".into(),
            crate::model::REDACTED_SECRET.into(),
        ))
        .await;
    assert!(matches!(rejected, Err(crate::Error::Config(_))));

    // 空白与尾随斜杠差异不算改地址,回填的存储密钥正常发出。
    let allowed = service
        .discover_models(&discover(
            format!(" http://{address}/custom/responses/ "),
            crate::model::REDACTED_SECRET.into(),
        ))
        .await
        .unwrap();
    assert_eq!(allowed.models, vec!["model-a"]);
    let headers = requests.recv().await.unwrap();
    assert_eq!(
        headers.get(axum::http::header::AUTHORIZATION).unwrap(),
        "Bearer secret"
    );

    // 显式提供新密钥时不涉及存储密钥,允许任意地址。
    let allowed = service
        .discover_models(&discover(format!("http://{address}"), "fresh-key".into()))
        .await;
    // 未回填则不设限;该地址没有 /v1/models 路由,失败必须是服务端的 404,
    // 而不是门禁拒绝或「发现成功但空目录」。
    match allowed {
        Err(crate::Error::Provider(message)) => assert!(
            message.starts_with("model discovery failed (404 Not Found)"),
            "{message}"
        ),
        other => {
            panic!("discovery must reach the test server and fail with its 404, got {other:?}")
        }
    }
    server.abort();
    let _ = server.await;
}

/// 编辑器往返:脱敏后的占位符在发现模型时由服务端从存储回填。
#[tokio::test]
async fn discovery_falls_back_to_stored_credentials_when_redacted() {
    type CapturedRequest = (axum::http::Uri, axum::http::HeaderMap);

    async fn models(
        axum::extract::State(sender): axum::extract::State<
            tokio::sync::mpsc::UnboundedSender<CapturedRequest>,
        >,
        request: axum::extract::Request,
    ) -> axum::Json<serde_json::Value> {
        let (parts, _) = request.into_parts();
        sender.send((parts.uri, parts.headers)).unwrap();
        axum::Json(serde_json::json!({ "data": [{ "id": "model-a" }] }))
    }

    let (sender, mut requests) = tokio::sync::mpsc::unbounded_channel();
    let app = axum::Router::new()
        .route("/custom/models", axum::routing::get(models))
        .with_state(sender);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("redacted-discovery.db").display()
    ))
    .await
    .unwrap();
    let service = service_for(store.clone(), directory.path());
    let base_url = format!("http://{address}/custom/responses");
    let created = store
        .create_model(&crate::model::ModelConfigInput {
            model_id: "model-a".into(),
            fast_model_id: String::new(),
            display_name: "Model A".into(),
            group_name: None,
            model_type: ModelType::OpenAi,
            base_url: base_url.clone(),
            use_full_url: true,
            api_key: "stored-key".into(),
            tooltip_data: "Model A".into(),
            sort_order: 0,
            default_context: None,
            default_effort: None,
            effort_options: Vec::new(),
            context_options: Vec::new(),
            openai_endpoint: "/v1/responses".into(),
            openai_extra_params_enabled: false,
            openai_extra_params: serde_json::json!({}),
            custom_headers_enabled: true,
            custom_headers: serde_json::json!({
                "X-Api-Key": "stored-header-key",
                "X-Tenant": "tenant-a"
            }),
            anthropic_extra_params_enabled: false,
            anthropic_extra_params: serde_json::json!({}),
            context_window_tokens: None,
            max_completion_tokens: None,
            anthropic_max_tokens: None,
            thinking_budget_tokens: None,
            supports_images: false,
        })
        .await
        .unwrap();

    let result = service
        .discover_models(&super::ModelDiscoveryInput {
            model_type: ModelType::OpenAi,
            base_url,
            api_key: crate::model::REDACTED_SECRET.into(),
            model_hash: Some(created.model_hash.clone()),
            custom_headers_enabled: true,
            custom_headers: serde_json::json!({
                "X-Api-Key": crate::model::REDACTED_SECRET,
                "X-Tenant": "tenant-a"
            }),
        })
        .await
        .unwrap();

    assert_eq!(result.models, vec!["model-a"]);
    let (uri, headers) = requests.recv().await.unwrap();
    assert_eq!(uri.path(), "/custom/models");
    assert_eq!(
        headers.get(axum::http::header::AUTHORIZATION).unwrap(),
        "Bearer stored-key"
    );
    assert_eq!(headers.get("x-api-key").unwrap(), "stored-header-key");
    assert_eq!(headers.get("x-tenant").unwrap(), "tenant-a");
    server.abort();
    let _ = server.await;
}
