use super::*;
use crate::model::OPENAI_CHAT_ENDPOINT;

#[test]
fn model_responses_omit_provider_credentials() {
    let config = ModelConfig {
        model_hash: "hash".into(),
        display_name: "Model".into(),
        base_url: "https://example.com".into(),
        api_key: "secret".into(),
        model_id: "model".into(),
        openai_endpoint: OPENAI_CHAT_ENDPOINT.into(),
        custom_headers_enabled: true,
        custom_headers: serde_json::json!({
            "Authorization": "Bearer secret",
            "X-Api-Key": "secret",
            "X-Auth-Token": "secret",
            "X-Auth-Key": "secret",
            "Ocp-Apim-Subscription-Key": "secret",
            "X-Goog-Api-Key": "secret",
            "X-Arbitrary-Credential": "secret",
            "X-Api-Keys": "secret",
            "X-Refresh-Tokens": "secret",
            "X-Secrets": "secret",
            "X-Passwords": "secret",
            "X-Signatures": "secret",
            "X-Cookies": "secret",
            "X-Tenant": "public",
            "X-Token-Count": "12"
        }),
        ..Default::default()
    };

    let value = serde_json::to_value(config.redact_secrets()).unwrap();
    assert_eq!(value["api_key"], crate::model::REDACTED_SECRET);
    assert_eq!(
        value["custom_headers"],
        serde_json::json!({
            "Authorization": crate::model::REDACTED_SECRET,
            "X-Api-Key": crate::model::REDACTED_SECRET,
            "X-Auth-Token": crate::model::REDACTED_SECRET,
            "X-Auth-Key": crate::model::REDACTED_SECRET,
            "Ocp-Apim-Subscription-Key": crate::model::REDACTED_SECRET,
            "X-Goog-Api-Key": crate::model::REDACTED_SECRET,
            "X-Arbitrary-Credential": crate::model::REDACTED_SECRET,
            "X-Api-Keys": crate::model::REDACTED_SECRET,
            "X-Refresh-Tokens": crate::model::REDACTED_SECRET,
            "X-Secrets": crate::model::REDACTED_SECRET,
            "X-Passwords": crate::model::REDACTED_SECRET,
            "X-Signatures": crate::model::REDACTED_SECRET,
            "X-Cookies": crate::model::REDACTED_SECRET,
            "X-Tenant": "public",
            "X-Token-Count": "12"
        })
    );
    assert!(!value.to_string().contains("secret"));
}

/// R2-1: the shared rule must understand separator/camel-case words without
/// treating token counters or ordinary words as credentials.
#[test]
fn sensitive_name_covers_key_auth_signature_without_token_counter_false_positives() {
    for name in [
        "X-Auth-Key",
        "Ocp-Apim-Subscription-Key",
        "XAuthKey",
        "OcpApimSubscriptionKey",
        "x-auth-key",
        "ocp_apim_subscription_key",
        "auth",
        "key",
        "signature",
        "sig",
        "accessKey",
        "client_secret",
        "api_keys",
        "access_keys",
        "private_keys",
        "signing_keys",
        "apiKeys",
        "refresh_tokens",
        "access_tokens",
        "id_tokens",
        "secrets",
        "passwords",
        "signatures",
        "cookies",
        "clientSecrets",
        "X-Api-Keys",
        "X-Refresh-Tokens",
    ] {
        assert!(
            crate::model::is_sensitive_name(name),
            "{name} must be sensitive"
        );
    }
    for name in [
        "max_tokens",
        "total_tokens",
        "prompt_tokens",
        "input_tokens",
        "output_tokens",
        "completion_tokens",
        "context_tokens",
        "cache_read_tokens",
        "cached_tokens",
        "max_output_tokens",
        "reasoning_tokens",
        "max_token",
        "total_token",
        "prompt_token",
        "token_count",
        "tokens",
        "monkey",
        "monkeys",
        "secretary",
        "secretaries",
        "keynote",
        "keynotes",
    ] {
        assert!(
            !crate::model::is_sensitive_name(name),
            "{name} must stay visible"
        );
    }
}

