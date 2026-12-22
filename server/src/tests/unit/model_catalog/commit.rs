use std::time::Duration;

use super::*;

fn custom_commit(model_id: &str, prompt: &str) -> CommitSettings {
    CommitSettings {
        mode: CommitMode::Custom,
        model_id: model_id.into(),
        parameters: crate::model::SelectionParameters {
            context: Some("stale".into()),
            reasoning: Some("high".into()),
            fast: Some(true),
        },
        prompt: prompt.into(),
        prompt_locale: CommitPromptLocale::EnUs,
    }
}

fn builtin_input(model_id: &str) -> crate::model::ModelConfigInput {
    crate::model::ModelConfigInput {
        sort_order: 1,
        display_name: format!("Builtin {model_id}"),
        group_name: None,
        base_url: "https://api.example.com/v1".into(),
        use_full_url: false,
        api_key: "secret-key".into(),
        tooltip_data: "note".into(),
        model_id: model_id.into(),
        fast_model_id: String::new(),
        default_context: None,
        default_effort: None,
        effort_options: vec!["low".into(), "high".into()],
        context_options: vec!["200k".into(), "1m".into()],
        openai_endpoint: "/v1/responses".into(),
        openai_extra_params_enabled: false,
        openai_extra_params: serde_json::json!({}),
        custom_headers_enabled: false,
        custom_headers: serde_json::json!({}),
        context_window_tokens: None,
        max_completion_tokens: None,
        supports_images: false,
    }
}

async fn cold_unready_fixture() -> (tempfile::TempDir, Store, PluginRegistry, ModelCatalog) {
    let root = tempfile::tempdir().unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        root.path().join("cold-commit.db").display()
    ))
    .await
    .unwrap();
    let plugins = PluginRegistry::at(
        store.clone(),
        PluginRuntime::at(root.path().join("plugins/runtime")).unwrap(),
        "test".into(),
        root.path().to_path_buf(),
    )
    .unwrap();
    plugins.set_runtime_ready_for_test(false);
    let catalog = ModelCatalog::new(store.clone(), plugins.clone());
    (root, store, plugins, catalog)
}

async fn wait_gate_held(plugins: &PluginRegistry) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !plugins.model_gate_held_for_test() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("shared model gate must be held while waiting on the store write lock");
}

