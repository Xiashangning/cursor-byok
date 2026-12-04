use super::*;

#[test]
fn resource_view_serializes_current_retry_at_ms_contract_and_expires_cooling() {
    let mut record = ResourceRecord {
        id: "id".into(),
        key: "account".into(),
        private_data: serde_json::json!({"token":"secret"}),
        state: ResourceState::Cooling {
            retry_at_ms: Some(i64::MAX),
            message: None,
        },
        created_at_ms: 0,
        updated_at_ms: 0,
    };
    let presentation = || ResourcePresentation {
        display_name: "Account".into(),
        tier: None,
        metrics: vec![],
    };
    let value =
        serde_json::to_value(PluginResourceView::from_record(&record, presentation())).unwrap();
    assert_eq!(value["state"]["retryAtMs"], i64::MAX);
    assert!(value["state"].get("retry_at_ms").is_none());
    assert!(!value.to_string().contains("secret"));
    record.state = ResourceState::Cooling {
        retry_at_ms: Some(0),
        message: Some("expired".into()),
    };
    assert_eq!(
        serde_json::to_value(PluginResourceView::from_record(&record, presentation())).unwrap()
            ["state"],
        serde_json::json!({"status":"ready"})
    );
    record.state = ResourceState::Cooling {
        retry_at_ms: None,
        message: Some("no deadline".into()),
    };
    assert_eq!(
        serde_json::to_value(PluginResourceView::from_record(&record, presentation())).unwrap()
            ["state"],
        serde_json::json!({"status":"ready"}),
        "a legal cooling state without a deadline is immediately available"
    );
}

#[test]
fn descriptor_ids_include_plugin_provider_and_upstream() {
    let provider = ProviderDefinition {
        id: "codex".into(),
        display_name: serde_json::Value::Null,
        description: serde_json::Value::Null,
        provider_type: "openai".into(),
        resource_type: None,
        has_models: true,
        has_notes: false,
    };
    let model = StoredModel {
        id: "org/gpt-5".into(),
        display_name: "GPT-5".into(),
        description: None,
        max_output_tokens: None,
        images: false,
        effort_options: Vec::new(),
        context_options: Vec::new(),
        private_data: serde_json::Value::Null,
    };
    let descriptor = PluginModelDescriptor::new("dev.example", "Example", "", &provider, &model);
    assert_eq!(
        descriptor.id,
        crate::model::ModelDirectory::plugin_model_id("dev.example", "codex", "org/gpt-5")
    );
    assert_eq!(descriptor.model_id, "org/gpt-5");
    // Execution metadata and the encoded identity refer to the same provider.
    assert_eq!(descriptor.provider_id, "codex");
    assert_eq!(descriptor.plugin_id, "dev.example");
}

#[test]
fn override_replaces_only_the_fields_it_provides() {
    let provider = ProviderDefinition {
        id: "codex".into(),
        display_name: serde_json::Value::Null,
        description: serde_json::Value::Null,
        provider_type: "openai".into(),
        resource_type: None,
        has_models: true,
        has_notes: false,
    };
    let model = StoredModel {
        id: "gpt-5".into(),
        display_name: "GPT-5".into(),
        description: Some("plugin default".into()),
        max_output_tokens: None,
        images: false,
        effort_options: Vec::new(),
        context_options: Vec::new(),
        private_data: serde_json::Value::Null,
    };
    let base = PluginModelDescriptor::new("dev.example", "Example", "", &provider, &model);
    assert_eq!(
        base.effort_options,
        DEFAULT_EFFORT_OPTIONS
            .iter()
            .map(|value| (*value).to_owned())
            .collect::<Vec<_>>()
    );

    let merged = base.clone().with_override(&PluginModelOverride {
        tooltip: Some("user tooltip".into()),
        ..PluginModelOverride::default()
    });
    assert_eq!(merged.display_name, "GPT-5");
    assert_eq!(merged.description.as_deref(), Some("user tooltip"));
    assert_eq!(merged.effort_options, base.effort_options);
    assert_eq!(merged.context_options, base.context_options);
    assert_eq!(merged.max_output_tokens, None);
    assert_eq!(merged.default_effort, None);
    assert_eq!(merged.default_context, None);

    let merged = base.with_override(&PluginModelOverride {
        display_name: Some(String::new()),
        effort_options: Some(vec!["low".into()]),
        context_options: Some(vec!["1m".into()]),
        max_output_tokens: Some(65_536),
        default_effort: Some("high".into()),
        default_context: Some("1m".into()),
        ..PluginModelOverride::default()
    });
    // 空名称不生效(空白归一是写入时的职责),其余字段整体替换默认轴。
    assert_eq!(merged.display_name, "GPT-5");
    assert_eq!(merged.effort_options, vec!["low"]);
    assert_eq!(merged.context_options, vec!["1m"]);
    assert_eq!(merged.max_output_tokens, Some(65_536));
    assert_eq!(merged.default_effort.as_deref(), Some("high"));
    assert_eq!(merged.default_context.as_deref(), Some("1m"));
}

