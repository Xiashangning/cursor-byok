use super::*;

fn model_input(group_name: Option<&str>) -> ModelConfigInput {
    ModelConfigInput {
        sort_order: 0,
        display_name: "Test Model".into(),
        group_name: group_name.map(String::from),
        model_type: ModelType::OpenAi,
        base_url: "https://example.com/v1/chat/completions".into(),
        use_full_url: true,
        api_key: "test-key".into(),
        tooltip_data: "Test Model".into(),
        model_id: "test-model".into(),
        fast_model_id: String::new(),
        default_context: None,
        default_effort: None,
        effort_options: Vec::new(),
        context_options: Vec::new(),
        openai_endpoint: crate::model::OPENAI_CHAT_ENDPOINT.into(),
        openai_extra_params_enabled: false,
        openai_extra_params: serde_json::json!({}),
        custom_headers_enabled: false,
        custom_headers: serde_json::json!({}),
        anthropic_extra_params_enabled: false,
        anthropic_extra_params: serde_json::json!({}),
        context_window_tokens: None,
        max_completion_tokens: None,
        anthropic_max_tokens: None,
        thinking_budget_tokens: None,
        supports_images: false,
    }
}

/// 分组名是纯展示字段:入库时去除首尾空白、空串归一为 NULL,
/// 更新分组名不得改变模型身份哈希。
#[tokio::test]
async fn group_name_round_trips_without_changing_model_identity() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("test.db").display()
    ))
    .await
    .unwrap();

    let created = store
        .create_model(&model_input(Some("  My Group  ")))
        .await
        .unwrap();
    assert_eq!(created.group_name.as_deref(), Some("My Group"));

    let renamed = store
        .update_model(&created.model_hash, &model_input(Some("Renamed")))
        .await
        .unwrap();
    assert_eq!(renamed.model_hash, created.model_hash);
    assert_eq!(renamed.group_name.as_deref(), Some("Renamed"));

    let cleared = store
        .update_model(&created.model_hash, &model_input(Some("   ")))
        .await
        .unwrap();
    assert_eq!(cleared.model_hash, created.model_hash);
    assert_eq!(cleared.group_name, None);
}

/// 新增模型默认沿用同一请求主机上已保存的供应商名称;显式名称与其他主机不受影响。
#[tokio::test]
async fn new_models_inherit_the_provider_name_of_their_host() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let mut unnamed = input("A Unnamed");
    unnamed.model_id = "model-unnamed".into();
    assert_eq!(store.create_model(&unnamed).await.unwrap().group_name, None);

    let mut named = input("B Named");
    named.model_id = "model-named".into();
    named.group_name = Some("  Team Gateway  ".into());
    assert_eq!(
        store
            .create_model(&named)
            .await
            .unwrap()
            .group_name
            .as_deref(),
        Some("Team Gateway")
    );

    let mut inherited = input("C Inherited");
    inherited.model_id = "model-inherited".into();
    assert_eq!(
        store
            .create_model(&inherited)
            .await
            .unwrap()
            .group_name
            .as_deref(),
        Some("Team Gateway")
    );

    let mut explicit = input("D Explicit");
    explicit.model_id = "model-explicit".into();
    explicit.group_name = Some("Explicit".into());
    assert_eq!(
        store
            .create_model(&explicit)
            .await
            .unwrap()
            .group_name
            .as_deref(),
        Some("Explicit")
    );

    let mut other_host = input("E Other Host");
    other_host.model_id = "model-other-host".into();
    other_host.base_url = "https://other.example.com/v1/responses".into();
    assert_eq!(
        store.create_model(&other_host).await.unwrap().group_name,
        None
    );
}

fn input(name: &str) -> ModelConfigInput {
    ModelConfigInput {
        sort_order: 1,
        display_name: name.into(),
        group_name: None,
        model_type: ModelType::OpenAi,
        base_url: "https://example.com/v1/responses".into(),
        use_full_url: true,
        api_key: "secret".into(),
        tooltip_data: "Example model".into(),
        model_id: "model-a".into(),
        fast_model_id: String::new(),
        default_context: Some("1m".into()),
        default_effort: Some("high".into()),
        effort_options: vec!["low".into(), "high".into()],
        context_options: vec!["200k".into(), "1m".into()],
        openai_endpoint: "/v1/responses".into(),
        openai_extra_params_enabled: true,
        openai_extra_params: serde_json::json!({"service_tier":"priority"}),
        custom_headers_enabled: true,
        custom_headers: serde_json::json!({"x-client":"cursor-byok"}),
        anthropic_extra_params_enabled: false,
        anthropic_extra_params: serde_json::json!({}),
        context_window_tokens: Some(200_000),
        max_completion_tokens: Some(8_192),
        anthropic_max_tokens: None,
        thinking_budget_tokens: None,
        supports_images: false,
    }
}

#[tokio::test]
async fn model_configuration_round_trips_and_updates_identity() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let created = store.create_model(&input("Model A")).await.unwrap();
    assert_eq!(created.model_hash.len(), 6);
    assert_eq!(created.custom_headers["x-client"], "cursor-byok");
    assert_eq!(store.models().await.unwrap().len(), 1);

    // 展示名不再参与身份:改名保持 ID。
    let renamed = store
        .update_model(&created.model_hash, &input("Renamed"))
        .await
        .unwrap();
    assert_eq!(renamed.model_hash, created.model_hash);

    // 上游模型名或密钥变化才改变身份。
    let mut rekeyed = input("Model A");
    rekeyed.api_key = "another-key".into();
    let updated = store
        .update_model(&created.model_hash, &rekeyed)
        .await
        .unwrap();
    assert_ne!(updated.model_hash, created.model_hash);
    assert!(store.model(&created.model_hash).await.unwrap().is_none());

    store.delete_model(&updated.model_hash).await.unwrap();
    assert!(store.models().await.unwrap().is_empty());
}

