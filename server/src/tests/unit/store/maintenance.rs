use super::*;
use crate::model::{NewLlmCall, ProviderType};
use crate::store::BufferedLlmChunk;

async fn store_with_file(directory: &tempfile::TempDir) -> Store {
    Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("maintenance.db").display()
    ))
    .await
    .unwrap()
}

fn call(call_id: &str, detailed: bool) -> NewLlmCall {
    NewLlmCall {
        call_id: call_id.into(),
        invocation_id: "invocation".into(),
        conversation_id: "conversation".into(),
        provider_call_index: 0,
        model_hash: Some("model".into()),
        provider_type: ProviderType::OpenAiChat,
        provider_url: "https://provider.invalid/v1".into(),
        request_type: ProviderType::OpenAiChat,
        request_url: "https://provider.invalid/v1/chat".into(),
        model_id: "upstream".into(),
        display_name: "Test".into(),
        reasoning_effort: None,
        context_window_tokens: None,
        fast: false,
        message_count: 1,
        tool_count: 0,
        detailed,
    }
}

async fn insert_route_and_worktree(store: &Store) {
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
}

async fn insert_config_and_settings(store: &Store) {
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
    sqlx::query(
        "INSERT INTO service_settings(setting_key, value_json) VALUES ('custom', '{\"value\":1}')",
    )
    .execute(store.pool())
    .await
    .unwrap();
}

async fn insert_detailed_call(store: &Store, call_id: &str) {
    store.start_llm_call(&call(call_id, true)).await.unwrap();
    store
        .record_llm_request(
            call_id,
            &serde_json::json!({"accept": "application/json"}),
            &serde_json::json!({"model": "upstream"}),
            true,
        )
        .await
        .unwrap();
    store
        .record_llm_chunks(call_id, &[BufferedLlmChunk::new(0, 1, b"payload")], true)
        .await
        .unwrap();
    store
        .finish_llm_call(call_id, "completed", Some("stop"), 2, None, None)
        .await
        .unwrap();
}

#[tokio::test]
async fn cache_cleanup_only_removes_rebuildable_details() {
    let directory = tempfile::tempdir().unwrap();
    let store = store_with_file(&directory).await;
    insert_config_and_settings(&store).await;
    insert_route_and_worktree(&store).await;
    insert_detailed_call(&store, "call").await;

    let before = store.llm_call("call").await.unwrap().unwrap();
    let cleanup = store.clean_database().await.unwrap();
    assert!(cleanup.bytes > 0);

    let after = store.llm_call("call").await.unwrap().unwrap();
    assert_eq!(after.call_id, before.call_id);
    assert_eq!(after.invocation_id, before.invocation_id);
    assert_eq!(after.status, before.status);
    assert_eq!(after.input_tokens, before.input_tokens);
    assert!(!after.detailed);
    assert!(store.llm_call_request("call").await.unwrap().is_none());
    assert!(store.llm_call_chunks("call").await.unwrap().is_empty());

    let routes: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM conversation_routes")
        .fetch_one(store.pool())
        .await
        .unwrap();
    let worktrees: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM best_of_n_worktrees")
        .fetch_one(store.pool())
        .await
        .unwrap();
    let settings: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM service_settings")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!((routes, worktrees), (1, 1));
    assert!(settings >= 2);
}

#[tokio::test]
async fn reset_refuses_to_orphan_registered_worktrees() {
    let directory = tempfile::tempdir().unwrap();
    let store = store_with_file(&directory).await;
    insert_route_and_worktree(&store).await;
    insert_detailed_call(&store, "call").await;

    assert!(store.reset_database().await.is_err());
    let routes: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM conversation_routes")
        .fetch_one(store.pool())
        .await
        .unwrap();
    let calls: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM llm_calls")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!((routes, calls), (1, 1));
}

#[tokio::test]
async fn reset_clears_business_data_and_keeps_configuration() {
    let directory = tempfile::tempdir().unwrap();
    let store = store_with_file(&directory).await;
    insert_config_and_settings(&store).await;
    insert_route_and_worktree(&store).await;
    insert_detailed_call(&store, "call").await;
    // Offline maintenance settles the physical worktree and its registration before the store
    // reset. Simulate that settled state without inventing a second status.
    sqlx::query("DELETE FROM best_of_n_worktrees")
        .execute(store.pool())
        .await
        .unwrap();

    let cleanup = store.reset_database().await.unwrap();
    assert!(cleanup.bytes > 0);
    for table in [
        "conversation_routes",
        "best_of_n_worktrees",
        "llm_calls",
        "llm_call_requests",
        "llm_call_response_chunks",
    ] {
        let count: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {table}"))
            .fetch_one(store.pool())
            .await
            .unwrap();
        assert_eq!(count, 0, "{table} must be empty after reset");
    }
    let models: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM model_configs")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(models, 1);
    let detailed: String = sqlx::query_scalar(
        "SELECT value_json FROM service_settings WHERE setting_key = 'llm_detailed_logging'",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(detailed, "false");
}

#[tokio::test]
async fn reset_rolls_back_when_a_delete_fails() {
    let directory = tempfile::tempdir().unwrap();
    let store = store_with_file(&directory).await;
    insert_route_and_worktree(&store).await;
    insert_detailed_call(&store, "call").await;
    sqlx::query("DELETE FROM best_of_n_worktrees")
        .execute(store.pool())
        .await
        .unwrap();
    sqlx::query(
        "CREATE TRIGGER reject_call_delete BEFORE DELETE ON llm_calls
         BEGIN SELECT RAISE(ABORT, 'injected reset failure'); END",
    )
    .execute(store.pool())
    .await
    .unwrap();

    assert!(store.reset_database().await.is_err());
    let routes: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM conversation_routes")
        .fetch_one(store.pool())
        .await
        .unwrap();
    let calls: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM llm_calls")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(
        (routes, calls),
        (1, 1),
        "the failed reset must not be partial"
    );
}

#[tokio::test]
async fn recovery_and_cleanup_are_noops_on_an_empty_database() {
    let directory = tempfile::tempdir().unwrap();
    let store = store_with_file(&directory).await;
    assert_eq!(store.recover_llm_calls_interrupted().await.unwrap(), 0);
    let cleanup = store.clean_database().await.unwrap();
    assert_eq!(
        cleanup.freed_bytes, 0,
        "cleanup of an empty database freed {} of {} bytes",
        cleanup.freed_bytes, cleanup.bytes
    );
}