#[test]
fn override_merges_request_headers_and_extra_params() {
    let provider = ProviderDefinition {
        id: "kimi".into(),
        display_name: serde_json::Value::Null,
        description: serde_json::Value::Null,
        provider_type: "kimi".into(),
        resource_type: None,
        has_models: true,
        has_notes: false,
    };
    let model = StoredModel {
        id: "kimi-for-coding".into(),
        display_name: "Kimi".into(),
        description: None,
        max_output_tokens: None,
        images: false,
        effort_options: Vec::new(),
        context_options: Vec::new(),
        private_data: serde_json::Value::Null,
    };
    let base = PluginModelDescriptor::new("dev.kimi", "Kimi", "", &provider, &model);
    let merged = base.with_override(&PluginModelOverride {
        custom_headers_enabled: Some(true),
        custom_headers: Some(std::collections::HashMap::from([(
            "X-Tenant".into(),
            "tenant-a".into(),
        )])),
        extra_params_enabled: Some(true),
        extra_params: Some(serde_json::json!({"temperature": 0.2})),
        ..PluginModelOverride::default()
    });
    assert!(merged.custom_headers_enabled);
    assert_eq!(
        merged.custom_headers.get("X-Tenant").map(String::as_str),
        Some("tenant-a")
    );
    assert!(merged.extra_params_enabled);
    assert_eq!(merged.extra_params, serde_json::json!({"temperature": 0.2}));

    let redacted = merged.redact_secrets();
    assert_eq!(redacted.custom_headers["X-Tenant"], "tenant-a");
    let mut with_secret = redacted.clone();
    with_secret
        .custom_headers
        .insert("Authorization".into(), "Bearer secret".into());
    let redacted = with_secret.redact_secrets();
    assert_eq!(
        redacted.custom_headers["Authorization"],
        crate::model::REDACTED_SECRET
    );
    assert_eq!(redacted.custom_headers["X-Tenant"], "tenant-a");
}

#[test]
fn plugin_options_replace_the_host_defaults() {
    let provider = ProviderDefinition {
        id: "qoder".into(),
        display_name: serde_json::Value::Null,
        description: serde_json::Value::Null,
        provider_type: "qoder".into(),
        resource_type: None,
        has_models: true,
        has_notes: false,
    };
    let model = StoredModel {
        id: "qmodel_38max".into(),
        display_name: "Qwen3.8-Max".into(),
        description: None,
        max_output_tokens: None,
        images: true,
        effort_options: vec!["low".into(), "medium".into(), "xhigh".into()],
        context_options: vec!["200k".into(), "400k".into(), "1m".into()],
        private_data: serde_json::Value::Null,
    };
    let base = PluginModelDescriptor::new("dev.example", "Example", "", &provider, &model);
    assert_eq!(base.effort_options, vec!["low", "medium", "xhigh"]);
    assert_eq!(base.context_options, vec!["200k", "400k", "1m"]);

    // 用户覆盖仍然优先于插件提供的档位。
    let merged = base.with_override(&PluginModelOverride {
        context_options: Some(vec!["1m".into()]),
        ..PluginModelOverride::default()
    });
    assert_eq!(merged.effort_options, vec!["low", "medium", "xhigh"]);
    assert_eq!(merged.context_options, vec!["1m"]);
}

/// 显式空 Effort 轴归一为 `(None, None)` 后，`with_override` 走 None
/// 跳过路径，恢复插件声明的轴；不会把宿主五档写进描述符。
#[test]
fn cleared_effort_override_restores_the_plugin_axis() {
    let provider = ProviderDefinition {
        id: "qoder".into(),
        display_name: serde_json::Value::Null,
        description: serde_json::Value::Null,
        provider_type: "qoder".into(),
        resource_type: None,
        has_models: true,
        has_notes: false,
    };
    let model = StoredModel {
        id: "qmodel_38max".into(),
        display_name: "Qwen3.8-Max".into(),
        description: None,
        max_output_tokens: None,
        images: false,
        effort_options: vec!["low".into(), "high".into()],
        context_options: vec!["200k".into()],
        private_data: serde_json::Value::Null,
    };
    let base = PluginModelDescriptor::new("dev.example", "Example", "", &provider, &model);

    let (effort_options, default_effort) =
        crate::model::normalize_plugin_effort_override(Some(Vec::new()), Some("high".into()));
    assert_eq!(
        (effort_options.clone(), default_effort.clone()),
        (None, None)
    );

    let merged = base.with_override(&PluginModelOverride {
        effort_options,
        default_effort,
        ..PluginModelOverride::default()
    });
    assert_eq!(merged.effort_options, vec!["low", "high"]);
    assert_eq!(merged.default_effort, None);
}

