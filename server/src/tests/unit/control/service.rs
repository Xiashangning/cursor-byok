use crate::model::{NewLlmCall, ProviderType};
use crate::store::Store;

use super::super::test_support::service_for;

fn provider_call(call_id: &str, invocation_id: &str, index: i64) -> NewLlmCall {
    NewLlmCall {
        call_id: call_id.into(),
        invocation_id: invocation_id.into(),
        conversation_id: "conversation".into(),
        provider_call_index: index,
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
        detailed: false,
    }
}

#[tokio::test]
async fn explicit_root_selects_the_control_certificate_directory() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let service = service_for(store.clone(), directory.path());
    assert!(matches!(
        service.cursor_harness().status().await.unwrap().ca,
        crate::local_app::CaState::Missing
    ));
    let ca_directory = directory.path().join("ca");
    assert!(!ca_directory.exists());
    std::fs::create_dir_all(&ca_directory).unwrap();
    std::fs::write(ca_directory.join("ca.crt"), "invalid certificate").unwrap();
    std::fs::write(ca_directory.join("ca.key"), "invalid key").unwrap();
    assert!(matches!(
        service.cursor_harness().status().await.unwrap().ca,
        crate::local_app::CaState::Invalid
    ));
    assert!(service.cursor_harness().proxy_port().await.is_none());
    store.pool().close().await;
}

#[tokio::test]
async fn calls_list_contains_only_provider_invocations() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect("sqlite::memory:").await.unwrap();
    for (call_id, invocation, index) in [
        ("call-0", "invocation-a", 0_i64),
        ("call-1", "invocation-a", 1),
        ("call-2", "invocation-b", 0),
    ] {
        store
            .start_llm_call(&provider_call(call_id, invocation, index))
            .await
            .unwrap();
        store
            .finish_llm_call(call_id, "completed", Some("stop"), 5, None, None)
            .await
            .unwrap();
    }
    let service = service_for(store.clone(), directory.path());
    let mut calls = service.calls(10).await.unwrap();
    calls.sort_by(|left, right| left.call_id.cmp(&right.call_id));
    assert_eq!(
        calls
            .iter()
            .map(|call| (
                call.call_id.as_str(),
                call.invocation_id.as_str(),
                call.provider_call_index
            ))
            .collect::<Vec<_>>(),
        [
            ("call-0", "invocation-a", 0),
            ("call-1", "invocation-a", 1),
            ("call-2", "invocation-b", 0),
        ]
    );
    assert!(calls.iter().all(|call| call.status == "completed"));
    store.pool().close().await;
}

#[tokio::test]
async fn call_detail_only_returns_provider_data() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect("sqlite::memory:").await.unwrap();
    store.set_detailed_logging(true).await.unwrap();
    let mut call = provider_call("provider-call", "invocation", 0);
    call.detailed = true;
    store.start_llm_call(&call).await.unwrap();
    store
        .record_llm_request(
            "provider-call",
            &serde_json::json!({"authorization": "redacted"}),
            &serde_json::json!({"model": "provider-model"}),
            true,
        )
        .await
        .unwrap();
    store
        .finish_llm_call("provider-call", "completed", Some("stop"), 12, None, None)
        .await
        .unwrap();

    let service = service_for(store.clone(), directory.path());
    let detail = service.call("provider-call").await.unwrap();
    assert_eq!(detail.call.call_id, "provider-call");
    assert_eq!(detail.call.invocation_id, "invocation");
    assert_eq!(
        detail.request.expect("recorded request").byte_count,
        serde_json::to_string(&serde_json::json!({"model": "provider-model"}))
            .unwrap()
            .len() as i64
    );
    assert!(detail.response_chunks.is_empty());

    // 旧的 `cursor:<generation>:<request>` 地址不是 provider 调用身份。
    assert!(matches!(
        service.call("cursor:1:request").await,
        Err(crate::Error::RunNotFound(_))
    ));
    assert!(matches!(
        service.call("missing").await,
        Err(crate::Error::RunNotFound(_))
    ));
    store.pool().close().await;
}

#[tokio::test]
async fn cache_cleanup_keeps_calls_routes_worktrees_and_settings() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect("sqlite::memory:").await.unwrap();
    store.set_detailed_logging(true).await.unwrap();
    let mut call = provider_call("provider-call", "invocation", 0);
    call.detailed = true;
    store.start_llm_call(&call).await.unwrap();
    store
        .record_llm_request(
            "provider-call",
            &serde_json::json!({}),
            &serde_json::json!({"model": "provider-model"}),
            true,
        )
        .await
        .unwrap();
    store
        .finish_llm_call("provider-call", "completed", Some("stop"), 8, None, None)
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
    let web = directory.path().join("cache/web");
    let model = directory.path().join("cache/models/embedding/model.bin");
    for (path, bytes) in [(web.join("page.txt"), 7usize), (model.clone(), 2048)] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, vec![0u8; bytes]).unwrap();
    }

    let service = service_for(store.clone(), directory.path());
    let cleanup = service.clean_storage().await.unwrap();

    let summary = store.llm_call("provider-call").await.unwrap().unwrap();
    assert_eq!(summary.status, "completed");
    assert!(!summary.detailed);
    assert!(store
        .llm_call_request("provider-call")
        .await
        .unwrap()
        .is_none());
    let routes: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM conversation_routes")
        .fetch_one(store.pool())
        .await
        .unwrap();
    let worktrees: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM best_of_n_worktrees")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!((routes, worktrees), (1, 1));
    assert!(store.detailed_logging().await.unwrap());
    assert_eq!(cleanup.storage.cache_bytes, 0);
    assert!(web.is_dir());
    assert!(std::fs::read_dir(&web).unwrap().next().is_none());
    assert!(model.is_file(), "embedding model weights are not web cache");
    store.pool().close().await;
}

/// 保存自定义代理设置时,自环检查使用 harness 实际监听的端口:
/// 持久化端口在随机回退窗口内可能是上一轮的旧值,不参与判定。
#[tokio::test]
async fn proxy_settings_self_loop_check_uses_the_running_port_only() {
    let directory = tempfile::tempdir().unwrap();
    let store = crate::store::Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("proxy.db").display()
    ))
    .await
    .unwrap();
    // 上一轮持久化过端口 40721,但本轮 harness 尚未启动(随机回退窗口)。
    store.set_proxy_port(40721).await.unwrap();
    let service = service_for(store.clone(), directory.path());
    let address = crate::store::ProxySettingsInput {
        mode: crate::store::ProxyMode::Custom,
        address: "http://127.0.0.1:40721".into(),
        auth_enabled: false,
        username: String::new(),
        password: None,
    };
    // harness 未运行:持久化端口不再参与判定,保存被放行
    // (本轮 harness 可能绑定任意随机端口,旧值无法代表实际监听端口)。
    let saved = service.set_proxy_settings(address).await.unwrap();
    assert_eq!(saved.mode, crate::store::ProxyMode::Custom);
    assert_eq!(saved.address, "http://127.0.0.1:40721");
    let persisted = store.proxy_settings().await.unwrap();
    assert_eq!(persisted.mode, crate::store::ProxyMode::Custom);
    assert_eq!(persisted.address, "http://127.0.0.1:40721");
}
