use crate::model::{NewLlmCall, ProviderType};
use crate::store::Store;

use super::super::test_support::{model_with_headers, service_for};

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

/// 编辑器往返:脱敏后的输入(占位符 api_key、占位符敏感头)不得改变已存密钥。
#[tokio::test]
async fn redacted_round_trip_preserves_api_key_and_headers() {
    let directory = tempfile::tempdir().unwrap();
    let store = crate::store::Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("update.db").display()
    ))
    .await
    .unwrap();
    let service = service_for(store.clone(), directory.path());
    let created = model_with_headers(&store).await;
    let mut input = created.clone().redact_secrets().into_input();

    let updated = service
        .update_model(&created.model_hash, &input)
        .await
        .unwrap();
    assert_eq!(updated.api_key, "secret");
    assert_eq!(updated.custom_headers["Authorization"], "Bearer token");
    assert_eq!(updated.custom_headers["X-Tenant"], "tenant-a");

    input.api_key = "rotated".into();
    let rotated = service
        .update_model(&updated.model_hash, &input)
        .await
        .unwrap();
    assert_eq!(rotated.api_key, "rotated");
    assert_eq!(rotated.custom_headers["Authorization"], "Bearer token");
    assert_eq!(rotated.custom_headers["X-Tenant"], "tenant-a");
}

/// 显式编辑直接生效:改值、删键、清空全部。
#[tokio::test]
async fn explicit_header_edits_apply_directly() {
    let directory = tempfile::tempdir().unwrap();
    let store = crate::store::Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("headers.db").display()
    ))
    .await
    .unwrap();
    let service = service_for(store.clone(), directory.path());
    let created = model_with_headers(&store).await;
    let mut input = created.clone().redact_secrets().into_input();
    input.custom_headers = serde_json::json!({
        "Authorization": "Bearer new",
        "X-Tenant": "tenant-b"
    });

    let updated = service
        .update_model(&created.model_hash, &input)
        .await
        .unwrap();
    assert_eq!(updated.custom_headers["Authorization"], "Bearer new");
    assert_eq!(updated.custom_headers["X-Tenant"], "tenant-b");

    input.custom_headers = serde_json::json!({"X-Tenant": "tenant-b"});
    let deleted = service
        .update_model(&updated.model_hash, &input)
        .await
        .unwrap();
    assert!(deleted.custom_headers.get("Authorization").is_none());
    assert_eq!(deleted.custom_headers["X-Tenant"], "tenant-b");
}

/// 显式清空语义:空串敏感头直接清除,不再回填;api_key 模型层要求非空,
/// 清空会被校验拒绝(而不是静默回填)。
#[tokio::test]
async fn empty_secrets_clear_headers_but_api_key_stays_required() {
    let directory = tempfile::tempdir().unwrap();
    let store = crate::store::Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("clear.db").display()
    ))
    .await
    .unwrap();
    let service = service_for(store.clone(), directory.path());
    let created = model_with_headers(&store).await;
    let mut input = created.clone().redact_secrets().into_input();

    input.custom_headers = serde_json::json!({
        "Authorization": "",
        "X-Tenant": "tenant-a"
    });
    let updated = service
        .update_model(&created.model_hash, &input)
        .await
        .unwrap();
    assert_eq!(updated.custom_headers["Authorization"], "");
    assert_eq!(updated.custom_headers["X-Tenant"], "tenant-a");
    assert_eq!(updated.api_key, "secret");

    input.api_key = String::new();
    let rejected = service.update_model(&created.model_hash, &input).await;
    assert!(matches!(rejected, Err(crate::Error::Config(_))));
}

/// 复制模型从存储中的未脱敏配置克隆,不经编辑器往返。
#[tokio::test]
async fn duplicate_clones_secrets_from_the_stored_model() {
    let directory = tempfile::tempdir().unwrap();
    let store = crate::store::Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("duplicate.db").display()
    ))
    .await
    .unwrap();
    let service = service_for(store.clone(), directory.path());
    let created = model_with_headers(&store).await;

    let copy = service
        .duplicate_model(&created.model_hash, "Header Model 副本".into(), 2)
        .await
        .unwrap();
    let second = service
        .duplicate_model(&created.model_hash, "Another copy".into(), 3)
        .await
        .unwrap();
    assert_ne!(copy.model_hash, second.model_hash);
    assert!(copy.model_id.is_empty());
    let mut draft = copy.clone().into_input();
    draft.display_name = "Renamed draft".into();
    let saved = service
        .update_model(&copy.model_hash, &draft)
        .await
        .unwrap();
    assert_eq!(saved.model_hash, copy.model_hash);
    draft.model_id = "new-upstream-model".into();
    let completed = service
        .update_model(&copy.model_hash, &draft)
        .await
        .unwrap();
    assert_ne!(completed.model_hash, copy.model_hash);
    assert_eq!(
        completed.model_hash,
        crate::model::ModelDirectory::model_hash(&draft).unwrap()
    );

    assert_ne!(copy.model_hash, created.model_hash);
    assert_eq!(copy.display_name, "Header Model 副本");
    assert_eq!(copy.sort_order, 2);
    assert_eq!(copy.api_key, "secret");
    assert_eq!(copy.custom_headers["Authorization"], "Bearer token");
    assert_eq!(copy.custom_headers["X-Tenant"], "tenant-a");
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