/// F5: the editor round-trips redacted placeholders. Every header hidden by the
/// shared sensitive-name rule must be restored from the stored configuration.
#[test]
fn redacted_custom_headers_are_restored_on_update() {
    let previous = serde_json::json!({
        "X-Auth-Token": "stored-token",
        "X-Tenant": "public"
    });
    let mut next = serde_json::json!({
        "X-Auth-Token": crate::model::REDACTED_SECRET,
        "X-Tenant": "public"
    });
    let restored = super::super::service::restore_redacted_headers(&mut next, &previous);
    assert_eq!(restored, 1);
    assert_eq!(next["X-Auth-Token"], "stored-token");
    assert_eq!(next["X-Tenant"], "public");
}

/// 分组设置整批保存——占位符密钥回填、未编辑字段保持、坏条目整体回滚。
#[tokio::test]
async fn control_group_batch_applies_atomically_with_placeholder_backfill() {
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let service = super::super::test_support::service_for(store.clone(), directory.path());
    let mut first_input = crate::model::ModelConfigInput {
        sort_order: 0,
        display_name: "First".into(),
        group_name: None,
        model_type: crate::model::ModelType::OpenAi,
        base_url: "https://first.example.com/v1/responses".into(),
        use_full_url: true,
        api_key: "secret".into(),
        tooltip_data: "First".into(),
        model_id: "model-first".into(),
        fast_model_id: String::new(),
        default_context: None,
        default_effort: None,
        effort_options: Vec::new(),
        context_options: Vec::new(),
        openai_endpoint: crate::model::OPENAI_RESPONSES_ENDPOINT.into(),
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
    };
    first_input.effort_options = vec!["low".into(), "high".into()];
    let first = store.create_model(&first_input).await.unwrap();
    let mut second_input = first_input.clone();
    second_input.model_id = "model-second".into();
    let second = store.create_model(&second_input).await.unwrap();

    // 成功批:占位符密钥回填(身份不变),编辑字段生效,响应脱敏。
    let saved = service
        .update_model_group(&[
            crate::model::ModelGroupEdit {
                model_hash: first.model_hash.clone(),
                group_name: Some("Group".into()),
                base_url: None,
                api_key: Some(crate::model::REDACTED_SECRET.into()),
            },
            crate::model::ModelGroupEdit {
                model_hash: second.model_hash.clone(),
                group_name: Some("Group".into()),
                base_url: None,
                api_key: Some(crate::model::REDACTED_SECRET.into()),
            },
        ])
        .await
        .unwrap();
    assert_eq!(saved.len(), 2);
    let first_after = saved
        .iter()
        .find(|model| model.model_hash == first.model_hash)
        .expect("placeholder key keeps identity");
    // 服务层返回未脱敏配置(响应脱敏由 handler 的 redact 统一负责);
    // 占位符回填保持密钥原值与身份。
    assert_eq!(first_after.api_key, "secret");
    assert_eq!(first_after.group_name.as_deref(), Some("Group"));
    assert_eq!(first_after.model_hash, first.model_hash);
    // 坏条目(缺失模型):整批失败,已应用条目保持原状。
    let failed = service
        .update_model_group(&[
            crate::model::ModelGroupEdit {
                model_hash: first.model_hash.clone(),
                group_name: Some("Renamed".into()),
                base_url: None,
                api_key: None,
            },
            crate::model::ModelGroupEdit {
                model_hash: "missing".into(),
                group_name: Some("Renamed".into()),
                base_url: None,
                api_key: None,
            },
        ])
        .await;
    assert!(failed.is_err());
    let after_failure = store.model(&first.model_hash).await.unwrap().unwrap();
    assert_eq!(after_failure.group_name.as_deref(), Some("Group"));
}