/// 无数值窗口时,显式默认档位优先于轴首项;清除显式值才取轴首项。
#[tokio::test]
async fn default_variant_columns_round_trip() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let mut original = input("Model A");
    original.context_window_tokens = None;
    let created = store.create_model(&original).await.unwrap();
    assert_eq!(created.default_context.as_deref(), Some("1m"));
    assert_eq!(created.default_effort.as_deref(), Some("high"));

    let mut updated_input = original.clone();
    updated_input.default_context = Some(" 200K ".into());
    updated_input.default_effort = Some("low".into());
    let updated = store
        .update_model(&created.model_hash, &updated_input)
        .await
        .unwrap();
    assert_eq!(updated.default_context.as_deref(), Some("200k"));
    assert_eq!(updated.default_effort.as_deref(), Some("low"));

    let cleared_input = {
        let mut cleared = original;
        cleared.default_context = None;
        cleared.default_effort = None;
        cleared
    };
    let cleared = store
        .update_model(&created.model_hash, &cleared_input)
        .await
        .unwrap();
    assert_eq!(cleared.default_context.as_deref(), Some("200k"));
    assert_eq!(cleared.default_effort.as_deref(), Some("low"));
}

async fn assert_persisted_axes(store: &Store, expected: &ModelConfig) {
    let loaded = store.model(&expected.model_hash).await.unwrap().unwrap();
    let listed = store.models().await.unwrap();
    assert_eq!(listed.len(), 1);
    for model in [&loaded, &listed[0]] {
        assert_eq!(model.model_hash, expected.model_hash);
        assert_eq!(model.effort_options, expected.effort_options);
        assert_eq!(model.context_options, expected.context_options);
        assert_eq!(model.default_effort, expected.default_effort);
        assert_eq!(model.default_context, expected.default_context);
        assert_eq!(model.context_window_tokens, expected.context_window_tokens);
        let json = serde_json::to_value(model).unwrap();
        assert_eq!(
            json["default_effort"],
            serde_json::json!(expected.default_effort)
        );
        assert_eq!(
            json["default_context"],
            serde_json::json!(expected.default_context)
        );
    }
    let row = sqlx::query("SELECT default_effort, default_context, effort_options_json, context_options_json FROM model_configs WHERE model_hash = ?")
        .bind(&expected.model_hash)
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(
        row.get::<Option<String>, _>("default_effort"),
        expected.default_effort
    );
    assert_eq!(
        row.get::<Option<String>, _>("default_context"),
        expected.default_context
    );
    assert_eq!(
        row.get::<String, _>("effort_options_json"),
        serde_json::to_string(&expected.effort_options).unwrap()
    );
    assert_eq!(
        row.get::<String, _>("context_options_json"),
        serde_json::to_string(&expected.context_options).unwrap()
    );
}

#[tokio::test]
async fn empty_axes_create_update_and_reopen_without_inventing_defaults() {
    let directory = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", directory.path().join("axes.db").display());
    let store = Store::connect(&url).await.unwrap();
    let empty = model_input(None);
    let created = store.create_model(&empty).await.unwrap();
    assert!(created.effort_options.is_empty());
    assert!(created.context_options.is_empty());
    assert_eq!(created.default_effort, None);
    assert_eq!(created.default_context, None);
    assert_persisted_axes(&store, &created).await;

    // The same model can acquire axes, then remove them; no stale defaults survive.
    let mut configured = empty.clone();
    configured.effort_options = vec!["low".into(), "high".into()];
    configured.context_options = vec!["200k".into(), "1m".into()];
    configured.default_effort = Some("high".into());
    configured.default_context = Some("1m".into());
    let updated = store
        .update_model(&created.model_hash, &configured)
        .await
        .unwrap();
    assert_eq!(updated.model_hash, created.model_hash);
    assert_eq!(updated.default_effort.as_deref(), Some("high"));
    assert_eq!(updated.default_context.as_deref(), Some("1m"));
    assert_persisted_axes(&store, &updated).await;

    // Leftover input defaults do not invent capabilities when the axes are cleared.
    configured.effort_options.clear();
    configured.context_options.clear();
    let cleared = store
        .update_model(&created.model_hash, &configured)
        .await
        .unwrap();
    assert_eq!(cleared.model_hash, created.model_hash);
    assert_eq!(cleared.default_effort, None);
    assert_eq!(cleared.default_context, None);
    assert!(cleared.effort_options.is_empty());
    assert!(cleared.context_options.is_empty());
    assert_persisted_axes(&store, &cleared).await;
    store.pool().close().await;
    drop(store);
    let reopened = Store::connect(&url).await.unwrap();
    assert_persisted_axes(&reopened, &cleared).await;
}

#[tokio::test]
async fn effort_and_context_axes_are_persisted_independently() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let mut value = model_input(None);
    value.context_options = vec!["1m".into()];
    value.default_effort = Some("high".into());
    let created = store.create_model(&value).await.unwrap();
    assert!(created.effort_options.is_empty());
    assert_eq!(created.default_effort, None);
    assert_eq!(created.context_options, ["1m"]);
    assert_eq!(created.default_context.as_deref(), Some("1m"));
    assert_persisted_axes(&store, &created).await;

    value.context_options.clear();
    value.default_context = Some("1m".into());
    value.effort_options = vec!["high".into()];
    value.default_effort = Some("high".into());
    let updated = store
        .update_model(&created.model_hash, &value)
        .await
        .unwrap();
    assert!(updated.context_options.is_empty());
    assert_eq!(updated.default_context, None);
    assert_eq!(updated.effort_options, ["high"]);
    assert_eq!(updated.default_effort.as_deref(), Some("high"));
    assert_persisted_axes(&store, &updated).await;
}

#[tokio::test]
async fn context_default_priority_survives_create_update_and_read() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let mut value = input("Context priority");
    // A numerical window is authoritative, even over an explicit named default.
    let created = store.create_model(&value).await.unwrap();
    assert_eq!(created.default_context.as_deref(), Some("200k"));
    assert_eq!(created.context_window_tokens, Some(200_000));
    assert_persisted_axes(&store, &created).await;

    for (window, requested, expected) in [
        (None, Some(" 1000000 "), "1m"),
        (None, Some("1m"), "1m"),
        (None, None, "200k"),
        (None, Some("2m"), "200k"),
        (Some(350_000), Some("1m"), "350000"),
    ] {
        value.context_window_tokens = window;
        value.default_context = requested.map(String::from);
        let saved = store
            .update_model(&created.model_hash, &value)
            .await
            .unwrap();
        assert_eq!(saved.default_context.as_deref(), Some(expected));
        assert_eq!(saved.context_options, ["200k", "1m"]);
        assert_eq!(saved.context_window_tokens, window);
        assert_persisted_axes(&store, &saved).await;
    }
    value.context_options.clear();
    let saved = store
        .update_model(&created.model_hash, &value)
        .await
        .unwrap();
    assert_eq!(saved.context_window_tokens, Some(350_000));
    assert_eq!(saved.default_context.as_deref(), Some("350000"));
    assert!(saved.context_options.is_empty());
    assert_persisted_axes(&store, &saved).await;
}