#[tokio::test]
async fn custom_builtin_commit_save_resolves_and_persists_prompt_and_defaults() {
    let f = fixture().await;
    let created = f
        .catalog
        .create_models(&[target("commit-model")])
        .await
        .unwrap();
    let hash = created[0].model_hash.clone();
    let saved = f
        .catalog
        .set_commit_settings(custom_commit(&format!("  {hash}  "), "  saved prompt  "))
        .await
        .unwrap();
    assert_eq!(saved.mode, CommitMode::Custom);
    assert_eq!(saved.model_id, hash);
    assert_eq!(saved.prompt, "saved prompt");
    assert_eq!(saved.prompt_locale, CommitPromptLocale::EnUs);
    let directory =
        crate::model::ModelDirectory::new(&f.store.models().await.unwrap(), &[]).unwrap();
    let expected = crate::model::resolve_commit_model(&directory, &hash).unwrap();
    assert_eq!(&saved.parameters, expected.parameters());
    assert_eq!(f.store.commit_settings().await.unwrap(), saved);

    let direct = f
        .catalog
        .set_commit_settings(CommitSettings {
            mode: CommitMode::Direct,
            model_id: "stale".into(),
            parameters: crate::model::SelectionParameters {
                context: Some("1m".into()),
                ..Default::default()
            },
            prompt: " direct ".into(),
            prompt_locale: CommitPromptLocale::ZhCn,
        })
        .await
        .unwrap();
    assert_eq!(direct.mode, CommitMode::Direct);
    assert!(direct.model_id.is_empty());
    assert_eq!(direct.parameters, Default::default());
    assert_eq!(direct.prompt, "direct");
    assert_eq!(direct.prompt_locale, CommitPromptLocale::ZhCn);
    assert_eq!(f.store.commit_settings().await.unwrap(), direct);
    f.plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn cold_unready_builtin_custom_commit_saves_with_empty_plugin_snapshot() {
    let (_root, store, plugins, catalog) = cold_unready_fixture().await;
    let model = crate::model_catalog::test_support::create_model(
        &store,
        &builtin_input("cold-commit-model"),
    )
    .await
    .unwrap();
    assert!(plugins.configured_models().await.unwrap().is_empty());
    let saved = catalog
        .set_commit_settings(custom_commit(&model.model_hash, " cold prompt "))
        .await
        .unwrap();
    assert_eq!(saved.mode, CommitMode::Custom);
    assert_eq!(saved.model_id, model.model_hash);
    assert_eq!(saved.prompt, "cold prompt");
    assert_eq!(store.commit_settings().await.unwrap(), saved);
    let (gate, configured) = plugins.lock_configured_models().await.unwrap();
    drop(gate);
    assert!(
        configured.is_empty(),
        "cold unready runtime keeps the empty plugin snapshot"
    );
    plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn cold_unready_rejects_unavailable_plugin_commit_selection() {
    let (_root, store, plugins, catalog) = cold_unready_fixture().await;
    let plugin_id = crate::model::ModelDirectory::plugin_model_id(
        "dev.offline",
        "provider",
        "unavailable-model",
    );
    let persisted = CommitSettings {
        mode: CommitMode::Custom,
        model_id: plugin_id.clone(),
        parameters: Default::default(),
        prompt: "keep".into(),
        prompt_locale: CommitPromptLocale::EnUs,
    };
    crate::model_catalog::test_support::write_commit_settings(&store, persisted.clone())
        .await
        .unwrap();
    let error = catalog
        .set_commit_settings(custom_commit(&plugin_id, "must not persist"))
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("not configured or is disabled"),
        "{error}"
    );
    assert_eq!(store.commit_settings().await.unwrap(), persisted);
    plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn custom_commit_save_resolves_configured_plugin_model_with_overrides() {
    let f = fixture().await;
    f.plugins.set_runtime_ready_for_test(true);
    let descriptor = f
        .plugins
        .seed_catalog_model_for_test("dev.commit", "provider", "plugin-model", "Plugin Model")
        .await
        .unwrap();
    f.plugins
        .set_plugin_model_override_for_test(
            &descriptor.id,
            PluginModelOverride {
                display_name: Some("Override".into()),
                effort_options: Some(vec!["low".into(), "high".into()]),
                default_effort: Some("high".into()),
                context_options: Some(vec!["200k".into()]),
                default_context: Some("200k".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let configured = f.plugins.configured_models().await.unwrap();
    assert_eq!(configured.len(), 1);
    assert_eq!(configured[0].display_name, "Override");

    let saved = f
        .catalog
        .set_commit_settings(custom_commit(&descriptor.id, "keep"))
        .await
        .unwrap();
    assert_eq!(saved.mode, CommitMode::Custom);
    assert_eq!(saved.model_id, descriptor.id);
    assert_eq!(saved.parameters.reasoning.as_deref(), Some("high"));
    assert_eq!(saved.parameters.context.as_deref(), Some("200k"));
    assert_eq!(saved.prompt, "keep");
    f.plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn unavailable_plugin_selection_stays_saved_and_generation_fails_closed() {
    let f = fixture().await;
    f.plugins.set_runtime_ready_for_test(true);
    let first = f
        .plugins
        .seed_catalog_model_for_test("dev.first", "provider", "same-model", "Same Model")
        .await
        .unwrap();
    let second = f
        .plugins
        .seed_catalog_model_for_test("dev.second", "provider", "same-model", "Same Model")
        .await
        .unwrap();
    assert_ne!(first.id, second.id);
    let saved = f
        .catalog
        .set_commit_settings(custom_commit(&first.id, "keep"))
        .await
        .unwrap();
    assert_eq!(saved.model_id, first.id);

    f.plugins
        .set_disabled_plugin_models(descriptor_disabled(&first.id))
        .await
        .unwrap();
    let rejected = f
        .catalog
        .set_commit_settings(custom_commit(&first.id, "must not persist"))
        .await
        .unwrap_err();
    assert!(
        rejected
            .to_string()
            .contains("not configured or is disabled"),
        "{rejected}"
    );
    let persisted = f.store.commit_settings().await.unwrap();
    assert_eq!(persisted.mode, CommitMode::Custom);
    assert_eq!(persisted.model_id, first.id);
    assert_eq!(persisted.prompt, "keep");

    let directory = crate::model_catalog::configured_directory(&f.store, Some(&f.plugins))
        .await
        .unwrap();
    let generation = crate::model::resolve_commit_model(&directory, &first.id).unwrap_err();
    assert!(
        generation
            .to_string()
            .contains("not configured or is disabled"),
        "{generation}"
    );
    assert_eq!(
        crate::model::resolve_commit_model(&directory, &second.id)
            .unwrap()
            .id(),
        second.id,
        "sibling configured model stays selectable"
    );
    f.plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn resource_and_account_changes_leave_saved_reference_intact_and_fail_closed() {
    let f = fixture().await;
    f.plugins.set_runtime_ready_for_test(true);
    let descriptor = f
        .plugins
        .seed_catalog_model_with_resource_for_test(
            "dev.accounts",
            "provider",
            Some("account"),
            "account-model",
            "Account Model",
        )
        .await
        .unwrap();
    // Provider has models but no enabled resource yet: not configured.
    let missing_resource = f
        .catalog
        .set_commit_settings(custom_commit(&descriptor.id, "keep"))
        .await
        .unwrap_err();
    assert!(
        missing_resource
            .to_string()
            .contains("not configured or is disabled"),
        "{missing_resource}"
    );
    let account_id = f
        .plugins
        .seed_resource_for_test("dev.accounts", "account", "primary")
        .await
        .unwrap();
    let saved = f
        .catalog
        .set_commit_settings(custom_commit(&descriptor.id, "keep"))
        .await
        .unwrap();
    assert_eq!(saved.model_id, descriptor.id);

    f.plugins
        .set_disabled_plugin_accounts(HashSet::from([account_id]))
        .await
        .unwrap();
    let rejected = f
        .catalog
        .set_commit_settings(custom_commit(&descriptor.id, "stale"))
        .await
        .unwrap_err();
    assert!(
        rejected
            .to_string()
            .contains("not configured or is disabled"),
        "{rejected}"
    );
    assert_eq!(f.store.commit_settings().await.unwrap(), saved);
    let directory = crate::model_catalog::configured_directory(&f.store, Some(&f.plugins))
        .await
        .unwrap();
    assert!(crate::model::resolve_commit_model(&directory, &descriptor.id).is_err());
    f.plugins.shutdown().await.unwrap();
}

fn descriptor_disabled(id: &str) -> HashSet<String> {
    HashSet::from([id.to_owned()])
}

#[tokio::test]
async fn builtin_identity_update_rewrites_saved_reference_and_delete_resets_to_direct() {
    let f = fixture().await;
    let created = f
        .catalog
        .create_models(&[target("commit-model")])
        .await
        .unwrap();
    let hash = created[0].model_hash.clone();
    f.catalog
        .set_commit_settings(custom_commit(&hash, "Keep prompt"))
        .await
        .unwrap();
    let mut changed = created[0].clone().into_input();
    changed.api_key = "replacement-key".into();
    let renamed = f
        .catalog
        .update_models(&[update_item(
            &hash,
            crate::model_catalog::test_support::target_input(&changed),
        )])
        .await
        .unwrap()
        .remove(0);
    assert_ne!(renamed.model_hash, hash);
    let tracked = f.store.commit_settings().await.unwrap();
    assert_eq!(tracked.mode, CommitMode::Custom);
    assert_eq!(tracked.model_id, renamed.model_hash);
    assert_eq!(tracked.prompt, "Keep prompt");

    f.catalog.delete_model(&renamed.model_hash).await.unwrap();
    let reset = f.store.commit_settings().await.unwrap();
    assert_eq!(reset.mode, CommitMode::Direct);
    assert!(reset.model_id.is_empty());
    assert_eq!(reset.parameters, Default::default());
    assert_eq!(reset.prompt, "Keep prompt");
    f.plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn corrupt_commit_row_blocks_identity_maintenance_without_partial_writes() {
    let f = fixture().await;
    let created = f
        .catalog
        .create_models(&[target("commit-model")])
        .await
        .unwrap();
    let hash = created[0].model_hash.clone();
    f.catalog
        .set_commit_settings(custom_commit(&hash, "keep"))
        .await
        .unwrap();
    sqlx::query(
        "UPDATE service_settings SET value_json = 'not json' WHERE setting_key = 'commit_settings'",
    )
    .execute(f.store.pool())
    .await
    .unwrap();
    let mut changed = created[0].clone().into_input();
    changed.api_key = "replacement-key".into();
    let error = f
        .catalog
        .update_models(&[update_item(
            &hash,
            crate::model_catalog::test_support::target_input(&changed),
        )])
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("invalid commit_settings"),
        "{error}"
    );
    assert_eq!(
        f.store
            .model(&hash)
            .await
            .unwrap()
            .map(|model| model.api_key),
        Some("secret-key".into())
    );
    let stored: Option<String> = sqlx::query_scalar(
        "SELECT value_json FROM service_settings WHERE setting_key = 'commit_settings'",
    )
    .fetch_optional(f.store.pool())
    .await
    .unwrap();
    assert_eq!(stored.as_deref(), Some("not json"));
    assert_eq!(f.store.models().await.unwrap().len(), 1);
    f.plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn commit_saves_wait_for_the_shared_gate_for_custom_and_direct_modes() {
    let f = fixture().await;
    let created = f
        .catalog
        .create_models(&[target("commit-model")])
        .await
        .unwrap();
    let hash = created[0].model_hash.clone();
    let gate = f.plugins.lock_model_writes().await;
    let mut custom = Box::pin(
        f.catalog
            .set_commit_settings(custom_commit(&hash, "custom")),
    );
    let mut direct = Box::pin(f.catalog.set_commit_settings(CommitSettings {
        mode: CommitMode::Direct,
        prompt: "direct".into(),
        ..Default::default()
    }));
    assert!(
        futures_util::poll!(custom.as_mut()).is_pending(),
        "custom commit saves must wait for the shared gate"
    );
    assert!(
        futures_util::poll!(direct.as_mut()).is_pending(),
        "direct commit saves must wait for the shared gate"
    );
    drop(gate);
    custom.await.unwrap();
    direct.await.unwrap();
    assert_eq!(
        f.store.commit_settings().await.unwrap().mode,
        CommitMode::Direct
    );
    f.plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn commit_save_holds_gate_while_waiting_for_store_writes_and_blocks_mutations() {
    let f = fixture().await;
    let created = f
        .catalog
        .create_models(&[target("commit-model")])
        .await
        .unwrap();
    let hash = created[0].model_hash.clone();
    let store_write = f.store.lock_writes().await;
    let catalog = f.catalog.clone();
    let requested = hash.clone();
    let save = tokio::spawn(async move {
        catalog
            .set_commit_settings(custom_commit(&requested, "saved first"))
            .await
    });
    wait_gate_held(&f.plugins).await;
    let mut competing = Box::pin(f.catalog.delete_model(&hash));
    assert!(
        futures_util::poll!(competing.as_mut()).is_pending(),
        "model delete must wait for the shared gate held by commit save"
    );
    drop(store_write);
    let saved = save.await.unwrap().unwrap();
    assert_eq!(saved.model_id, hash);
    assert_eq!(saved.prompt, "saved first");
    competing.await.unwrap();
    let reset = f.store.commit_settings().await.unwrap();
    assert_eq!(reset.mode, CommitMode::Direct);
    assert_eq!(reset.prompt, "saved first");
    assert!(f.store.model(&hash).await.unwrap().is_none());
    f.plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn commit_save_serializes_with_builtin_identity_update_and_delete() {
    for _ in 0..5 {
        let f = fixture().await;
        let created = f
            .catalog
            .create_models(&[target("commit-model")])
            .await
            .unwrap();
        let hash = created[0].model_hash.clone();
        f.catalog
            .set_commit_settings(custom_commit(&hash, "original"))
            .await
            .unwrap();
        let mut changed = created[0].clone().into_input();
        changed.api_key = "replacement-key".into();
        let update_item = update_item(
            &hash,
            crate::model_catalog::test_support::target_input(&changed),
        );
        let updates = [update_item];
        let (save, update) = tokio::join!(
            f.catalog
                .set_commit_settings(custom_commit(&hash, "saved first")),
            f.catalog.update_models(&updates),
        );
        let renamed = update.unwrap().remove(0);
        assert_ne!(renamed.model_hash, hash);
        let settings = f.store.commit_settings().await.unwrap();
        assert_eq!(settings.mode, CommitMode::Custom);
        assert_eq!(settings.model_id, renamed.model_hash);
        assert!(
            matches!(settings.prompt.as_str(), "original" | "saved first"),
            "prompt must come from one serialized writer: {}",
            settings.prompt
        );
        if save.is_ok() {
            assert_eq!(settings.prompt, "saved first");
        } else {
            assert_eq!(settings.prompt, "original");
        }
        f.plugins.shutdown().await.unwrap();

        let f = fixture().await;
        let created = f
            .catalog
            .create_models(&[target("commit-model")])
            .await
            .unwrap();
        let hash = created[0].model_hash.clone();
        f.catalog
            .set_commit_settings(custom_commit(&hash, "original"))
            .await
            .unwrap();
        let requested = hash.clone();
        let catalog = f.catalog.clone();
        let delete = f.catalog.clone();
        let (save, deleted) = tokio::join!(
            catalog.set_commit_settings(custom_commit(&requested, "saved first")),
            delete.delete_model(&hash),
        );
        deleted.unwrap();
        let settings = f.store.commit_settings().await.unwrap();
        assert_eq!(settings.mode, CommitMode::Direct);
        assert!(settings.model_id.is_empty());
        assert_eq!(settings.parameters, Default::default());
        assert!(
            matches!(settings.prompt.as_str(), "original" | "saved first"),
            "prompt must come from one serialized writer: {}",
            settings.prompt
        );
        if save.is_ok() {
            assert_eq!(settings.prompt, "saved first");
        } else {
            assert_eq!(settings.prompt, "original");
        }
        assert!(f.store.model(&hash).await.unwrap().is_none());
        f.plugins.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn clear_data_leaves_saved_commit_reference_intact_and_generation_fails_closed() {
    let f = fixture().await;
    f.plugins.set_runtime_ready_for_test(true);
    let descriptor = f
        .plugins
        .seed_catalog_model_for_test("dev.clear", "provider", "plugin-model", "Plugin Model")
        .await
        .unwrap();
    let saved = f
        .catalog
        .set_commit_settings(custom_commit(&descriptor.id, "keep"))
        .await
        .unwrap();
    assert_eq!(saved.model_id, descriptor.id);

    f.plugins.clear_data("dev.clear").await.unwrap();
    assert_eq!(f.store.commit_settings().await.unwrap(), saved);
    let directory = crate::model_catalog::configured_directory(&f.store, Some(&f.plugins))
        .await
        .unwrap();
    assert!(crate::model::resolve_commit_model(&directory, &descriptor.id).is_err());
    let rejected = f
        .catalog
        .set_commit_settings(custom_commit(&descriptor.id, "stale"))
        .await
        .unwrap_err();
    assert!(
        rejected
            .to_string()
            .contains("not configured or is disabled"),
        "{rejected}"
    );
    assert_eq!(f.store.commit_settings().await.unwrap(), saved);
    f.plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn commit_save_serializes_with_plugin_override_and_disabled_writes() {
    let f = fixture().await;
    f.plugins.set_runtime_ready_for_test(true);
    let descriptor = f
        .plugins
        .seed_catalog_model_with_resource_for_test(
            "dev.commit",
            "provider",
            Some("account"),
            "plugin-model",
            "Plugin Model",
        )
        .await
        .unwrap();
    f.plugins
        .seed_resource_for_test("dev.commit", "account", "primary")
        .await
        .unwrap();
    let store_write = f.store.lock_writes().await;
    let catalog = f.catalog.clone();
    let descriptor_id = descriptor.id.clone();
    let save = tokio::spawn(async move {
        catalog
            .set_commit_settings(custom_commit(&descriptor_id, "keep"))
            .await
    });
    wait_gate_held(&f.plugins).await;
    let plugins = f.plugins.clone();
    let disabled_id = descriptor.id.clone();
    let mut disable_models =
        Box::pin(plugins.set_disabled_plugin_models(HashSet::from([disabled_id])));
    let override_registry = f.plugins.clone();
    let mut override_save = Box::pin(override_registry.set_plugin_model_override_for_test(
        &descriptor.id,
        PluginModelOverride {
            max_output_tokens: Some(4096),
            ..Default::default()
        },
    ));
    assert!(
        futures_util::poll!(disable_models.as_mut()).is_pending(),
        "disabled-model writes must wait for the shared gate held by commit save"
    );
    assert!(
        futures_util::poll!(override_save.as_mut()).is_pending(),
        "override writes must wait for the shared gate held by commit save"
    );
    drop(store_write);
    let saved = save.await.unwrap().unwrap();
    assert_eq!(saved.model_id, descriptor.id);
    assert_eq!(saved.prompt, "keep");
    disable_models.await.unwrap();
    override_save.await.unwrap();
    let persisted = f.store.commit_settings().await.unwrap();
    assert_eq!(persisted.mode, CommitMode::Custom);
    assert_eq!(persisted.model_id, descriptor.id);
    let directory = crate::model_catalog::configured_directory(&f.store, Some(&f.plugins))
        .await
        .unwrap();
    assert!(crate::model::resolve_commit_model(&directory, &descriptor.id).is_err());
    f.plugins.shutdown().await.unwrap();
}
