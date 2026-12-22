use super::*;
use crate::model_catalog::test_support as catalog_fixture;

fn model_input(group_name: Option<&str>) -> ModelConfigInput {
    ModelConfigInput {
        sort_order: 0,
        display_name: "Test Model".into(),
        group_name: group_name.map(String::from),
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
        context_window_tokens: None,
        max_completion_tokens: None,
        supports_images: false,
    }
}

fn input(name: &str) -> ModelConfigInput {
    ModelConfigInput {
        sort_order: 1,
        display_name: name.into(),
        group_name: None,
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
        context_window_tokens: Some(200_000),
        max_completion_tokens: Some(8_192),
        supports_images: false,
    }
}

#[tokio::test]
async fn group_name_round_trips_without_changing_model_identity() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let created = catalog_fixture::create_model(&store, &model_input(Some("  My Group  ")))
        .await
        .unwrap();
    assert_eq!(created.group_name.as_deref(), Some("My Group"));

    let renamed =
        catalog_fixture::update_model(&store, &created.model_hash, &model_input(Some("Renamed")))
            .await
            .unwrap();
    assert_eq!(renamed.model_hash, created.model_hash);
    assert_eq!(renamed.group_name.as_deref(), Some("Renamed"));

    let cleared =
        catalog_fixture::update_model(&store, &created.model_hash, &model_input(Some("   ")))
            .await
            .unwrap();
    assert_eq!(cleared.model_hash, created.model_hash);
    assert_eq!(cleared.group_name, None);
}

#[tokio::test]
async fn model_configuration_round_trips_and_updates_identity() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let created = catalog_fixture::create_model(&store, &input("Model A"))
        .await
        .unwrap();
    assert_eq!(created.model_hash.len(), 6);
    assert_eq!(created.custom_headers["x-client"], "cursor-byok");
    assert_eq!(store.models().await.unwrap().len(), 1);

    let renamed = catalog_fixture::update_model(&store, &created.model_hash, &input("Renamed"))
        .await
        .unwrap();
    assert_eq!(renamed.model_hash, created.model_hash);

    let mut rekeyed = input("Model A");
    rekeyed.api_key = "another-key".into();
    let updated = catalog_fixture::update_model(&store, &created.model_hash, &rekeyed)
        .await
        .unwrap();
    assert_ne!(updated.model_hash, created.model_hash);
    assert!(store.model(&created.model_hash).await.unwrap().is_none());

    catalog_fixture::delete_model(&store, &updated.model_hash)
        .await
        .unwrap();
    assert!(store.models().await.unwrap().is_empty());
}

#[tokio::test]
async fn default_variant_columns_round_trip() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let mut original = input("Model A");
    original.context_window_tokens = None;
    let created = catalog_fixture::create_model(&store, &original)
        .await
        .unwrap();
    assert_eq!(created.default_context.as_deref(), Some("1m"));
    assert_eq!(created.default_effort.as_deref(), Some("high"));

    let mut updated_input = original.clone();
    updated_input.default_context = Some(" 200K ".into());
    updated_input.default_effort = Some("low".into());
    let updated = catalog_fixture::update_model(&store, &created.model_hash, &updated_input)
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
    let cleared = catalog_fixture::update_model(&store, &created.model_hash, &cleared_input)
        .await
        .unwrap();
    assert_eq!(cleared.default_context.as_deref(), Some("200k"));
    assert_eq!(cleared.default_effort.as_deref(), Some("low"));
}

#[tokio::test]
async fn empty_axes_persist_and_clear_defaults_across_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", directory.path().join("axes.db").display());
    let store = Store::connect(&url).await.unwrap();
    let empty = model_input(None);
    let created = catalog_fixture::create_model(&store, &empty).await.unwrap();
    assert!(created.effort_options.is_empty());
    assert!(created.context_options.is_empty());
    assert_eq!(created.default_effort, None);
    assert_eq!(created.default_context, None);

    let mut configured = empty.clone();
    configured.effort_options = vec!["low".into(), "high".into()];
    configured.context_options = vec!["200k".into(), "1m".into()];
    configured.default_effort = Some("high".into());
    configured.default_context = Some("1m".into());
    let updated = catalog_fixture::update_model(&store, &created.model_hash, &configured)
        .await
        .unwrap();
    assert_eq!(updated.default_effort.as_deref(), Some("high"));
    assert_eq!(updated.default_context.as_deref(), Some("1m"));

    configured.effort_options.clear();
    configured.context_options.clear();
    let cleared = catalog_fixture::update_model(&store, &created.model_hash, &configured)
        .await
        .unwrap();
    assert_eq!(cleared.default_effort, None);
    assert_eq!(cleared.default_context, None);
    assert!(cleared.effort_options.is_empty());
    assert!(cleared.context_options.is_empty());
    store.pool().close().await;
    drop(store);
    let reopened = Store::connect(&url).await.unwrap();
    let loaded = reopened.model(&cleared.model_hash).await.unwrap().unwrap();
    assert!(loaded.effort_options.is_empty());
    assert!(loaded.context_options.is_empty());
    assert_eq!(loaded.default_effort, None);
    assert_eq!(loaded.default_context, None);
}