/// The Fast variant and image capability are user overrides on the descriptor;
/// an empty Fast id means "no configured variant" and disables Fast support.
#[test]
fn fast_variant_and_image_capability_follow_the_override() {
    let provider = ProviderDefinition {
        id: "qoder".into(),
        display_name: serde_json::Value::Null,
        description: serde_json::Value::Null,
        provider_type: "qoder".into(),
        resource_type: None,
        has_models: true,
        has_notes: false,
    };
    let model = StoredModel {
        id: "qmodel_38max".into(),
        display_name: "Qwen3.8-Max".into(),
        description: None,
        max_output_tokens: None,
        images: false,
        effort_options: Vec::new(),
        context_options: Vec::new(),
        private_data: serde_json::Value::Null,
    };
    let base = PluginModelDescriptor::new("dev.example", "Example", "", &provider, &model);
    assert_eq!(base.fast_model_id, None);
    assert!(!base.images);

    let merged = base.clone().with_override(&PluginModelOverride {
        fast_model_id: Some("qmodel_38max-fast".into()),
        supports_images: Some(true),
        ..PluginModelOverride::default()
    });
    assert_eq!(merged.fast_model_id.as_deref(), Some("qmodel_38max-fast"));
    assert!(merged.images);

    let disabled = merged.with_override(&PluginModelOverride {
        supports_images: Some(false),
        ..PluginModelOverride::default()
    });
    assert!(!disabled.images);

    // Clearing the Fast id normalizes to None and disables Fast support.
    assert_eq!(
        PluginModelOverride {
            fast_model_id: Some("   ".into()),
            ..PluginModelOverride::default()
        }
        .normalized()
        .fast_model_id,
        None
    );
    let cleared = base.with_override(&PluginModelOverride::default());
    assert_eq!(cleared.fast_model_id, None);
    assert!(!cleared.images);
}

/// `PluginModelOverride::normalized()` never stores an empty effort axis, so
/// the only way a descriptor reader sees `Some([])` is a damaged/hand-edited
/// `plugin_model_overrides` row. That row must read as "no effort override":
/// the plugin-declared axis survives, other overrides still apply, and neither a
/// debug assertion nor a release-time axis clear is acceptable.
#[tokio::test]
async fn damaged_empty_effort_override_row_keeps_the_plugin_axis() {
    let database = tempfile::tempdir().unwrap();
    let store = crate::store::Store::connect(&format!(
        "sqlite://{}",
        database.path().join("test.db").display()
    ))
    .await
    .unwrap();
    // Bypass the normalizing save entry: this is the raw row an external edit or
    // a future writer could leave behind. The production read path stays as is.
    sqlx::query(
        "INSERT INTO service_settings(setting_key, value_json) VALUES (?, ?) \
         ON CONFLICT(setting_key) DO UPDATE SET value_json = excluded.value_json",
    )
    .bind("plugin_model_overrides")
    .bind(r#"{"07929241":{"displayName":"Custom","effortOptions":[]}}"#)
    .execute(store.pool())
    .await
    .unwrap();
    let overrides = store.plugin_model_overrides().await.unwrap();
    let damaged = overrides.get("07929241").expect("the damaged row is read");
    assert_eq!(damaged.effort_options, Some(vec![]));
    assert_eq!(damaged.display_name.as_deref(), Some("Custom"));

    let provider = ProviderDefinition {
        id: "qoder".into(),
        display_name: serde_json::Value::Null,
        description: serde_json::Value::Null,
        provider_type: "qoder".into(),
        resource_type: None,
        has_models: true,
        has_notes: false,
    };
    let model = StoredModel {
        id: "qmodel_38max".into(),
        display_name: "Qwen3.8-Max".into(),
        description: None,
        max_output_tokens: None,
        images: false,
        effort_options: vec!["low".into(), "high".into()],
        context_options: vec!["200k".into()],
        private_data: serde_json::Value::Null,
    };
    let base = PluginModelDescriptor::new("dev.example", "Example", "", &provider, &model);
    let merged = base.with_override(damaged);
    assert_eq!(
        merged.effort_options,
        vec!["low", "high"],
        "a damaged empty axis restores the plugin axis"
    );
    assert_eq!(merged.context_options, vec!["200k"]);
    assert_eq!(merged.default_effort, None);
    assert_eq!(merged.default_context, None);
    assert_eq!(merged.display_name, "Custom", "other overrides still apply");
}