#[tokio::test]
async fn nonempty_axes_keep_valid_defaults_and_reject_invalid_context_without_writes() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let mut value = input("Axis constraints");
    value.context_window_tokens = None;
    value.effort_options = vec![" HIGH ".into(), "low".into(), "high".into()];
    value.default_effort = Some("LOW".into());
    let created = store.create_model(&value).await.unwrap();
    assert_eq!(created.effort_options, ["high", "low"]);
    assert_eq!(created.default_effort.as_deref(), Some("low"));
    assert_eq!(created.default_context.as_deref(), Some("1m"));
    assert_persisted_axes(&store, &created).await;

    value.default_effort = None;
    let updated = store
        .update_model(&created.model_hash, &value)
        .await
        .unwrap();
    assert_eq!(updated.effort_options, ["high", "low"]);
    assert_eq!(updated.default_effort.as_deref(), Some("high"));
    assert_persisted_axes(&store, &updated).await;

    // 轴外默认(provider 合法档位)回退轴首项,不返回 Config。
    value.default_effort = Some("max".into());
    let updated = store
        .update_model(&created.model_hash, &value)
        .await
        .unwrap();
    assert_eq!(updated.effort_options, ["high", "low"]);
    assert_eq!(updated.default_effort.as_deref(), Some("high"));
    assert_persisted_axes(&store, &updated).await;
    value.default_effort = None;

    let before = serde_json::to_value(store.models().await.unwrap()).unwrap();
    for context in ["0", "0k", "unknown", "-1"] {
        value.context_options = vec![context.into()];
        let error = store
            .update_model(&created.model_hash, &value)
            .await
            .unwrap_err();
        assert!(
            matches!(error, Error::Config(ref message) if message == &format!("invalid model context option: {context}")),
            "{error}"
        );
        value.model_id = format!("invalid-{context}");
        let error = store.create_model(&value).await.unwrap_err();
        assert!(
            matches!(error, Error::Config(ref message) if message == &format!("invalid model context option: {context}")),
            "{error}"
        );
        assert_eq!(
            serde_json::to_value(store.models().await.unwrap()).unwrap(),
            before
        );
    }
}

/// 保存入口拒绝 provider 域外 axis;轴外默认回退轴首项;空轴清默认。
#[tokio::test]
async fn effort_axes_reject_foreign_values_and_normalize_defaults() {
    let store = Store::connect("sqlite::memory:").await.unwrap();

    let mut custom = input("Custom Axis");
    custom.effort_options = vec!["turbo".into(), "low".into(), "HIGH ".into()];
    custom.default_effort = Some("turbo".into());
    let error = store.create_model(&custom).await.unwrap_err();
    assert!(
        matches!(error, Error::Config(ref message) if message.contains("unsupported openai effort option: turbo")),
        "{error}"
    );

    let mut implicit = input("Implicit Default");
    implicit.model_id = "model-implicit".into();
    implicit.effort_options = vec!["turbo".into(), "high".into()];
    implicit.default_effort = None;
    let error = store.create_model(&implicit).await.unwrap_err();
    assert!(
        matches!(error, Error::Config(ref message) if message.contains("unsupported openai effort option: turbo")),
        "{error}"
    );

    let mut invalid = input("All Invalid");
    invalid.model_id = "model-invalid".into();
    invalid.effort_options = vec!["turbo".into(), "  ".into()];
    invalid.default_effort = Some("turbo".into());
    let error = store.create_model(&invalid).await.unwrap_err();
    assert!(
        matches!(error, Error::Config(ref message) if message.contains("unsupported openai effort option: turbo")),
        "{error}"
    );

    // none/minimal/xhigh/max 在 OpenAI 轴上原样保留,默认取有效值。
    let mut extended = input("Extended Axis");
    extended.model_id = "model-extended".into();
    extended.effort_options = vec![
        " NONE ".into(),
        "Minimal".into(),
        "xhigh".into(),
        "max".into(),
    ];
    extended.default_effort = Some("MAX".into());
    let saved = store.create_model(&extended).await.unwrap();
    assert_eq!(
        saved.effort_options,
        vec!["none", "minimal", "xhigh", "max"]
    );
    assert_eq!(saved.default_effort.as_deref(), Some("max"));

    // 空轴清默认,不返回 Config;none/off 也归一为 null。
    let mut empty = input("Empty Axis");
    empty.model_id = "model-empty".into();
    empty.effort_options.clear();
    empty.default_effort = Some("high".into());
    let saved = store.create_model(&empty).await.unwrap();
    assert!(saved.effort_options.is_empty());
    assert_eq!(saved.default_effort, None);
    empty.default_effort = Some("none".into());
    let saved = store.update_model(&saved.model_hash, &empty).await.unwrap();
    assert!(saved.effort_options.is_empty());
    assert_eq!(saved.default_effort, None);
}

