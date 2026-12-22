use super::*;
use crate::model::{ModelRequest, ModelSpec, PromptSpec};

fn invocation(model_id: &str) -> ModelInvocation {
    ModelInvocation {
        call_id: "test-call".into(),
        invocation_id: "test-run".into(),
        conversation_id: "test-conversation".into(),
        provider_call_index: 0,
        request: ModelRequest {
            prompt: PromptSpec {
                instructions: String::new(),
                tools: Vec::new(),
            },
            model: ModelSpec::new(model_id),
            history: Vec::new(),
        },
    }
}

pub(super) fn router_with(store: &Store, data_root: &std::path::Path) -> ProviderRouter {
    let plugins = PluginRegistry::at(
        store.clone(),
        crate::plugin::PluginRuntime::at(data_root.join("plugins/runtime")).unwrap(),
        "test".into(),
        data_root.to_path_buf(),
    )
    .unwrap();
    let clients = crate::network::NetworkClients::new(store.clone());
    ProviderRouter::new(
        store.clone(),
        plugins,
        clients,
        Duration::from_secs(5),
        Duration::from_secs(5),
    )
}

/// 未知模型在路由层拒绝;该判定只读 store 与已配置插件目录,不触网。
#[tokio::test]
async fn unknown_models_are_rejected_before_any_provider_work() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let directory = tempfile::tempdir().unwrap();
    let router = router_with(&store, directory.path());
    let mut stream = router.stream(invocation("missing-model"), CancellationToken::new());
    let error = stream.next().await.unwrap().unwrap_err();
    assert!(
        matches!(&error, Error::Config(message) if message.contains("not configured")),
        "unexpected error: {error}"
    );
}

/// Corrupt incomplete rows fail closed before provider construction.
#[tokio::test]
async fn builtin_incomplete_rows_are_rejected_before_provider_construction() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let model = crate::model_catalog::test_support::create_model(
        &store,
        &serde_json::from_value(serde_json::json!({
            "display_name": "Incomplete",
            "base_url": "https://example.invalid", "api_key": "test",
            "tooltip_data": "Incomplete", "model_id": "upstream"
        }))
        .unwrap(),
    )
    .await
    .unwrap();
    sqlx::query("UPDATE model_configs SET model_id = '' WHERE model_hash = ?")
        .bind(&model.model_hash)
        .execute(store.pool())
        .await
        .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let router = router_with(&store, directory.path());
    let mut stream = router.stream(invocation(&model.model_hash), CancellationToken::new());
    let error = stream.next().await.unwrap().unwrap_err();
    assert!(
        matches!(&error, Error::Config(message) if message.contains("must define a model ID")),
        "unexpected error: {error}"
    );
}

#[tokio::test]
async fn a_builtin_without_an_api_key_is_rejected_before_provider_construction() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let model = crate::model_catalog::test_support::create_model(
        &store,
        &serde_json::from_value(serde_json::json!({
            "display_name": "Configured",
            "base_url": "http://127.0.0.1:9/v1", "api_key": "test",
            "tooltip_data": "Configured", "model_id": "upstream"
        }))
        .unwrap(),
    )
    .await
    .unwrap();
    // Simulate an older/corrupted persisted row; normal saves validate input.
    sqlx::query("UPDATE model_configs SET api_key = '' WHERE model_hash = ?")
        .bind(&model.model_hash)
        .execute(store.pool())
        .await
        .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let router = router_with(&store, directory.path());

    let error = router
        .stream(invocation(&model.model_hash), CancellationToken::new())
        .next()
        .await
        .unwrap()
        .unwrap_err();

    assert!(
        matches!(&error, Error::Config(message) if message.contains("API key")),
        "unexpected error: {error}"
    );
}

#[test]
fn renders_cursor_conversation_id_in_custom_header_values() {
    let template = serde_json::json!({
        "x-opencode-session-id": "{{SessionId}}",
        "x-label": "cursor/{{SessionId}}"
    });

    let headers = custom_headers(&template, "cursor-conversation-id").unwrap();

    assert_eq!(
        headers.get("x-opencode-session-id").unwrap(),
        "cursor-conversation-id"
    );
    assert_eq!(
        headers.get("x-label").unwrap(),
        "cursor/cursor-conversation-id"
    );
    assert_eq!(template["x-opencode-session-id"], "{{SessionId}}");
}