#[tokio::test]
async fn persisted_invalid_effort_reads_verbatim_and_is_rejected_on_next_save() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let created = catalog_fixture::create_model(&store, &input("Model A"))
        .await
        .unwrap();
    sqlx::query(
        "UPDATE model_configs SET effort_options_json = ?, default_effort = ? WHERE model_hash = ?",
    )
    .bind(r#"["turbo","low"]"#)
    .bind("turbo")
    .bind(&created.model_hash)
    .execute(store.pool())
    .await
    .unwrap();

    let stored = store.model(&created.model_hash).await.unwrap().unwrap();
    assert_eq!(stored.effort_options, vec!["turbo", "low"]);
    assert_eq!(stored.default_effort.as_deref(), Some("turbo"));

    let error = catalog_fixture::update_model(&store, &created.model_hash, &stored.into_input())
        .await
        .unwrap_err();
    assert!(
        matches!(error, Error::ModelValidation(ref message) if message.contains("unsupported effort option: turbo")),
        "{error}"
    );
    let stored = store.model(&created.model_hash).await.unwrap().unwrap();
    assert_eq!(stored.effort_options, vec!["turbo", "low"]);
}

#[tokio::test]
async fn extra_params_remain_unvalidated_passthrough() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let mut value = input("Extra Params");
    value.openai_extra_params = serde_json::json!({
        "reasoning_effort": "turbo",
        "effort": "ultra",
        "service_tier": "priority"
    });
    let saved = catalog_fixture::create_model(&store, &value).await.unwrap();
    assert_eq!(saved.openai_extra_params["reasoning_effort"], "turbo");
    assert_eq!(saved.openai_extra_params["effort"], "ultra");
    assert_eq!(saved.openai_extra_params["service_tier"], "priority");
}

#[tokio::test]
async fn model_lookup_only_matches_the_exact_unified_id() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let saved = catalog_fixture::create_model(&store, &input("Model A"))
        .await
        .unwrap();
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
    let model = catalog_fixture::create_model(&store, &input("Named Model"))
        .await
        .unwrap();
    for key in [
        "Named Model".to_owned(),
        format!("{}-1m-low-fast", model.model_hash),
    ] {
        let models = store.models().await.unwrap();
        let directory = crate::model::ModelDirectory::new(&models, &[]).unwrap();
        let selection = crate::model::resolve_commit_model(&directory, &key).unwrap();
        let saved = crate::model_catalog::test_support::write_commit_settings(
            &store,
            crate::store::CommitSettings {
                mode: crate::store::CommitMode::Custom,
                model_id: selection.id().to_owned(),
                parameters: selection.parameters().clone(),
                ..Default::default()
            },
        )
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
    assert!(crate::model::resolve_commit_model(&directory, "unknown").is_err());
}

#[tokio::test]
async fn updating_identity_rolls_back_commit_and_call_references_on_failure() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let model = catalog_fixture::create_model(&store, &input("Commit"))
        .await
        .unwrap();
    crate::model_catalog::test_support::write_commit_settings(
        &store,
        crate::store::CommitSettings {
            mode: crate::store::CommitMode::Custom,
            model_id: model.model_hash.clone(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    add_linked_call(&store, &model.model_hash).await;
    let before = configuration_snapshot(&store).await;
    sqlx::query("CREATE TRIGGER reject_model_update BEFORE UPDATE ON model_configs BEGIN SELECT RAISE(ABORT, 'model update failed'); END")
        .execute(store.pool())
        .await
        .unwrap();
    let hash = model.model_hash.clone();
    let mut changed = model.into_input();
    changed.api_key = "new-key".into();
    let error = catalog_fixture::update_model(&store, &hash, &changed)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("model update failed"), "{error}");
    assert_eq!(configuration_snapshot(&store).await, before);
}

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
    let created = catalog_fixture::create_model(&store, &value).await.unwrap();
    assert!(!created.supports_images);

    value.supports_images = true;
    let updated = catalog_fixture::update_model(&store, &created.model_hash, &value)
        .await
        .unwrap();
    assert_eq!(updated.model_hash, created.model_hash);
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