/// 读取不清洗(历史非法配置原样可读、可作目录轴);下一次保存必须
/// 显式拒绝,不能再静默“自愈”成另一个轴。
#[tokio::test]
async fn persisted_invalid_effort_reads_verbatim_and_is_rejected_on_next_save() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let created = store.create_model(&input("Model A")).await.unwrap();
    // 模拟历史隐式落库:直接 UPDATE 到白名单外的轴与默认。
    sqlx::query(
        "UPDATE model_configs SET effort_options_json = ?, default_effort = ? WHERE model_hash = ?",
    )
    .bind(r#"["turbo","low"]"#)
    .bind("turbo")
    .bind(&created.model_hash)
    .execute(store.pool())
    .await
    .unwrap();

    // 读取路径不做任何清洗。
    let stored = store.model(&created.model_hash).await.unwrap().unwrap();
    assert_eq!(stored.effort_options, vec!["turbo", "low"]);
    assert_eq!(stored.default_effort.as_deref(), Some("turbo"));

    // 下一次保存(编辑/复制/分组保存同走 normalize_model_input)显式拒绝,
    // 数据库保持原值,等待用户修正。
    let error = store
        .update_model(&created.model_hash, &stored.into_input())
        .await
        .unwrap_err();
    assert!(
        matches!(error, Error::Config(ref message) if message.contains("unsupported openai effort option: turbo")),
        "{error}"
    );
    let stored = store.model(&created.model_hash).await.unwrap().unwrap();
    assert_eq!(stored.effort_options, vec!["turbo", "low"]);
    assert_eq!(stored.default_effort.as_deref(), Some("turbo"));
}

/// 额外参数是高级透传,不受 Effort 白名单/子集校验约束,原样入库。
#[tokio::test]
async fn extra_params_remain_unvalidated_passthrough() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let mut input = input("Extra Params");
    input.openai_extra_params = serde_json::json!({
        "reasoning_effort": "turbo",
        "effort": "ultra",
        "service_tier": "priority"
    });
    let saved = store.create_model(&input).await.unwrap();
    assert_eq!(
        saved.openai_extra_params["reasoning_effort"], "turbo",
        "额外参数不经 Effort 白名单"
    );
    assert_eq!(saved.openai_extra_params["effort"], "ultra");
    assert_eq!(saved.openai_extra_params["service_tier"], "priority");
}

#[tokio::test]
async fn model_lookup_only_matches_the_exact_unified_id() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let saved = store.create_model(&input("Model A")).await.unwrap();

    // 精确 ID 命中;名称、大小写变体与变体 slug 都不再由 store 匹配。
    assert_eq!(
        store
            .model(&saved.model_hash)
            .await
            .unwrap()
            .map(|model| model.model_hash),
        Some(saved.model_hash.clone())
    );
    for key in [
        "model-a".to_string(),
        "Model A".to_string(),
        "MODEL-A".to_string(),
        format!("{}-1m-low", saved.model_hash),
    ] {
        assert!(
            store.model(&key).await.unwrap().is_none(),
            "key {key} must not resolve in the store layer"
        );
    }
}

#[tokio::test]
async fn commit_names_and_slugs_are_saved_as_base_ids() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let model = store.create_model(&input("Named Model")).await.unwrap();
    for key in [
        "Named Model".to_owned(),
        format!("{}-1m-low-fast", model.model_hash),
    ] {
        // Name/slug normalization belongs to the shared resolver, which the
        // control service and the request path both run.
        let models = store.models().await.unwrap();
        let directory = crate::model::ModelDirectory::new(&models, &[]).unwrap();
        let selection = crate::store::resolve_commit_model(&directory, &key).unwrap();
        let saved = store
            .set_commit_settings(crate::store::CommitSettings {
                mode: crate::store::CommitMode::Custom,
                model_id: selection.id().to_owned(),
                parameters: selection.parameters().clone(),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(saved.model_id, model.model_hash);
        if key.ends_with("-fast") {
            assert_eq!(saved.parameters.context.as_deref(), Some("1m"));
            assert_eq!(saved.parameters.reasoning.as_deref(), Some("low"));
            assert_eq!(saved.parameters.fast, Some(true));
        }
    }
    let models = store.models().await.unwrap();
    let directory = crate::model::ModelDirectory::new(&models, &[]).unwrap();
    assert!(crate::store::resolve_commit_model(&directory, "unknown").is_err());
}

#[tokio::test]
async fn checked_writes_reject_cross_source_ids_before_persistence() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let value = input("Builtin");
    let descriptor = crate::plugin::PluginModelDescriptor {
        id: ModelDirectory::model_hash(&value).unwrap(),
        plugin_id: "test".into(),
        plugin_name: "Test".into(),
        provider_id: "provider".into(),
        model_id: "upstream".into(),
        display_name: "Plugin".into(),
        description: None,
        quota_summary: None,
        model_note: None,
        icon: String::new(),
        provider_type: "openai".into(),
        max_output_tokens: None,
        images: false,
        enabled: true,
        fast_model_id: None,
        effort_options: vec![],
        context_options: vec![],
        default_effort: None,
        default_context: None,
        custom_headers_enabled: false,
        custom_headers: Default::default(),
        default_headers: Default::default(),
        extra_params_enabled: false,
        extra_params: serde_json::json!({}),
    };
    let conflict = format!(
        "model ID conflict: '{}' is already configured",
        descriptor.id
    );
    let error = store
        .create_models_checked(
            std::slice::from_ref(&value),
            std::slice::from_ref(&descriptor),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&error, Error::Config(message) if message == &conflict),
        "{error}"
    );
    assert!(store.models().await.unwrap().is_empty());
    let mut other = value.clone();
    other.model_id = "different".into();
    let existing = store.create_model(&other).await.unwrap();
    let error = store
        .update_model_checked(&existing.model_hash, &value, &[descriptor])
        .await
        .unwrap_err();
    assert!(
        matches!(&error, Error::Config(message) if message == &conflict),
        "{error}"
    );
    assert!(store.model(&existing.model_hash).await.unwrap().is_some());
    let error = store.create_model(&other).await.unwrap_err();
    assert!(
        matches!(
            &error,
            Error::Config(message)
                if message
                    == &format!(
                        "model ID conflict: '{}' is already configured",
                        existing.model_hash
                    )
        ),
        "{error}"
    );
}

#[tokio::test]
async fn batch_creation_is_atomic() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let duplicate = input("Model A");
    let error = store
        .create_models(&[duplicate.clone(), duplicate])
        .await
        .unwrap_err();
    assert!(
        matches!(
            &error,
            Error::Config(message) if message == "model configurations must be unique"
        ),
        "{error}"
    );
    assert!(store.models().await.unwrap().is_empty());
}

