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
        .set_plugin_model_override_for_test(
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

#[tokio::test]
async fn cached_inventory_requires_warmed_logical_cache_and_ignores_lifecycle_locks() {
    let (root, mut registry) = test_registry().await;
    Arc::get_mut(&mut registry.inner).unwrap().runtime = PluginRuntime::for_test(
        root.path().join("test-runtime"),
        PathBuf::from("unused-test-runtime"),
    )
    .unwrap();
    let error = registry.cached_all_models().await.unwrap_err();
    assert!(
        matches!(&error, Error::Config(message) if message.contains("warmed")),
        "{error}"
    );

    let descriptor = registry
        .seed_catalog_model_for_test("com.snapshot", "provider", "model", "Model")
        .await
        .unwrap();
    registry
        .inner
        .store
        .set_disabled_plugin_models(&HashSet::from([descriptor.id.clone()]))
        .await
        .unwrap();
    let inventory = registry.cached_all_models().await.unwrap();
    assert_eq!(inventory.len(), 1);
    assert_eq!(inventory[0].id, descriptor.id);

    let _lifecycle = registry.lifecycle("com.snapshot").await.write_owned().await;
    let inventory = tokio::time::timeout(Duration::from_secs(1), registry.cached_all_models())
        .await
        .expect("cached snapshot must not wait for plugin lifecycle")
        .unwrap();
    assert_eq!(inventory.len(), 1);
}

#[tokio::test]
async fn unready_runtime_keeps_warmed_catalog_inventory() {
    let (_root, registry) = test_registry().await;
    assert!(registry.inner.runtime.executable().is_none());
    let descriptor = registry
        .seed_catalog_model_for_test("com.unready", "provider", "model", "Model")
        .await
        .unwrap();
    let inventory = registry.cached_all_models().await.unwrap();
    assert_eq!(inventory.len(), 1);
    assert_eq!(inventory[0].id, descriptor.id);
    let (gate, inventory) = registry.lock_model_inventory().await.unwrap();
    drop(gate);
    assert_eq!(inventory.len(), 1);
    assert_eq!(inventory[0].id, descriptor.id);
    let (gate, configured) = registry.lock_configured_models().await.unwrap();
    drop(gate);
    assert_eq!(configured.len(), 1);
    assert_eq!(configured[0].id, descriptor.id);
}

#[tokio::test]
async fn cold_unready_inventory_treats_non_model_plugin_data_as_empty() {
    let (_root, registry) = test_registry().await;
    registry
        .seed_resources(
            "com.resources",
            "account",
            vec![ResourceDraft {
                key: "primary".into(),
                private_data: serde_json::json!({"token": "kept"}),
                state: None,
            }],
        )
        .await;
    let (gate, inventory) = registry.lock_model_inventory().await.unwrap();
    drop(gate);
    assert!(inventory.is_empty());
    assert!(registry.inner.entries.read().await.is_none());
}

#[tokio::test]
async fn cold_unready_inventory_fails_closed_when_persisted_models_exist() {
    let (_root, registry) = test_registry().await;
    assert!(registry.inner.entries.read().await.is_none());
    let model = StoredModel::from_definition(&serde_json::json!({
        "id": "persisted",
        "displayName": "Persisted"
    }))
    .unwrap();
    registry
        .inner
        .state
        .replace_models("com.persisted", "provider", &[model])
        .await
        .unwrap();
    let error = registry.lock_model_inventory().await.unwrap_err();
    assert!(
        matches!(&error, Error::Config(message) if message.contains("warmed")),
        "{error}"
    );
    assert!(
        registry.inner.entries.read().await.is_none(),
        "persisted cold state must not warm the entries cache"
    );
}

#[tokio::test]
async fn cold_unready_inventory_fails_closed_when_plugin_data_is_unreadable() {
    let (root, registry) = test_registry().await;
    let data = root.path().join("plugins/data");
    std::fs::remove_dir_all(&data).unwrap();
    std::fs::write(&data, "not a directory").unwrap();
    let error = registry.lock_model_inventory().await.unwrap_err();
    assert!(matches!(error, Error::Io(_)), "{error}");
    assert!(registry.inner.entries.read().await.is_none());
}

#[tokio::test]
async fn cold_inventory_waits_for_readiness_transition_and_retries_outside_gate() {
    let (_root, registry) = test_registry().await;
    assert!(registry.inner.runtime.executable().is_none());
    let gate = registry.lock_model_writes().await;
    let worker = registry.clone();
    let task = tokio::spawn(async move {
        worker
            .lock_model_inventory()
            .await
            .map(|(_, inventory)| inventory.len())
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !task.is_finished(),
        "cold inventory must wait on the gate before deciding"
    );
    registry.set_runtime_ready_for_test(true);
    drop(gate);
    task.await.unwrap().unwrap();
    assert!(registry.inner.entries.read().await.is_some());
}

#[tokio::test]
async fn runtime_readiness_toggle_is_isolated_per_registry() {
    let (_root_a, registry_a) = test_registry().await;
    let (_root_b, registry_b) = test_registry().await;
    registry_a.set_runtime_ready_for_test(true);
    registry_b.set_runtime_ready_for_test(false);
    assert!(registry_a.inner.runtime.executable().is_some());
    assert!(registry_b.inner.runtime.executable().is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn install_entry_cache_update_waits_on_the_shared_model_gate_after_preparation() {
    use std::os::unix::fs::PermissionsExt;
    let source = tempfile::tempdir().unwrap();
    std::fs::write(
        source.path().join("plugin.json"),
        r#"{"apiVersion":1,"id":"com.gated-install","name":"Gated","version":"1.0.0","entry":"main.ts","icon":"icon.svg"}"#,
    )
    .unwrap();
    std::fs::write(source.path().join("main.ts"), "export {};").unwrap();
    std::fs::write(
        source.path().join("icon.svg"),
        "<svg xmlns=\"http://www.w3.org/2000/svg\"/>",
    )
    .unwrap();
    let executable = source.path().join("collector.sh");
    let counter = source.path().join("counter");
    std::fs::write(
        &executable,
        format!(
            "#!/bin/sh\nprintf x >> '{}'\nprintf '%s\\n' 'CURSOR_BYOK_PLUGIN_DEFINITION:{{\"providers\":[{{\"id\":\"empty\",\"displayName\":\"Empty\",\"providerType\":\"test\",\"hasModels\":true,\"hasNotes\":false}}]}}'\n",
            counter.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
    let (_root, mut registry) = test_registry().await;
    Arc::get_mut(&mut registry.inner).unwrap().runtime =
        PluginRuntime::for_test(source.path().join("runtime"), executable).unwrap();
    *registry.inner.entries.write().await = Some(Vec::new());

    let gate = registry.lock_model_writes().await;
    let (done, result) = tokio::sync::oneshot::channel();
    let install_registry = registry.clone();
    tokio::spawn(async move {
        let installed = install_registry.install_plugin(source.path(), false).await;
        let _ = done.send(installed);
    });
    tokio::time::timeout(Duration::from_secs(10), async {
        while !counter.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("install preparation must finish before waiting on the gate");
    assert!(
        registry
            .inner
            .entries
            .read()
            .await
            .as_ref()
            .unwrap()
            .is_empty(),
        "entry cache must not update while preparation is complete but the gate is held"
    );
    drop(gate);
    let installed = result.await.unwrap().unwrap();
    assert!(matches!(installed, InstallPluginResponse::Installed { .. }));
    assert_eq!(
        registry.inner.entries.read().await.as_ref().unwrap().len(),
        1
    );
    registry.clear_data("com.gated-install").await.unwrap();
}

#[cfg(unix)]
async fn models_worker_fixture(
    registry: &PluginRegistry,
    root: &std::path::Path,
    plugin_id: &str,
    models: serde_json::Value,
) -> Option<(PathBuf, PathBuf)> {
    use std::os::unix::fs::PermissionsExt;
    if std::process::Command::new("node")
        .arg("--version")
        .output()
        .is_err()
    {
        return None;
    }
    let plugin_dir = root.join(format!("{plugin_id}-dir"));
    std::fs::create_dir_all(&plugin_dir).unwrap();
    std::fs::write(plugin_dir.join("main.ts"), "export {};").unwrap();
    {
        let mut entries = registry.inner.entries.write().await;
        let entry = entries
            .as_mut()
            .unwrap()
            .iter_mut()
            .find(|entry| entry.manifest.id == plugin_id)
            .unwrap();
        entry.directory = plugin_dir;
        entry.entry = entry.directory.join("main.ts");
    }
    let marker = root.join(format!("{plugin_id}-models-list-prepared"));
    let stub = root.join(format!("{plugin_id}-worker-stub.cjs"));
    let marker_json = serde_json::to_string(&marker.to_string_lossy().to_string()).unwrap();
    std::fs::write(
        &stub,
        format!(
            r#"const fs = require("fs");
const marker = {marker_json};
const models = {models};
let buffer = Buffer.alloc(0);
process.stdin.on("data", (chunk) => {{
  buffer = Buffer.concat([buffer, chunk]);
  while (buffer.length >= 4) {{
    const len = buffer.readUInt32LE(0);
    if (buffer.length < 4 + len) break;
    const message = JSON.parse(buffer.subarray(4, 4 + len).toString("utf8"));
    buffer = buffer.subarray(4 + len);
    if (message.type === "request" && message.method === "models.list") {{
      fs.writeFileSync(marker, "prepared");
      const payload = Buffer.from(JSON.stringify({{type: "result", id: message.id, result: models}}), "utf8");
      const header = Buffer.alloc(4);
      header.writeUInt32LE(payload.length, 0);
      process.stdout.write(Buffer.concat([header, payload]));
    }}
  }}
}});
"#
        ),
    )
    .unwrap();
    let executable = root.join(format!("{plugin_id}-worker.sh"));
    std::fs::write(
        &executable,
        format!("#!/bin/sh\nexec node '{}'\n", stub.display()),
    )
    .unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
    Some((executable, marker))
}

#[cfg(unix)]
#[tokio::test]
async fn sync_models_prepares_worker_before_gate_and_replaces_models_under_gate() {
    let (root, mut registry) = test_registry().await;
    registry
        .seed_catalog_model_for_test("com.sync", "provider", "old-model", "Old Model")
        .await
        .unwrap();
    let Some((executable, marker)) = models_worker_fixture(
        &registry,
        root.path(),
        "com.sync",
        serde_json::json!([{"id": "synced-model", "displayName": "Synced Model"}]),
    )
    .await
    else {
        return;
    };
    Arc::get_mut(&mut registry.inner).unwrap().runtime =
        PluginRuntime::for_test(root.path().join("test-runtime"), executable).unwrap();

    let gate = registry.lock_model_writes().await;
    let (done, mut result) = tokio::sync::oneshot::channel();
    let sync_registry = registry.clone();
    tokio::spawn(async move {
        let count = sync_registry.sync_models("com.sync", "provider").await;
        let _ = done.send(count);
    });
    tokio::time::timeout(Duration::from_secs(10), async {
        while !marker.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("models.list worker preparation must complete while the gate is held");
    assert!(
        matches!(
            result.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ),
        "sync must remain blocked on the gate after worker preparation"
    );
    assert_eq!(
        registry
            .inner
            .state
            .models("com.sync", "provider")
            .await
            .unwrap()
            .iter()
            .map(|model| model.id.as_str())
            .collect::<Vec<_>>(),
        ["old-model"],
        "state replacement must not happen before acquiring the gate"
    );
    drop(gate);
    assert_eq!(result.await.unwrap().unwrap(), 1);
    let models = registry
        .inner
        .state
        .models("com.sync", "provider")
        .await
        .unwrap();
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].id, "synced-model");
    registry.clear_data("com.sync").await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn sync_models_collision_aborts_before_replacing_stored_models() {
    let (root, mut registry) = test_registry().await;
    registry
        .seed_catalog_model_for_test("dev.collision", "provider", "old-model", "Old Model")
        .await
        .unwrap();
    let Some((executable, _marker)) = models_worker_fixture(
        &registry,
        root.path(),
        "dev.collision",
        serde_json::json!([{"id": "upstream-collision-6210", "displayName": "Collision"}]),
    )
    .await
    else {
        return;
    };
    Arc::get_mut(&mut registry.inner).unwrap().runtime =
        PluginRuntime::for_test(root.path().join("test-runtime"), executable).unwrap();
    let builtin: crate::model::ModelConfigInput = serde_json::from_value(serde_json::json!({
        "display_name": "Collision",
        "base_url": "https://example.com/v1/responses",
        "use_full_url": true,
        "api_key": "secret",
        "tooltip_data": "",
        "model_id": "builtin-collision-2433",
        "openai_endpoint": "/v1/responses"
    }))
    .unwrap();
    let builtin = crate::model_catalog::test_support::create_model(&registry.inner.store, &builtin)
        .await
        .unwrap();
    assert_eq!(builtin.model_hash, "18c59e");
    assert!(registry
        .sync_models("dev.collision", "provider")
        .await
        .is_err());
    let models = registry
        .inner
        .state
        .models("dev.collision", "provider")
        .await
        .unwrap();
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].id, "old-model");
    registry.clear_data("dev.collision").await.unwrap();
}

#[tokio::test]
async fn clear_data_waits_on_gate_before_mutating_store_and_plugin_data() {
    let (root, registry) = test_registry().await;
    let descriptor = registry
        .seed_catalog_model_for_test("com.clear-gate", "provider", "model", "Model")
        .await
        .unwrap();
    registry
        .inner
        .store
        .set_disabled_plugin_models(&HashSet::from([descriptor.id.clone()]))
        .await
        .unwrap();
    let data_dir = root.path().join("plugins/data/com.clear-gate");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::write(data_dir.join("marker.json"), "{\"keep\":true}").unwrap();

    let gate = registry.lock_model_writes().await;
    let clear_registry = registry.clone();
    let clear_task = tokio::spawn(async move { clear_registry.clear_data("com.clear-gate").await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!clear_task.is_finished());
    assert!(data_dir.exists(), "plugin data clears only under the gate");
    assert!(registry
        .inner
        .store
        .disabled_plugin_models()
        .await
        .unwrap()
        .contains(&descriptor.id));
    drop(gate);
    clear_task.await.unwrap().unwrap();
    assert!(!data_dir.exists());
    assert!(!registry
        .inner
        .store
        .disabled_plugin_models()
        .await
        .unwrap()
        .contains(&descriptor.id));
}

async fn seed_test_provider(
    registry: &PluginRegistry,
    plugin_id: &str,
    provider_id: &str,
    resource_type: Option<&str>,
    models: &[(&str, &str)],
) -> Vec<PluginModelDescriptor> {
    let manifest = serde_json::from_value(serde_json::json!({
        "apiVersion": 1,
        "id": plugin_id,
        "name": "Test Plugin",
        "version": "1.0.0",
        "entry": "main.ts",
        "icon": "unused.svg"
    }))
    .unwrap();
    let mut provider = serde_json::json!({
        "id": provider_id,
        "displayName": "Provider",
        "providerType": "openai",
        "hasModels": true,
        "hasNotes": false
    });
    if let Some(resource_type) = resource_type {
        provider["resourceType"] = serde_json::json!(resource_type);
    }
    let resources = resource_type
        .map(|resource_type| {
            vec![serde_json::json!({
                "type": resource_type,
                "displayName": "Accounts",
                "canRefresh": false,
                "canRemove": false
            })]
        })
        .unwrap_or_default();
    let definition = serde_json::from_value(serde_json::json!({
        "providers": [provider],
        "resources": resources
    }))
    .unwrap();
    let entry = PluginEntry {
        directory: PathBuf::from("/unused"),
        entry: PathBuf::from("/unused/main.ts"),
        manifest,
        definition,
        icon: String::new(),
    };
    let stored = models
        .iter()
        .map(|(id, display_name)| {
            StoredModel::from_definition(&serde_json::json!({
                "id": id,
                "displayName": display_name
            }))
            .unwrap()
        })
        .collect::<Vec<_>>();
    registry
        .inner
        .state
        .replace_models(plugin_id, provider_id, &stored)
        .await
        .unwrap();
    let mut entries = registry.inner.entries.write().await;
    let entries = entries.get_or_insert_with(Vec::new);
    entries.retain(|entry| entry.manifest.id != plugin_id);
    entries.push(entry);
    entries.sort_by(|a, b| a.manifest.id.cmp(&b.manifest.id));
    let entry = entries
        .iter()
        .find(|entry| entry.manifest.id == plugin_id)
        .unwrap();
    let provider = entry
        .definition
        .providers
        .iter()
        .find(|provider| provider.id == provider_id)
        .unwrap();
    stored
        .iter()
        .map(|model| {
            PluginModelDescriptor::new(
                plugin_id,
                &entry.manifest.name,
                &entry.icon,
                provider,
                model,
            )
        })
        .collect()
}

#[tokio::test]
async fn cold_unready_configured_snapshot_is_empty_and_warmed_snapshot_ignores_lifecycle() {
    let (_root, registry) = test_registry().await;
    assert!(registry.inner.runtime.executable().is_none());
    assert!(registry.inner.entries.read().await.is_none());
    let (gate, configured) = registry.lock_configured_models().await.unwrap();
    drop(gate);
    assert!(
        configured.is_empty(),
        "cold unready runtime has no plugin models"
    );
    let (gate, inventory) = registry.lock_model_inventory().await.unwrap();
    drop(gate);
    assert!(
        inventory.is_empty(),
        "genuinely empty cold inventory has no persisted plugin models"
    );
    assert!(
        registry.inner.entries.read().await.is_none(),
        "cold empty fallback must not mark the entries cache warmed"
    );

    let descriptor = registry
        .seed_catalog_model_for_test("com.snapshot", "provider", "model", "Model")
        .await
        .unwrap();
    let _lifecycle = registry.lifecycle("com.snapshot").await.write_owned().await;
    let (_gate, configured) =
        tokio::time::timeout(Duration::from_secs(1), registry.lock_configured_models())
            .await
            .expect("cached configured snapshot must not wait for plugin lifecycle")
            .unwrap();
    assert_eq!(configured.len(), 1);
    assert_eq!(configured[0].id, descriptor.id);
}

#[tokio::test]
async fn cold_configured_snapshot_waits_for_readiness_transition_and_retries_outside_gate() {
    let (_root, registry) = test_registry().await;
    assert!(registry.inner.runtime.executable().is_none());
    let gate = registry.lock_model_writes().await;
    let worker = registry.clone();
    let task = tokio::spawn(async move {
        worker
            .lock_configured_models()
            .await
            .map(|(_, configured)| configured.len())
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !task.is_finished(),
        "cold configured snapshot must wait on the gate before deciding"
    );
    registry.set_runtime_ready_for_test(true);
    drop(gate);
    assert_eq!(task.await.unwrap().unwrap(), 0);
    assert!(
        registry.inner.entries.read().await.is_some(),
        "readiness transition must warm the cache outside the gate"
    );
}

#[tokio::test]
async fn cached_configured_snapshot_matches_runtime_filtering_and_overrides() {
    let (_root, registry) = test_registry().await;
    registry.set_runtime_ready_for_test(true);
    let config = seed_test_provider(
        &registry,
        "dev.config",
        "provider",
        Some("account"),
        &[
            ("base", "Base Model"),
            ("fast-upstream", "Fast Variant"),
            ("disabled", "Disabled Model"),
        ],
    )
    .await;
    registry
        .seed_resources("dev.config", "account", vec![free_draft("primary")])
        .await;
    let unconfigured = seed_test_provider(
        &registry,
        "dev.unconfigured",
        "provider",
        Some("account"),
        &[("no-account", "No Account")],
    )
    .await;
    let disabled_account = seed_test_provider(
        &registry,
        "dev.disabled-account",
        "provider",
        Some("account"),
        &[("account-model", "Account Model")],
    )
    .await;
    let account_ids = registry
        .seed_resources("dev.disabled-account", "account", vec![free_draft("off")])
        .await;
    registry
        .inner
        .store
        .set_disabled_plugin_accounts(&HashSet::from([account_ids["off"].clone()]))
        .await
        .unwrap();
    let base_id = config[0].id.clone();
    let fast_id = config[1].id.clone();
    let disabled_id = config[2].id.clone();
    registry
        .inner
        .store
        .set_disabled_plugin_models(&HashSet::from([disabled_id.clone()]))
        .await
        .unwrap();
    registry
        .set_plugin_model_override_for_test(
            &base_id,
            crate::store::PluginModelOverride {
                display_name: Some("Base Override".into()),
                effort_options: Some(vec!["low".into(), "high".into()]),
                default_effort: Some("high".into()),
                fast_model_id: Some("fast-upstream".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let (gate, inventory) = registry.lock_model_inventory().await.unwrap();
    drop(gate);
    assert_eq!(
        inventory.len(),
        5,
        "full inventory keeps disabled and unconfigured models"
    );
    assert!(inventory.iter().any(|model| model.id == base_id));
    assert!(inventory.iter().any(|model| model.id == fast_id));
    assert!(inventory.iter().any(|model| model.id == disabled_id));
    assert!(inventory.iter().any(|model| model.id == unconfigured[0].id));
    assert!(inventory
        .iter()
        .any(|model| model.id == disabled_account[0].id));
    let full_base = inventory.iter().find(|model| model.id == base_id).unwrap();
    assert_eq!(full_base.display_name, "Base Model");

    let (gate, configured) = registry.lock_configured_models().await.unwrap();
    drop(gate);
    assert_eq!(configured.len(), 1);
    assert_eq!(configured[0].id, base_id);
    assert_eq!(configured[0].display_name, "Base Override");
    assert_eq!(configured[0].default_effort.as_deref(), Some("high"));
    let runtime = registry.configured_models().await.unwrap();
    assert_eq!(
        runtime
            .iter()
            .map(|model| model.id.clone())
            .collect::<Vec<_>>(),
        configured
            .iter()
            .map(|model| model.id.clone())
            .collect::<Vec<_>>(),
        "gated snapshot must match runtime configured filtering"
    );
    assert_eq!(runtime[0].display_name, "Base Override");

    registry
        .set_disabled_plugin_models(HashSet::from([base_id, disabled_id]))
        .await
        .unwrap();
    let (gate, configured) = registry.lock_configured_models().await.unwrap();
    drop(gate);
    assert!(configured.is_empty());
}

#[cfg(unix)]
async fn stub_worker_fixture(
    root: &std::path::Path,
    plugin_id: &str,
    method: &str,
    result: serde_json::Value,
) -> Option<(PathBuf, PathBuf)> {
    use std::os::unix::fs::PermissionsExt;
    if std::process::Command::new("node")
        .arg("--version")
        .output()
        .is_err()
    {
        return None;
    }
    let marker = root.join(format!("{plugin_id}-{method}-prepared"));
    let stub = root.join(format!("{plugin_id}-{method}-stub.cjs"));
    let marker_json = serde_json::to_string(&marker.to_string_lossy().to_string()).unwrap();
    let method_json = serde_json::to_string(method).unwrap();
    std::fs::write(
        &stub,
        format!(
            r#"const fs = require("fs");
const marker = {marker_json};
const method = {method_json};
const result = {result};
let buffer = Buffer.alloc(0);
process.stdin.on("data", (chunk) => {{
  buffer = Buffer.concat([buffer, chunk]);
  while (buffer.length >= 4) {{
    const len = buffer.readUInt32LE(0);
    if (buffer.length < 4 + len) break;
    const message = JSON.parse(buffer.subarray(4, 4 + len).toString("utf8"));
    buffer = buffer.subarray(4 + len);
    if (message.type === "request" && message.method === method) {{
      fs.writeFileSync(marker, "prepared");
      const payload = Buffer.from(JSON.stringify({{type: "result", id: message.id, result}}), "utf8");
      const header = Buffer.alloc(4);
      header.writeUInt32LE(payload.length, 0);
      process.stdout.write(Buffer.concat([header, payload]));
    }}
  }}
}});
"#
        ),
    )
    .unwrap();
    let executable = root.join(format!("{plugin_id}-{method}-worker.sh"));
    std::fs::write(
        &executable,
        format!("#!/bin/sh\nexec node '{}'\n", stub.display()),
    )
    .unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
    Some((executable, marker))
}

async fn insert_resource_entry(
    registry: &PluginRegistry,
    root: &std::path::Path,
    plugin_id: &str,
    can_remove: bool,
    import: bool,
    action: bool,
) -> PluginEntry {
    let plugin_dir = root.join(format!("{plugin_id}-dir"));
    std::fs::create_dir_all(&plugin_dir).unwrap();
    std::fs::write(plugin_dir.join("main.ts"), "export {};").unwrap();
    let manifest = serde_json::from_value(serde_json::json!({
        "apiVersion": 1,
        "id": plugin_id,
        "name": "Resource Plugin",
        "version": "1.0.0",
        "entry": "main.ts",
        "icon": "unused.svg"
    }))
    .unwrap();
    let mut resource = serde_json::json!({
        "type": "account",
        "displayName": "Accounts",
        "canRefresh": false,
        "canRemove": can_remove
    });
    if import {
        resource["import"] = serde_json::json!({
            "displayName": "Import",
            "accept": [".json"],
            "multiple": false
        });
    }
    if action {
        resource["actions"] = serde_json::json!([{"id": "act", "displayName": "Act"}]);
    }
    let definition = serde_json::from_value(serde_json::json!({
        "providers": [],
        "resources": [resource]
    }))
    .unwrap();
    let entry = PluginEntry {
        directory: plugin_dir.clone(),
        entry: plugin_dir.join("main.ts"),
        manifest,
        definition,
        icon: String::new(),
    };
    let mut entries = registry.inner.entries.write().await;
    let entries = entries.get_or_insert_with(Vec::new);
    entries.retain(|entry| entry.manifest.id != plugin_id);
    entries.push(entry.clone());
    entries.sort_by(|a, b| a.manifest.id.cmp(&b.manifest.id));
    entry
}

#[cfg(unix)]
#[tokio::test]
async fn delete_resource_waits_on_gate_after_worker_remove_hook() {
    let (root, mut registry) = test_registry().await;
    let plugin_id = "com.delete-gate";
    let _entry = insert_resource_entry(&registry, root.path(), plugin_id, true, false, false).await;
    let Some((executable, marker)) = stub_worker_fixture(
        root.path(),
        plugin_id,
        "resource.remove",
        serde_json::Value::Null,
    )
    .await
    else {
        return;
    };
    Arc::get_mut(&mut registry.inner).unwrap().runtime =
        PluginRuntime::for_test(root.path().join("test-runtime"), executable).unwrap();
    let ids = registry
        .seed_resources(plugin_id, "account", vec![free_draft("one")])
        .await;
    let record_id = ids["one"].clone();
    let gate = registry.lock_model_writes().await;
    let delete_registry = registry.clone();
    let task = tokio::spawn(async move {
        delete_registry
            .delete_resource(plugin_id, "account", &record_id)
            .await
    });
    tokio::time::timeout(Duration::from_secs(10), async {
        while !marker.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("resource.remove hook must complete while the shared gate is held");
    assert!(
        !task.is_finished(),
        "resource removal must wait for the shared gate"
    );
    assert!(
        !registry
            .inner
            .state
            .resources(plugin_id, "account")
            .await
            .unwrap()
            .is_empty(),
        "resource removal must not run before the shared gate"
    );
    drop(gate);
    task.await.unwrap().unwrap();
    assert!(registry
        .inner
        .state
        .resources(plugin_id, "account")
        .await
        .unwrap()
        .is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn import_resources_waits_on_gate_after_worker_parse() {
    let (root, mut registry) = test_registry().await;
    let plugin_id = "com.import-gate";
    insert_resource_entry(&registry, root.path(), plugin_id, false, true, false).await;
    let Some((executable, marker)) = stub_worker_fixture(
        root.path(),
        plugin_id,
        "import.parse",
        serde_json::json!({"resources": [{"key": "imported", "privateData": {}}]}),
    )
    .await
    else {
        return;
    };
    Arc::get_mut(&mut registry.inner).unwrap().runtime =
        PluginRuntime::for_test(root.path().join("test-runtime"), executable).unwrap();
    let gate = registry.lock_model_writes().await;
    let import_registry = registry.clone();
    let task = tokio::spawn(async move {
        import_registry
            .import_resources(
                plugin_id,
                "account",
                serde_json::json!([{"name": "auth.json", "content": "{}"}]),
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(10), async {
        while !marker.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("import.parse must complete while the shared gate is held");
    assert!(
        registry
            .inner
            .state
            .resources(plugin_id, "account")
            .await
            .unwrap()
            .is_empty(),
        "imported resources must persist only under the shared gate"
    );
    drop(gate);
    let response = task.await.unwrap().unwrap();
    assert_eq!(response.added, 1);
    let resources = registry
        .inner
        .state
        .resources(plugin_id, "account")
        .await
        .unwrap();
    assert_eq!(resources.len(), 1);
    assert_eq!(resources[0].key, "imported");
}

#[tokio::test]
async fn oauth_resource_persistence_waits_on_gate_before_upsert() {
    let (root, registry) = test_registry().await;
    let plugin_id = "com.oauth-gate";
    let entry = insert_resource_entry(&registry, root.path(), plugin_id, false, false, false).await;
    let gate = registry.lock_model_writes().await;
    let executable = root.path().join("unused-runtime");
    let mut task = Box::pin(registry.persist_oauth_resources(
        &entry,
        &executable,
        plugin_id,
        "account",
        vec![free_draft("oauth")],
    ));
    assert!(
        futures_util::poll!(task.as_mut()).is_pending(),
        "OAuth resource persistence must wait for the shared gate"
    );
    assert!(registry
        .inner
        .state
        .resources(plugin_id, "account")
        .await
        .unwrap()
        .is_empty());
    drop(gate);
    let response = task.await.unwrap();
    assert!(matches!(
        response,
        OAuthPollResponse::Completed { added: 1, .. }
    ));
    assert_eq!(
        registry
            .inner
            .state
            .resources(plugin_id, "account")
            .await
            .unwrap()[0]
            .key,
        "oauth"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn non_directory_resource_action_patch_does_not_take_gate() {
    let (root, mut registry) = test_registry().await;
    let plugin_id = "com.action-patch";
    insert_resource_entry(&registry, root.path(), plugin_id, false, false, true).await;
    let Some((executable, marker)) = stub_worker_fixture(
        root.path(),
        plugin_id,
        "resource.action",
        serde_json::json!({
            "title": "Done",
            "cards": [],
            "patch": {"state": {"status": "invalid", "message": "patched"}}
        }),
    )
    .await
    else {
        return;
    };
    Arc::get_mut(&mut registry.inner).unwrap().runtime =
        PluginRuntime::for_test(root.path().join("test-runtime"), executable).unwrap();
    let ids = registry
        .seed_resources(plugin_id, "account", vec![free_draft("one")])
        .await;
    let gate = registry.lock_model_writes().await;
    let result = tokio::time::timeout(
        Duration::from_secs(2),
        registry.resource_action(
            plugin_id,
            "account",
            &ids["one"],
            "act",
            serde_json::json!({}),
        ),
    )
    .await
    .expect("resource action state patches must not wait for the model gate")
    .unwrap();
    assert!(marker.exists());
    assert_eq!(result["title"], "Done");
    let record = registry
        .find_record(plugin_id, "account", &ids["one"])
        .await
        .unwrap();
    assert!(matches!(
        record.state,
        super::super::super::state::ResourceState::Invalid { .. }
    ));
    drop(gate);
}
