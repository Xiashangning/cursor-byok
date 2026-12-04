use super::*;
use crate::model::{NewLlmCall, ProviderType};
use crate::store::BufferedLlmChunk;

fn call(call_id: &str) -> NewLlmCall {
    call_at(call_id, 0)
}

fn call_at(call_id: &str, provider_call_index: i64) -> NewLlmCall {
    NewLlmCall {
        call_id: call_id.into(),
        invocation_id: "invocation".into(),
        conversation_id: "conversation".into(),
        provider_call_index,
        model_hash: Some("model".into()),
        provider_type: ProviderType::OpenAiChat,
        provider_url: "https://example.com".into(),
        request_type: ProviderType::OpenAiChat,
        request_url: "https://example.com/v1/chat/completions".into(),
        model_id: "model".into(),
        display_name: "Model".into(),
        reasoning_effort: None,
        context_window_tokens: None,
        fast: false,
        message_count: 1,
        tool_count: 0,
        detailed: true,
    }
}

async fn record_detailed_call(store: &Store, call_id: &str) {
    store.start_llm_call(&call(call_id)).await.unwrap();
    store
        .record_llm_request(
            call_id,
            &serde_json::json!({"accept": "application/json"}),
            &serde_json::json!({"model": "model"}),
            true,
        )
        .await
        .unwrap();
    store
        .record_llm_chunks(call_id, &[BufferedLlmChunk::new(0, 1, b"data")], true)
        .await
        .unwrap();
    store
        .finish_llm_call(call_id, "completed", Some("stop"), 1, None, None)
        .await
        .unwrap();
}

async fn insert_model(store: &Store) {
    sqlx::query(
        "INSERT INTO model_configs(
            model_hash, sort_order, display_name, model_type, base_url, api_key,
            tooltip_data, model_id, created_at_ms, updated_at_ms)
         VALUES ('model', 0, 'Model', 'openai', 'https://example.com/v1/chat/completions',
                 'secret', 'Model', 'model', 1, 1)",
    )
    .execute(store.pool())
    .await
    .unwrap();
}

#[tokio::test]
async fn clearing_details_keeps_summaries_and_configuration() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    insert_model(&store).await;
    record_detailed_call(&store, "call-1").await;

    store.clear_detail_storage().await.unwrap();

    let summary = store.llm_call("call-1").await.unwrap().unwrap();
    assert_eq!(summary.status, "completed");
    assert!(
        !summary.detailed,
        "cleared calls must not advertise details"
    );
    assert!(store.llm_call_request("call-1").await.unwrap().is_none());
    assert!(store.llm_call_chunks("call-1").await.unwrap().is_empty());
    let model_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM model_configs")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(model_count, 1);
}

#[tokio::test]
async fn clearing_details_is_atomic_when_request_deletion_fails() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    record_detailed_call(&store, "call-rollback").await;
    sqlx::query(
        "CREATE TRIGGER fail_request_delete BEFORE DELETE ON llm_call_requests
         BEGIN SELECT RAISE(ABORT, 'injected request deletion failure'); END",
    )
    .execute(store.pool())
    .await
    .unwrap();

    let error = store.clear_detail_storage().await.unwrap_err();
    assert!(error
        .to_string()
        .contains("injected request deletion failure"));

    let detailed: bool =
        sqlx::query_scalar("SELECT detailed FROM llm_calls WHERE call_id = 'call-rollback'")
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert!(detailed, "the failed cleanup must not clear the flag");
    assert!(store
        .llm_call_request("call-rollback")
        .await
        .unwrap()
        .is_some());
    assert_eq!(
        store.llm_call_chunks("call-rollback").await.unwrap().len(),
        1
    );
}

#[tokio::test]
async fn late_request_after_cleanup_cannot_restore_details() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    sqlx::query(
        "INSERT INTO conversation_routes(conversation_id, route, model_selection, subagent_kind)
         VALUES ('conversation', 'local', '{\"kind\":\"local\",\"id\":\"model\",\"parameters\":{}}', NULL)",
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

    // The late request is the first snapshot of this call: cleanup happened
    // between start_llm_call and record_llm_request.
    store.start_llm_call(&call_at("late", 0)).await.unwrap();
    store.clean_database().await.unwrap();
    store
        .record_llm_request(
            "late",
            &serde_json::json!({"accept": "application/json"}),
            &serde_json::json!({"model": "model"}),
            true,
        )
        .await
        .unwrap();
    let summary = store.llm_call("late").await.unwrap().unwrap();
    assert!(!summary.detailed);
    assert_eq!(summary.status, "running");
    assert_eq!(summary.invocation_id, "invocation");
    assert!(store.llm_call_request("late").await.unwrap().is_none());

    // A second attempt after an existing snapshot and a cleanup also stays off.
    store.start_llm_call(&call_at("late-2", 1)).await.unwrap();
    store
        .record_llm_request(
            "late-2",
            &serde_json::json!({}),
            &serde_json::json!({"model": "model"}),
            true,
        )
        .await
        .unwrap();
    assert!(store.llm_call_request("late-2").await.unwrap().is_some());
    store.clean_database().await.unwrap();
    store
        .record_llm_request(
            "late-2",
            &serde_json::json!({}),
            &serde_json::json!({"model": "retry"}),
            true,
        )
        .await
        .unwrap();
    let retried = store.llm_call("late-2").await.unwrap().unwrap();
    assert!(!retried.detailed);
    assert!(store.llm_call_request("late-2").await.unwrap().is_none());

    // Cleanup only removed details: route, worktree and the call summaries stay.
    let routes: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM conversation_routes")
        .fetch_one(store.pool())
        .await
        .unwrap();
    let worktrees: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM best_of_n_worktrees")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!((routes, worktrees), (1, 1));
    assert_eq!(store.llm_calls(10).await.unwrap().len(), 2);
}

#[tokio::test]
async fn running_calls_do_not_rewrite_details_after_cleanup() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    store.start_llm_call(&call("running")).await.unwrap();
    store
        .record_llm_request(
            "running",
            &serde_json::json!({}),
            &serde_json::json!({"model": "model"}),
            true,
        )
        .await
        .unwrap();
    store.clear_detail_storage().await.unwrap();
    assert!(store.llm_call_request("running").await.unwrap().is_none());

    // A late chunk of the still-running call must not recreate payloads after
    // the user cleared details; the recorder only appends while detailed=1.
    store
        .record_llm_chunks("running", &[BufferedLlmChunk::new(0, 1, b"late")], true)
        .await
        .unwrap();
    assert!(store.llm_call_chunks("running").await.unwrap().is_empty());
    let summary = store.llm_call("running").await.unwrap().unwrap();
    assert_eq!(summary.status, "running");
    assert!(!summary.detailed);
}