/// 分组设置整批更新:改名改址生效、占位符密钥回填、显式新密钥换身份、
/// 未编辑字段保持不变。
#[tokio::test]
async fn group_batch_merges_edits_and_backfills_placeholder_keys() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let mut first_input = input("First");
    first_input.model_id = "model-first".into();
    first_input.base_url = "https://first.example.com/v1/chat/completions".into();
    let first = store.create_model(&first_input).await.unwrap();
    let mut second_input = input("Second");
    second_input.model_id = "model-second".into();
    second_input.group_name = Some("Old".into());
    let second = store.create_model(&second_input).await.unwrap();

    let saved = store
        .update_models_group(
            &[
                crate::model::ModelGroupEdit {
                    model_hash: first.model_hash.clone(),
                    group_name: Some(" Group ".into()),
                    base_url: None,
                    api_key: Some(crate::model::REDACTED_SECRET.into()),
                },
                crate::model::ModelGroupEdit {
                    model_hash: second.model_hash.clone(),
                    group_name: Some("Group".into()),
                    base_url: Some("https://group.example.com/v1/chat/completions".into()),
                    api_key: Some("new-key".into()),
                },
            ],
            &[],
        )
        .await
        .unwrap();

    // 占位符密钥与未编辑字段回填自现有配置:身份不变。
    let first_after = &saved
        .iter()
        .find(|model| model.model_hash == first.model_hash)
        .expect("placeholder key back-fill keeps model identity");
    assert_eq!(first_after.api_key, "secret");
    assert_eq!(first_after.group_name.as_deref(), Some("Group"));
    assert_eq!(first_after.base_url, first.base_url);
    assert_eq!(first_after.model_id, "model-first");
    assert_eq!(first_after.effort_options, first.effort_options);
    assert_eq!(first_after.default_effort, first.default_effort);
    assert_eq!(first_after.context_options, first.context_options);
    assert_eq!(first_after.openai_extra_params, first.openai_extra_params);

    // 显式新密钥与新地址换身份:旧哈希消失,新哈希可读(身份 = URL+密钥+上游名)。
    let second_after = saved
        .iter()
        .find(|model| model.model_hash != first.model_hash)
        .expect("edited key re-identifies the model");
    assert_ne!(second_after.model_hash, second.model_hash);
    assert!(store.model(&second.model_hash).await.unwrap().is_none());
    assert_eq!(second_after.api_key, "new-key");
    assert_eq!(second_after.group_name.as_deref(), Some("Group"));
    assert_eq!(
        second_after.base_url,
        "https://group.example.com/v1/chat/completions"
    );
    assert_eq!(second_after.model_id, "model-second");
}

#[tokio::test]
async fn group_patch_keeps_unedited_name_and_can_clear_it() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let mut original = input("Group patch");
    original.group_name = Some("Beta".into());
    let model = store.create_model(&original).await.unwrap();
    let mut edit = crate::model::ModelGroupEdit {
        model_hash: model.model_hash.clone(),
        group_name: None,
        base_url: None,
        api_key: Some(crate::model::REDACTED_SECRET.into()),
    };
    store.update_models_group(&[edit], &[]).await.unwrap();
    assert_eq!(
        store
            .model(&model.model_hash)
            .await
            .unwrap()
            .unwrap()
            .group_name
            .as_deref(),
        Some("Beta")
    );
    edit = crate::model::ModelGroupEdit {
        model_hash: model.model_hash.clone(),
        group_name: Some(String::new()),
        base_url: None,
        api_key: None,
    };
    store.update_models_group(&[edit], &[]).await.unwrap();
    assert_eq!(
        store
            .model(&model.model_hash)
            .await
            .unwrap()
            .unwrap()
            .group_name,
        None
    );
}

/// 坏条目(缺失模型 / 校验失败)整批回滚:任何模型都不落库。
#[tokio::test]
async fn group_batch_fails_atomically_without_partial_application() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let mut first_input = input("First");
    first_input.model_id = "model-first".into();
    let first = store.create_model(&first_input).await.unwrap();
    let mut second_input = input("Second");
    second_input.model_id = "model-second".into();
    let second = store.create_model(&second_input).await.unwrap();

    // 丢失模型:目标哈希不存在,整批失败。
    let missing = store
        .update_models_group(
            &[
                crate::model::ModelGroupEdit {
                    model_hash: first.model_hash.clone(),
                    group_name: Some("Group".into()),
                    base_url: None,
                    api_key: None,
                },
                crate::model::ModelGroupEdit {
                    model_hash: "missing".into(),
                    group_name: Some("Group".into()),
                    base_url: None,
                    api_key: None,
                },
            ],
            &[],
        )
        .await;
    assert!(matches!(missing, Err(Error::RunNotFound(_))));
    assert_eq!(
        store
            .model(&first.model_hash)
            .await
            .unwrap()
            .unwrap()
            .group_name,
        None
    );

    // 坏条目:无效 URL 过不了归一校验,整批失败。
    let invalid = store
        .update_models_group(
            &[
                crate::model::ModelGroupEdit {
                    model_hash: first.model_hash.clone(),
                    group_name: Some("Group".into()),
                    base_url: None,
                    api_key: None,
                },
                crate::model::ModelGroupEdit {
                    model_hash: second.model_hash.clone(),
                    group_name: None,
                    base_url: Some("not-a-url".into()),
                    api_key: None,
                },
            ],
            &[],
        )
        .await;
    assert!(invalid.is_err());
    assert_eq!(
        store
            .model(&first.model_hash)
            .await
            .unwrap()
            .unwrap()
            .group_name,
        None
    );
    assert_eq!(
        store
            .model(&second.model_hash)
            .await
            .unwrap()
            .unwrap()
            .group_name,
        None
    );
    assert_eq!(store.models().await.unwrap().len(), 2);
}