/// 控制层创建/更新/复制入口与存储层共用 model::configuration 的
/// Effort 归一 —— 桌面分组保存与编辑器保存(POST /models、
/// 分组保存/编辑器保存共用的 create/update 入口对 provider 域外 effort
/// 显式返回 Config;复制已保存的合法模型仍走同一入口。
#[tokio::test]
async fn control_save_entries_reject_foreign_effort_axes_explicitly() {
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let service = super::super::test_support::service_for(store, directory.path());
    let mut input = crate::model::ModelConfigInput {
        sort_order: 0,
        display_name: "Custom Axis".into(),
        group_name: None,
        model_type: crate::model::ModelType::OpenAi,
        base_url: "https://example.com/v1/responses".into(),
        use_full_url: true,
        api_key: "secret".into(),
        tooltip_data: "Custom Axis".into(),
        model_id: "model-a".into(),
        fast_model_id: String::new(),
        default_context: None,
        default_effort: Some("low".into()),
        effort_options: vec!["low".into(), "high".into()],
        context_options: Vec::new(),
        openai_endpoint: crate::model::OPENAI_RESPONSES_ENDPOINT.into(),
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
        supports_images: true,
    };

    let created = service.create_models(&[input.clone()]).await.unwrap();
    assert_eq!(created[0].effort_options, vec!["low", "high"]);
    assert_eq!(created[0].default_effort.as_deref(), Some("low"));
    assert!(created[0].supports_images);

    // 空轴清默认；控制层创建入口不再返回 Config。
    let mut empty = input.clone();
    empty.model_id = "model-empty".into();
    empty.effort_options.clear();
    empty.default_effort = Some("high".into());
    let saved_empty = service.create_models(&[empty]).await.unwrap();
    assert!(saved_empty[0].effort_options.is_empty());
    assert_eq!(saved_empty[0].default_effort, None);

    // 轴外 provider 合法默认回轴首项。
    let mut off_axis = input.clone();
    off_axis.model_id = "model-off-axis".into();
    off_axis.default_effort = Some("max".into());
    let saved_off_axis = service.create_models(&[off_axis]).await.unwrap();
    assert_eq!(saved_off_axis[0].default_effort.as_deref(), Some("low"));

    // 创建/更新入口遇到 provider 域外值必须显式 Config,不再归一。
    input.effort_options = vec!["ultra".into()];
    input.default_effort = Some("ultra".into());
    let error = service
        .update_model(&created[0].model_hash, &input)
        .await
        .unwrap_err();
    assert!(
        matches!(error, crate::Error::Config(ref message) if message.contains("unsupported openai effort option: ultra")),
        "{error}"
    );
    input.model_id = "model-invalid".into();
    let error = service.create_models(&[input]).await.unwrap_err();
    assert!(
        matches!(error, crate::Error::Config(ref message) if message.contains("unsupported openai effort option: ultra")),
        "{error}"
    );

    // 复制入口对已保存的合法模型仍可工作。
    let copy = service
        .duplicate_model(&created[0].model_hash, "Copy".into(), 2)
        .await
        .unwrap();
    assert_eq!(copy.effort_options, created[0].effort_options);
    assert_eq!(copy.default_effort, created[0].default_effort);
    assert!(
        copy.supports_images,
        "duplicate keeps the declared capability"
    );
}

/// The control model request/response contract carries the user-declared
/// image capability; omitted input and a default config both mean false.
#[test]
fn model_json_round_trips_supports_images() {
    let input: crate::model::ModelConfigInput = serde_json::from_value(serde_json::json!({
        "display_name": "Image Model",
        "type": "openai",
        "base_url": "https://example.com/v1/responses",
        "api_key": "secret",
        "tooltip_data": "Image Model",
        "model_id": "model-image",
        "context_window_tokens": null,
        "max_completion_tokens": null,
        "anthropic_max_tokens": null,
        "thinking_budget_tokens": null,
        "supports_images": true
    }))
    .unwrap();
    assert!(input.supports_images);

    let omitted: crate::model::ModelConfigInput = serde_json::from_value(serde_json::json!({
        "display_name": "Text Model",
        "type": "openai",
        "base_url": "https://example.com/v1/responses",
        "api_key": "secret",
        "tooltip_data": "Text Model",
        "model_id": "model-text",
        "context_window_tokens": null,
        "max_completion_tokens": null,
        "anthropic_max_tokens": null,
        "thinking_budget_tokens": null
    }))
    .unwrap();
    assert!(!omitted.supports_images);

    let response = serde_json::to_value(ModelConfig {
        supports_images: true,
        ..Default::default()
    })
    .unwrap();
    assert_eq!(response["supports_images"], true);
    let default_response = serde_json::to_value(ModelConfig::default()).unwrap();
    assert_eq!(default_response["supports_images"], false);
}
