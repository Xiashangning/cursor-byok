//! HTTP contract for the cache-only storage cleanup.
use super::support;

use std::{sync::Arc, time::Duration};

use support::fixtures::temp_store;

use axum::{
    body::{to_bytes, Body},
    http::{header, Request, StatusCode},
    Router,
};
use cursor_server::{
    control::{self, AccessToken},
    model::{NewLlmCall, ProviderType},
    network::NetworkClients,
    plugin::{PluginRegistry, PluginRuntime},
    provider::ProviderRouter,
    store::Store,
};
use tower::ServiceExt;

const ACCESS_TOKEN: &str = "test-access-token";

async fn setup() -> (tempfile::TempDir, Router, Store) {
    let (directory, store) = temp_store().await;
    let runtime = PluginRuntime::at(directory.path().join("plugins/runtime")).unwrap();
    let plugins = PluginRegistry::at(
        store.clone(),
        runtime.clone(),
        "0.1.0".into(),
        directory.path().to_path_buf(),
    )
    .unwrap();
    let provider = Arc::new(ProviderRouter::new(
        store.clone(),
        plugins.clone(),
        NetworkClients::new(store.clone()),
        Duration::from_secs(5),
        Duration::from_secs(5),
    ));
    let access_token = AccessToken::resolve(&store, Some(ACCESS_TOKEN.into()))
        .await
        .unwrap();
    let control = control::ControlService::at(
        store.clone(),
        provider,
        runtime,
        plugins,
        NetworkClients::new(store.clone()),
        access_token,
        directory.path().to_path_buf(),
    );
    (directory, control::api_router(control), store)
}

async fn seed(store: &Store) {
    store
        .start_llm_call(&NewLlmCall {
            call_id: "call".into(),
            invocation_id: "invocation".into(),
            conversation_id: "conversation".into(),
            provider_call_index: 0,
            model_hash: Some("plugin:test/provider-model".into()),
            provider_type: ProviderType::Plugin,
            provider_url: "plugin://test".into(),
            request_type: ProviderType::Plugin,
            request_url: "plugin://test".into(),
            model_id: "provider-model".into(),
            display_name: "Provider Model".into(),
            reasoning_effort: None,
            context_window_tokens: None,
            fast: false,
            message_count: 1,
            tool_count: 0,
            detailed: true,
        })
        .await
        .unwrap();
    store
        .record_llm_request(
            "call",
            &serde_json::json!({"accept": "application/json"}),
            &serde_json::json!({"model": "provider-model"}),
            true,
        )
        .await
        .unwrap();
    store
        .finish_llm_call("call", "completed", Some("stop"), 2, None, None)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO conversation_routes(conversation_id, route, model_selection, subagent_kind)
         VALUES ('conversation', 'local', '{\"kind\":\"local\",\"id\":\"model-hash\",\"parameters\":{}}', NULL)",
    )
    .execute(store.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO best_of_n_worktrees(
            conversation_id, parent_conversation_id, parent_tool_call_id,
            current_parent_tool_call_id, repo_root, worktree_path, branch,
            base_commit, remote, active_request_id, pause_reason, completed_at_ms,
            created_at_ms)
         VALUES ('child', 'parent', 'tool', 'tool', '/repo', '/repo/wt', 'byok/wt',
                 '0000000000000000000000000000000000000000', 0, NULL, NULL, NULL, 1)",
    )
    .execute(store.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO model_configs(
            model_hash, sort_order, display_name, model_type, base_url, api_key,
            tooltip_data, model_id, created_at_ms, updated_at_ms)
         VALUES ('model-hash', 0, 'Model', 'openai', 'https://provider.invalid/v1',
                 'secret', 'Model', 'upstream', 1, 1)",
    )
    .execute(store.pool())
    .await
    .unwrap();
}

async fn post(router: Router, body: Option<&str>) -> (StatusCode, serde_json::Value) {
    let request = Request::builder()
        .method("POST")
        .uri("/__byok-api__/api/settings/storage/cleanup")
        .header(header::AUTHORIZATION, format!("Bearer {ACCESS_TOKEN}"))
        .header(header::CONTENT_TYPE, "application/json");
    let request = request
        .body(Body::from(body.unwrap_or("").to_string()))
        .unwrap();
    let response = router.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

async fn get(router: Router, path: &str) -> (StatusCode, serde_json::Value) {
    let request = Request::builder()
        .method("GET")
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {ACCESS_TOKEN}"))
        .body(Body::empty())
        .unwrap();
    let response = router.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

#[tokio::test]
async fn storage_statistics_total_bytes_uses_the_reset_allowlist_only() {
    let (directory, router, store) = setup().await;
    for (path, bytes) in [
        ("cache/web/page.txt", 7u64),
        ("cache/models/embedding/model.bin", 2048),
        ("logs/cursor.log", 11),
        ("rules/rule.md", 13),
        ("local-loop/host.json", 17),
        ("local-loop.pid", 19),
        ("service.runtime.json", 23),
        ("cursor-state.vscdb", 29),
        ("remote-ssh/ssh-config", 31),
        ("plugins/account.json", 4096),
        ("ca/root.crt", 1024),
        ("ca.previous-1/root.crt", 512),
    ] {
        let path = directory.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, vec![0u8; bytes as usize]).unwrap();
    }

    let (status, body) = get(router, "/__byok-api__/api/settings/storage/statistics").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["cache_bytes"], 7);
    assert_eq!(
        body["total_bytes"],
        7 + 2048 + 11 + 13 + 17 + 19 + 23 + 29 + 31
    );
    store.pool().close().await;
}

#[tokio::test]
async fn cache_cleanup_keeps_routes_worktrees_calls_and_configuration() {
    let (directory, router, store) = setup().await;
    seed(&store).await;
    let web = directory.path().join("cache/web");
    let model = directory.path().join("cache/models/embedding/model.bin");
    for (path, bytes) in [(web.join("page.txt"), 7usize), (model.clone(), 2048)] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, vec![0u8; bytes]).unwrap();
    }

    let (status, body) = post(router, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["storage"]["cache_bytes"], 0);
    assert!(web.is_dir());
    assert!(std::fs::read_dir(&web).unwrap().next().is_none());
    assert!(model.is_file());

    let call = store.llm_call("call").await.unwrap().unwrap();
    assert_eq!(call.status, "completed");
    assert!(!call.detailed);
    assert!(store.llm_call_request("call").await.unwrap().is_none());
    let routes: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM conversation_routes")
        .fetch_one(store.pool())
        .await
        .unwrap();
    let worktrees: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM best_of_n_worktrees")
        .fetch_one(store.pool())
        .await
        .unwrap();
    let models: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM model_configs")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!((routes, worktrees, models), (1, 1, 1));
    store.pool().close().await;
}

#[tokio::test]
async fn cleanup_endpoint_has_no_reset_mode() {
    let (_directory, router, store) = setup().await;
    seed(&store).await;

    // A legacy reset body is not a second cleanup mode: the endpoint ignores
    // the body and performs only the cache cleanup above.
    let (status, _body) = post(router, Some(r#"{"mode":"reset"}"#)).await;
    assert_eq!(status, StatusCode::OK);
    let routes: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM conversation_routes")
        .fetch_one(store.pool())
        .await
        .unwrap();
    let worktrees: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM best_of_n_worktrees")
        .fetch_one(store.pool())
        .await
        .unwrap();
    let calls: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM llm_calls")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!((routes, worktrees, calls), (1, 1, 1));
    store.pool().close().await;
}