#[tokio::test]
async fn commit_selection_tracks_single_and_group_identity_changes() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let original = store.create_model(&input("Commit")).await.unwrap();
    let selected = store
        .set_commit_settings(crate::store::CommitSettings {
            mode: crate::store::CommitMode::Custom,
            model_id: original.model_hash.clone(),
            prompt: "Keep this prompt".into(),
            parameters: crate::model::SelectionParameters {
                fast: Some(true),
                ..Default::default()
            },
            ..Default::default()
        })
        .await
        .unwrap();
    let mut changed = original.clone().into_input();
    changed.api_key = "replacement-key".into();
    let updated = store
        .update_model(&original.model_hash, &changed)
        .await
        .unwrap();
    assert_ne!(updated.model_hash, original.model_hash);
    let mut expected = selected;
    expected.model_id = updated.model_hash.clone();
    assert_eq!(store.commit_settings().await.unwrap(), expected);

    store
        .update_models_group(
            &[crate::model::ModelGroupEdit {
                model_hash: updated.model_hash.clone(),
                group_name: None,
                base_url: Some("https://other.example/v1/responses".into()),
                api_key: None,
            }],
            &[],
        )
        .await
        .unwrap();
    let models = store.models().await.unwrap();
    assert_ne!(models[0].model_hash, updated.model_hash);
    expected.model_id = models[0].model_hash.clone();
    assert_eq!(store.commit_settings().await.unwrap(), expected);
}

#[tokio::test]
async fn deleting_selected_commit_model_restores_cursor_direct_and_unlinks_calls() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let model = store.create_model(&input("Commit")).await.unwrap();
    store
        .set_commit_settings(crate::store::CommitSettings {
            mode: crate::store::CommitMode::Custom,
            model_id: model.model_hash.clone(),
            parameters: crate::model::SelectionParameters {
                context: Some("1m".into()),
                reasoning: Some("high".into()),
                fast: Some(true),
            },
            prompt: "Keep this prompt".into(),
            prompt_locale: crate::store::CommitPromptLocale::EnUs,
        })
        .await
        .unwrap();
    add_linked_call(&store, &model.model_hash).await;

    store.delete_model(&model.model_hash).await.unwrap();

    assert!(store.model(&model.model_hash).await.unwrap().is_none());
    let settings = store.commit_settings().await.unwrap();
    assert!(settings.is_direct());
    assert_eq!(
        settings,
        crate::store::CommitSettings {
            mode: crate::store::CommitMode::Direct,
            model_id: String::new(),
            parameters: Default::default(),
            prompt: "Keep this prompt".into(),
            prompt_locale: crate::store::CommitPromptLocale::EnUs,
        }
    );
    let call = store.llm_call("linked-call").await.unwrap().unwrap();
    assert_eq!(call.model_hash, None);
    assert_eq!(call.model_id, "upstream");
}

#[tokio::test]
async fn deleting_selected_commit_model_rolls_back_settings_model_and_call_on_failure() {
    for (trigger, expected_error) in [
        (
            "CREATE TRIGGER reject_delete BEFORE UPDATE ON service_settings WHEN NEW.setting_key = 'commit_settings' BEGIN SELECT RAISE(ABORT, 'commit write failed'); END",
            "commit write failed",
        ),
        (
            "CREATE TRIGGER reject_delete BEFORE DELETE ON model_configs WHEN (SELECT json_extract(value_json, '$.model_id') FROM service_settings WHERE setting_key = 'commit_settings') = '' AND (SELECT model_hash FROM llm_calls WHERE call_id = 'linked-call') IS NULL BEGIN SELECT RAISE(ABORT, 'model delete failed after unlink'); END",
            "model delete failed after unlink",
        ),
    ] {
        let store = Store::connect("sqlite::memory:").await.unwrap();
        let model = store.create_model(&input("Commit")).await.unwrap();
        store
            .set_commit_settings(crate::store::CommitSettings {
                mode: crate::store::CommitMode::Custom,
                model_id: model.model_hash.clone(),
                prompt: "Preserve on failure".into(),
                parameters: crate::model::SelectionParameters {
                    fast: Some(true),
                    ..Default::default()
                },
                ..Default::default()
            })
            .await
            .unwrap();
        add_linked_call(&store, &model.model_hash).await;
        let before = configuration_snapshot(&store).await;
        sqlx::query(trigger).execute(store.pool()).await.unwrap();

        let error = store.delete_model(&model.model_hash).await.unwrap_err();
        assert!(error.to_string().contains(expected_error), "{error}");
        assert_eq!(configuration_snapshot(&store).await, before);
    }
}

#[tokio::test]
async fn deleting_unselected_model_preserves_direct_settings_and_missing_settings_row() {
    for saved_direct_settings in [false, true] {
        let store = Store::connect("sqlite::memory:").await.unwrap();
        let model = store.create_model(&input("Unused")).await.unwrap();
        if saved_direct_settings {
            store
                .set_commit_settings(crate::store::CommitSettings {
                    prompt: "Keep the direct preference".into(),
                    ..Default::default()
                })
                .await
                .unwrap();
        }
        add_linked_call(&store, &model.model_hash).await;
        let before = configuration_snapshot(&store).await;

        store.delete_model(&model.model_hash).await.unwrap();

        assert!(store.model(&model.model_hash).await.unwrap().is_none());
        assert_eq!(
            configuration_snapshot(&store).await["commit"],
            before["commit"]
        );
        assert!(store.commit_settings().await.unwrap().is_direct());
        assert_eq!(
            store
                .llm_call("linked-call")
                .await
                .unwrap()
                .unwrap()
                .model_hash,
            None
        );
    }
}

#[tokio::test]
async fn commit_reference_failure_rolls_back_model_identity() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let model = store.create_model(&input("Commit")).await.unwrap();
    store
        .set_commit_settings(crate::store::CommitSettings {
            mode: crate::store::CommitMode::Custom,
            model_id: model.model_hash.clone(),
            ..Default::default()
        })
        .await
        .unwrap();
    sqlx::query("CREATE TRIGGER reject_commit_update BEFORE UPDATE ON service_settings WHEN NEW.setting_key = 'commit_settings' BEGIN SELECT RAISE(ABORT, 'commit write failed'); END")
        .execute(store.pool()).await.unwrap();
    let mut changed = model.clone().into_input();
    changed.api_key = "replacement".into();
    assert!(store
        .update_model(&model.model_hash, &changed)
        .await
        .is_err());
    assert_eq!(
        serde_json::to_value(store.model(&model.model_hash).await.unwrap().unwrap()).unwrap(),
        serde_json::to_value(&model).unwrap()
    );
    assert_eq!(store.models().await.unwrap().len(), 1);
    assert_eq!(
        store.commit_settings().await.unwrap().model_id,
        model.model_hash
    );
}