#[tokio::test]
async fn recorded_urls_drop_userinfo_and_redact_query_credentials() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let invocation = invocation("test-model");
    let recorder = start_recorder(
        &store,
        &invocation,
        "hash",
        "Model",
        ProviderType::OpenAiChat,
        "https://user:pass@api.example.com/v1/chat/completions?key=url-secret&api-version=2024-01-01&access_token=token-secret&refresh_tokens=refresh-tokens-secret&api_keys=api-keys-secret&secrets=secrets-secret&passwords=passwords-secret&signatures=signatures-secret&cookies=cookies-secret&sig=sig-secret&signature=signature-secret&max_tokens=64&token_count=13&monkey=banana",
        "upstream",
    )
    .await
    .unwrap();
    recorder.cancelled().await.unwrap();

    let (provider_url, request_url): (String, String) = sqlx::query_as(
        "SELECT provider_url, request_url FROM llm_calls WHERE call_id = 'test-call'",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    let expected = "https://api.example.com/v1/chat/completions?key=REDACTED&api-version=2024-01-01&access_token=REDACTED&refresh_tokens=REDACTED&api_keys=REDACTED&secrets=REDACTED&passwords=REDACTED&signatures=REDACTED&cookies=REDACTED&sig=REDACTED&signature=REDACTED&max_tokens=64&token_count=13&monkey=banana";
    assert_eq!(provider_url, expected);
    assert_eq!(request_url, expected);
    assert!(!provider_url.contains("user:pass@"), "URL leaked userinfo");
    for secret in [
        "url-secret",
        "token-secret",
        "refresh-tokens-secret",
        "api-keys-secret",
        "secrets-secret",
        "passwords-secret",
        "signatures-secret",
        "cookies-secret",
        "sig-secret",
        "signature-secret",
    ] {
        assert!(!provider_url.contains(secret), "URL leaked {secret}");
    }
    // The Calls page reads this store summary; it must expose the same clean URL.
    let call = store.llm_call("test-call").await.unwrap().unwrap();
    assert_eq!(call.provider_url, expected);
    assert_eq!(call.request_url, expected);
    assert_eq!(
        crate::model::redact_url_credentials("plugin://test/provider"),
        "plugin://test/provider"
    );
    assert_eq!(
        crate::model::redact_url_credentials("not a url"),
        "[UNPARSEABLE URL]"
    );
}

#[tokio::test]
async fn full_url_trailing_slash_is_the_provider_request_target() {
    async fn capture(
        axum::extract::State(sender): axum::extract::State<
            tokio::sync::mpsc::UnboundedSender<String>,
        >,
        request: axum::extract::Request,
    ) -> axum::http::StatusCode {
        let _ = sender.send(request.uri().path().to_owned());
        axum::http::StatusCode::BAD_REQUEST
    }

    let (sender, mut paths) = tokio::sync::mpsc::unbounded_channel();
    let app = axum::Router::new()
        .route("/custom/responses/", axum::routing::any(capture))
        .with_state(sender);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let store = Store::connect("sqlite::memory:").await.unwrap();
    let input: crate::model::ModelConfigInput = serde_json::from_value(serde_json::json!({
        "display_name": "Full URL Model",
        "base_url": format!("http://{address}/custom/responses/"),
        "use_full_url": true,
        "api_key": "test-key",
        "tooltip_data": "",
        "model_id": "full-url-model",
        "openai_endpoint": crate::model::OPENAI_RESPONSES_ENDPOINT,
        "effort_options": [],
        "context_options": []
    }))
    .unwrap();
    let model = crate::model_catalog::test_support::create_model(&store, &input)
        .await
        .unwrap();
    assert_eq!(
        model.request_url().unwrap(),
        format!("http://{address}/custom/responses/")
    );
    let directory = tempfile::tempdir().unwrap();
    let router = router_with(&store, directory.path());
    let mut stream = router.stream(invocation(&model.model_hash), CancellationToken::new());
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), stream.next())
        .await
        .expect("provider request must finish against the test server");
    let path = tokio::time::timeout(std::time::Duration::from_secs(5), paths.recv())
        .await
        .expect("provider request must reach the test server")
        .unwrap();
    assert_eq!(path, "/custom/responses/");
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn pending_provider_event_hits_the_idle_timeout() {
    let mut stream: ProviderStream = Box::pin(futures_util::stream::pending());

    let result = next_provider_event(&mut stream, Duration::from_millis(1)).await;

    assert!(result.is_err());
}

/// A running-Call write failure stops the router before any provider request.
#[tokio::test]
async fn call_write_failure_prevents_provider_dispatch() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let directory = tempfile::tempdir().unwrap();
    let model = crate::model_catalog::test_support::create_model(
        &store,
        &serde_json::from_value(serde_json::json!({
            "display_name": "Failure Model",
            "base_url": "http://127.0.0.1:9/v1",
            "api_key": "test-key",
            "model_id": "failure-model",
            "tooltip_data": "Failure Model",
            "effort_options": [],
            "context_options": [],
            "openai_endpoint": crate::model::OPENAI_CHAT_ENDPOINT,
        }))
        .unwrap(),
    )
    .await
    .unwrap();
    sqlx::query("DROP TABLE llm_calls")
        .execute(store.pool())
        .await
        .unwrap();
    let router = router_with(&store, directory.path());
    let mut stream = router.stream(invocation(&model.model_hash), CancellationToken::new());
    let error = stream.next().await.expect("one item").unwrap_err();
    assert!(
        matches!(error, Error::Database(_) | Error::Store(_)),
        "the write failure must win over any provider attempt: {error}"
    );
}
