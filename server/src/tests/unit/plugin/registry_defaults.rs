use super::*;

#[tokio::test]
async fn plugin_lifecycle_excludes_its_own_writes_not_other_plugins() {
    let (_root, registry) = test_registry().await;
    let active = registry.lifecycle("com.busy").await.write_owned().await;
    tokio::time::timeout(Duration::from_secs(1), registry.clear_data("com.other"))
        .await
        .unwrap()
        .unwrap();
    let same = registry.clear_data("com.busy");
    tokio::pin!(same);
    assert!(
        tokio::time::timeout(Duration::from_millis(200), &mut same)
            .await
            .is_err(),
        "clear_data must wait for the plugin lifecycle write gate"
    );
    drop(active);
    same.await.unwrap();
}

#[tokio::test]
async fn clear_removes_known_settings_and_also_repairs_a_file_at_the_plugin_path() {
    let (root, registry) = test_registry().await;
    let ids = registry
        .seed_resources("com.clear", "account", vec![free_draft("one")])
        .await;
    let account = ids["one"].clone();
    let model =
        StoredModel::from_definition(&serde_json::json!({"id":"model","displayName":"Model"}))
            .unwrap();
    registry
        .inner
        .state
        .replace_models("com.clear", "provider", &[model])
        .await
        .unwrap();
    let model_id = crate::model::ModelDirectory::plugin_model_id("com.clear", "provider", "model");
    registry
        .inner
        .store
        .set_disabled_plugin_models(&std::collections::HashSet::from([model_id.clone()]))
        .await
        .unwrap();
    registry
        .inner
        .store
        .set_disabled_plugin_accounts(&std::collections::HashSet::from([account.clone()]))
        .await
        .unwrap();
    registry
        .inner
        .store
        .set_plugin_model_override(
            &model_id,
            crate::store::PluginModelOverride {
                display_name: Some("Override".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    registry.clear_data("com.clear").await.unwrap();
    assert!(!registry
        .inner
        .store
        .disabled_plugin_models()
        .await
        .unwrap()
        .contains(&model_id));
    assert!(!registry
        .inner
        .store
        .disabled_plugin_accounts()
        .await
        .unwrap()
        .contains(&account));
    assert!(!registry
        .inner
        .store
        .plugin_model_overrides()
        .await
        .unwrap()
        .contains_key(&model_id));
    assert!(!root.path().join("plugins/data/com.clear").exists());
    let file = root.path().join("plugins/data/com.file");
    std::fs::write(&file, "damaged").unwrap();
    registry.clear_data("com.file").await.unwrap();
    assert!(!file.exists());
}

#[tokio::test]
async fn descriptor_never_invents_enabled_settings_after_a_store_read_error() {
    let (_root, registry) = test_registry().await;
    let entry = PluginEntry { directory:PathBuf::from("/unused"), entry:PathBuf::from("/unused/main.ts"), manifest:serde_json::from_value(serde_json::json!({"apiVersion":1,"id":"com.settings","name":"Settings","version":"1.0.0","entry":"main.ts","icon":"unused.svg"})).unwrap(), definition:serde_json::from_value(serde_json::json!({"providers":[]})).unwrap(), icon:String::new() };
    sqlx::query("DROP TABLE service_settings")
        .execute(registry.inner.store.pool())
        .await
        .unwrap();
    assert!(registry
        .descriptor(&entry, Path::new("deno"))
        .await
        .is_err());
}

#[test]
fn an_omitted_action_target_has_the_same_resource_default_as_the_sdk() {
    let action: super::super::super::descriptor::ResourceActionDefinition =
        serde_json::from_value(serde_json::json!({"id":"action", "displayName":"Action"})).unwrap();
    assert_eq!(action.target, "resource");
}

#[cfg(unix)]
#[tokio::test]
async fn install_reuses_the_collected_entry_and_reports_model_sync_error() {
    use std::os::unix::fs::PermissionsExt;
    let source = tempfile::tempdir().unwrap();
    std::fs::write(source.path().join("plugin.json"), r#"{"apiVersion":1,"id":"com.install","name":"Install","version":"1.0.0","entry":"main.ts","icon":"icon.svg"}"#).unwrap();
    std::fs::write(source.path().join("main.ts"), "export {};").unwrap();
    std::fs::write(
        source.path().join("icon.svg"),
        "<svg xmlns=\"http://www.w3.org/2000/svg\"/>",
    )
    .unwrap();
    let executable = source.path().join("collector.sh");
    let counter = source.path().join("counter");
    std::fs::write(&executable, format!("#!/bin/sh\nprintf x >> '{}'\nprintf '%s\\n' 'CURSOR_BYOK_PLUGIN_DEFINITION:{{\"providers\":[{{\"id\":\"empty\",\"displayName\":\"Empty\",\"providerType\":\"test\",\"hasModels\":true,\"hasNotes\":false}}]}}'\n", counter.display())).unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
    let (_root, mut registry) = test_registry().await;
    Arc::get_mut(&mut registry.inner).unwrap().runtime =
        PluginRuntime::for_test(source.path().join("runtime"), executable).unwrap();
    *registry.inner.entries.write().await = Some(Vec::new());
    let installed = registry.install_plugin(source.path(), false).await.unwrap();
    match installed {
        InstallPluginResponse::Installed {
            model_sync_error, ..
        } => assert!(model_sync_error.is_some()),
        _ => panic!("plugin must be newly installed"),
    }
    assert_eq!(
        std::fs::read_to_string(counter).unwrap(),
        "xx",
        "one collect and one failed worker launch; no second collect after commit"
    );
    assert_eq!(
        registry.inner.entries.read().await.as_ref().unwrap().len(),
        1
    );
    registry.clear_data("com.install").await.unwrap();
    assert!(registry.inner.workers.lock().await.is_empty());
}