async fn add_linked_call(store: &Store, hash: &str) {
    sqlx::query(
        "INSERT INTO llm_calls(call_id, invocation_id, conversation_id, provider_call_index,
         model_hash, provider_type, provider_url, request_type, request_url, model_id,
         display_name, status, created_at_ms, message_count, tool_count, detailed)
         VALUES ('linked-call', 'invocation', 'conversation', 0, ?, 'openai-chat',
         'https://example.com', 'openai-chat', 'https://example.com', 'upstream',
         'Linked', 'completed', 1234, 1, 0, 0)",
    )
    .bind(hash)
    .execute(store.pool())
    .await
    .unwrap();
}

#[tokio::test]
async fn linked_calls_use_the_canonical_invocation_identity() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let model = store.create_model(&input("Linked")).await.unwrap();
    add_linked_call(&store, &model.model_hash).await;
    let call = store.llm_call("linked-call").await.unwrap().unwrap();
    assert_eq!(call.invocation_id, "invocation");
    assert_eq!(call.conversation_id, "conversation");
    assert_eq!(call.provider_call_index, 0);
    assert_eq!(call.model_hash.as_deref(), Some(model.model_hash.as_str()));
}

async fn configuration_snapshot(store: &Store) -> serde_json::Value {
    let commit: Option<String> = sqlx::query_scalar(
        "SELECT value_json FROM service_settings WHERE setting_key = 'commit_settings'",
    )
    .fetch_optional(store.pool())
    .await
    .unwrap();
    serde_json::json!({
        "models": store.models().await.unwrap(),
        "calls": store.llm_calls(10).await.unwrap(),
        "commit": commit,
    })
}

#[tokio::test]
async fn deleting_selected_model_rolls_back_when_call_unlink_fails() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let model = store.create_model(&input("Commit")).await.unwrap();
    store
        .set_commit_settings(crate::store::CommitSettings {
            mode: crate::store::CommitMode::Custom,
            model_id: model.model_hash.clone(),
            prompt: "Keep this prompt".into(),
            parameters: crate::model::SelectionParameters {
                fast: Some(true),
                ..Default::default()
            },
            ..Default::default()
        })
        .await
        .unwrap();
    add_linked_call(&store, &model.model_hash).await;
    let before = configuration_snapshot(&store).await;
    // Fire only after Commit clearing has actually happened in this transaction.
    sqlx::query("CREATE TRIGGER reject_call_unlink BEFORE UPDATE OF model_hash ON llm_calls WHEN OLD.model_hash IS NOT NULL AND NEW.model_hash IS NULL AND (SELECT json_extract(value_json, '$.model_id') FROM service_settings WHERE setting_key = 'commit_settings') = '' BEGIN SELECT RAISE(ABORT, 'unlink failed after commit reset'); END")
        .execute(store.pool()).await.unwrap();

    let error = store.delete_model(&model.model_hash).await.unwrap_err();

    assert!(
        error
            .to_string()
            .contains("unlink failed after commit reset"),
        "{error}"
    );
    assert_eq!(configuration_snapshot(&store).await, before);
}

#[tokio::test]
async fn deleting_selected_model_rolls_back_when_delete_affects_zero_rows() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let model = store.create_model(&input("Commit")).await.unwrap();
    store
        .set_commit_settings(crate::store::CommitSettings {
            mode: crate::store::CommitMode::Custom,
            model_id: model.model_hash.clone(),
            prompt: "Keep on zero deleted rows".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    add_linked_call(&store, &model.model_hash).await;
    let before = configuration_snapshot(&store).await;
    // IGNORE returns a successful SQL execution with zero affected rows, only
    // after both earlier writes. This targets the rows_affected guard, not '?'.
    sqlx::query("CREATE TRIGGER skip_model_delete BEFORE DELETE ON model_configs WHEN (SELECT json_extract(value_json, '$.model_id') FROM service_settings WHERE setting_key = 'commit_settings') = '' AND (SELECT model_hash FROM llm_calls WHERE call_id = 'linked-call') IS NULL BEGIN SELECT RAISE(IGNORE); END")
        .execute(store.pool()).await.unwrap();

    let error = store.delete_model(&model.model_hash).await.unwrap_err();

    assert!(
        matches!(error, Error::RunNotFound(ref id) if id == &format!("model {}", model.model_hash)),
        "{error}"
    );
    assert_eq!(configuration_snapshot(&store).await, before);
}

#[tokio::test]
async fn deleting_missing_selected_model_preserves_the_dangling_settings_and_call() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let model = store.create_model(&input("Commit")).await.unwrap();
    store
        .set_commit_settings(crate::store::CommitSettings {
            mode: crate::store::CommitMode::Custom,
            model_id: model.model_hash.clone(),
            prompt: "Do not guess a replacement".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    add_linked_call(&store, &model.model_hash).await;
    // Construct corrupt external state; a failed delete must not repair it by
    // silently committing a switch to direct forwarding.
    sqlx::query("DELETE FROM model_configs WHERE model_hash = ?")
        .bind(&model.model_hash)
        .execute(store.pool())
        .await
        .unwrap();
    let before = configuration_snapshot(&store).await;

    let error = store.delete_model(&model.model_hash).await.unwrap_err();

    assert!(
        matches!(error, Error::RunNotFound(ref id) if id == &format!("model {}", model.model_hash)),
        "{error}"
    );
    assert_eq!(configuration_snapshot(&store).await, before);
}

#[tokio::test]
async fn deleting_model_rolls_back_unlink_when_model_delete_fails() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let removed = store.create_model(&input("Removed")).await.unwrap();
    let mut kept_input = input("Kept");
    kept_input.model_id = "kept".into();
    let kept = store.create_model(&kept_input).await.unwrap();
    let selected = store
        .set_commit_settings(crate::store::CommitSettings {
            mode: crate::store::CommitMode::Custom,
            model_id: kept.model_hash,
            ..Default::default()
        })
        .await
        .unwrap();
    add_linked_call(&store, &removed.model_hash).await;
    let before = configuration_snapshot(&store).await;
    sqlx::query("CREATE TRIGGER reject_model_delete BEFORE DELETE ON model_configs BEGIN SELECT RAISE(ABORT, 'model delete failed'); END")
        .execute(store.pool()).await.unwrap();
    let error = store.delete_model(&removed.model_hash).await.unwrap_err();
    assert!(error.to_string().contains("model delete failed"), "{error}");
    assert_eq!(configuration_snapshot(&store).await, before);
    sqlx::query("DROP TRIGGER reject_model_delete")
        .execute(store.pool())
        .await
        .unwrap();
    store.delete_model(&removed.model_hash).await.unwrap();
    assert!(store.model(&removed.model_hash).await.unwrap().is_none());
    assert_eq!(
        store
            .llm_call("linked-call")
            .await
            .unwrap()
            .unwrap()
            .model_hash,
        None
    );
    assert_eq!(store.commit_settings().await.unwrap(), selected);
}

#[tokio::test]
async fn model_row_update_failure_rolls_back_commit_and_call_references() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let model = store.create_model(&input("Commit")).await.unwrap();
    store
        .set_commit_settings(crate::store::CommitSettings {
            mode: crate::store::CommitMode::Custom,
            model_id: model.model_hash.clone(),
            ..Default::default()
        })
        .await
        .unwrap();
    add_linked_call(&store, &model.model_hash).await;
    let before = configuration_snapshot(&store).await;
    sqlx::query("CREATE TRIGGER reject_model_update BEFORE UPDATE ON model_configs BEGIN SELECT RAISE(ABORT, 'model update failed'); END")
        .execute(store.pool()).await.unwrap();
    let hash = model.model_hash.clone();
    let mut changed = model.into_input();
    changed.api_key = "new-key".into();
    let error = store.update_model(&hash, &changed).await.unwrap_err();
    assert!(error.to_string().contains("model update failed"), "{error}");
    assert_eq!(configuration_snapshot(&store).await, before);
}

#[tokio::test]
async fn reorder_models_rolls_back_when_second_update_fails() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let first = store.create_model(&input("First")).await.unwrap();
    let mut second_input = input("Second");
    second_input.model_id = "second".into();
    second_input.sort_order = 2;
    let second = store.create_model(&second_input).await.unwrap();
    let before = configuration_snapshot(&store).await;
    // The failure fires only after the preceding update has changed Second to 1.
    sqlx::query("CREATE TRIGGER reject_second_reorder BEFORE UPDATE OF sort_order ON model_configs WHEN OLD.display_name = 'First' AND (SELECT sort_order FROM model_configs WHERE display_name = 'Second') = 1 BEGIN SELECT RAISE(ABORT, 'second reorder update failed'); END")
        .execute(store.pool()).await.unwrap();
    let error = store
        .reorder_models(&[second.model_hash, first.model_hash])
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("second reorder update failed"),
        "{error}"
    );
    assert_eq!(configuration_snapshot(&store).await, before);
}

#[tokio::test]
async fn corrupt_commit_settings_reject_deletion_without_overwriting_the_row() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let model = store.create_model(&input("Commit")).await.unwrap();
    sqlx::query("INSERT INTO service_settings(setting_key, value_json) VALUES ('commit_settings', 'not json')")
        .execute(store.pool()).await.unwrap();
    let before = configuration_snapshot(&store).await;
    let error = store.delete_model(&model.model_hash).await.unwrap_err();
    assert!(error.to_string().contains("commit_settings"), "{error}");
    assert!(
        error.to_string().contains("model deletion was not applied"),
        "{error}"
    );
    assert_eq!(configuration_snapshot(&store).await, before);
}

/// A closed pool makes any read fail immediately. While another writer owns
/// the lock, sorting must remain pending rather than reaching that read.
#[tokio::test]
async fn model_sort_waits_for_write_ownership_before_reading() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let write = store.writes.lock().await;
    store.pool().close().await;
    let sorting = store.reorder_models(&[]);
    tokio::pin!(sorting);
    assert!(futures_util::poll!(&mut sorting).is_pending());
    drop(write);
    assert!(sorting.await.is_err());
}

#[tokio::test]
async fn model_order_replacement_validates_complete_model_set() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let first = store.create_model(&input("First")).await.unwrap();
    let mut second_input = input("Second");
    second_input.model_id = "model-b".into();
    second_input.sort_order = 2;
    let second = store.create_model(&second_input).await.unwrap();

    let reordered = store
        .reorder_models(&[second.model_hash.clone(), first.model_hash.clone()])
        .await
        .unwrap();
    assert_eq!(reordered[0].model_hash, second.model_hash);
    assert_eq!(reordered[0].sort_order, 1);
    assert_eq!(reordered[1].model_hash, first.model_hash);
    assert_eq!(reordered[1].sort_order, 2);

    let error = store
        .reorder_models(std::slice::from_ref(&first.model_hash))
        .await
        .unwrap_err();
    assert!(
        matches!(
            &error,
            Error::Config(message)
                if message == "model configuration changed; refresh and try sorting again"
        ),
        "{error}"
    );
    assert_eq!(
        store.models().await.unwrap()[0].model_hash,
        second.model_hash
    );
}

/// Image capability is a persisted, user-declared boolean. Fresh installs
/// default to false; toggling it never changes routing identity.
#[tokio::test]
async fn supports_images_is_a_false_default_persisted_capability() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let column = sqlx::query("PRAGMA table_info(model_configs)")
        .fetch_all(store.pool())
        .await
        .unwrap()
        .into_iter()
        .find(|row| row.get::<String, _>("name") == "supports_images")
        .expect("model_configs.supports_images column");
    assert_eq!(column.get::<i64, _>("notnull"), 1);
    assert_eq!(
        column.get::<Option<String>, _>("dflt_value").as_deref(),
        Some("0")
    );

    let mut value = model_input(None);
    value.supports_images = false;
    let created = store.create_model(&value).await.unwrap();
    assert!(!created.supports_images);
    assert!(
        !store
            .model(&created.model_hash)
            .await
            .unwrap()
            .unwrap()
            .supports_images
    );

    value.supports_images = true;
    let updated = store
        .update_model(&created.model_hash, &value)
        .await
        .unwrap();
    assert_eq!(
        updated.model_hash, created.model_hash,
        "capability is not part of routing identity"
    );
    assert!(updated.supports_images);
    assert!(
        store
            .model(&created.model_hash)
            .await
            .unwrap()
            .unwrap()
            .supports_images
    );
}
