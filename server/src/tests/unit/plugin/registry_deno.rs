use super::*;

async fn deno_entry(
    directory: &Path,
    id: &str,
    fixture: &str,
) -> (
    PluginEntry,
    crate::plugin::definition::PluginDefinitionLoader,
) {
    let entry_path = directory.join("main.ts");
    std::fs::write(&entry_path, fixture).unwrap();
    let loader = crate::plugin::definition::PluginDefinitionLoader::for_test(directory).unwrap();
    let definition = loader
        .load(Path::new("deno"), directory, &entry_path)
        .await
        .unwrap();
    let entry = PluginEntry {
        directory: directory.to_owned(),
        entry: entry_path,
        manifest: serde_json::from_value(serde_json::json!({
            "apiVersion": 1, "id": id, "name": "Fixture", "version": "1.0.0",
            "icon": "unused.svg", "entry": "main.ts",
            "permissions": {"network": ["127.0.0.1"]}
        }))
        .unwrap(),
        definition,
        icon: String::new(),
    };
    (entry, loader)
}

async fn registry_with(
    entry: &PluginEntry,
    loader: crate::plugin::definition::PluginDefinitionLoader,
) -> (tempfile::TempDir, PluginRegistry) {
    let (directory, mut registry) = test_registry().await;
    Arc::get_mut(&mut registry.inner).unwrap().runtime =
        PluginRuntime::for_test(directory.path().join("runtime"), PathBuf::from("deno")).unwrap();
    *registry.inner.entries.write().await = Some(vec![entry.clone()]);
    let worker = Arc::new(PluginWorker::new(
        entry,
        PathBuf::from("deno"),
        loader,
        registry.inner.store.clone(),
    ));
    registry
        .inner
        .workers
        .lock()
        .await
        .insert(entry.manifest.id.clone(), worker);
    (directory, registry)
}

/// A refresh must read the resource revision under the resource lock, not apply
/// the snapshot captured at the start of the quota tick. Otherwise the newer
/// token wins the file, but the refresh fails its revision check and drops the
/// rotated credentials.
#[tokio::test]
#[ignore = "requires deno"]
async fn quota_refresh_reads_the_current_revision_while_a_write_is_in_flight() {
    let source = tempfile::tempdir().unwrap();
    let (entry, loader) = deno_entry(
        source.path(),
        "com.state",
        include_str!("../../fixtures/plugin/state_lifecycle.ts"),
    )
    .await;
    let (_data, registry) = registry_with(&entry, loader).await;
    registry
        .seed_resources(
            "com.state",
            "account",
            vec![ResourceDraft {
                key: "account".into(),
                private_data: serde_json::json!({"token":"old"}),
                state: None,
            }],
        )
        .await;
    let stale = registry
        .inner
        .state
        .resources("com.state", "account")
        .await
        .unwrap()
        .remove(0);

    // Block the refresh at the resource lock, then commit a newer revision.
    let guard = registry.resource_lock(&stale.id).await.lock_owned().await;
    let refresh = {
        let registry = registry.clone();
        let entry = entry.clone();
        let stale = stale.clone();
        tokio::spawn(async move {
            registry
                .refresh_record(&entry, Path::new("deno"), "account", &stale)
                .await
        })
    };
    registry
        .inner
        .state
        .apply_patch(
            "com.state",
            "account",
            &stale,
            ResourcePatch {
                private_data: Some(serde_json::json!({"token":"current"})),
                state: None,
            },
        )
        .await
        .unwrap();
    drop(guard);

    refresh
        .await
        .unwrap()
        .expect("the refresh must use the current revision, not its stale snapshot");
    let current = registry
        .find_record("com.state", "account", &stale.id)
        .await
        .unwrap();
    assert_eq!(
        current.private_data,
        serde_json::json!({"token":"current","seenToken":"current"})
    );
    for worker in registry.inner.workers.lock().await.values() {
        let _ = worker.stop().await;
    }
}

/// Waits until the plugin worker has an invocation in flight. `oauth_poll`
/// takes the per-plugin write gate before it reaches the worker, so a visible
/// invocation proves the gate is held and the Deno fixture is running.
async fn wait_for_invocation(registry: &PluginRegistry) {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let workers: Vec<_> = registry
                .inner
                .workers
                .lock()
                .await
                .values()
                .cloned()
                .collect();
            let mut active = false;
            for worker in workers {
                if !worker.inner.host.invocations.lock().await.is_empty() {
                    active = true;
                }
            }
            if active {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the OAuth poll must reach the worker while holding the plugin write gate");
}

/// clear takes the same per-plugin write gate as a poll, so a poll that already
/// started cannot persist resources after the data directory is gone.
#[tokio::test]
#[ignore = "requires deno"]
async fn clear_waits_for_an_in_flight_oauth_poll_and_removes_its_result() {
    let source = tempfile::tempdir().unwrap();
    std::fs::write(source.path().join("oauth-release.txt"), "wait").unwrap();
    let (entry, loader) = deno_entry(
        source.path(),
        "com.oauth",
        include_str!("../../fixtures/plugin/oauth_lifecycle.ts"),
    )
    .await;
    let (directory, registry) = registry_with(&entry, loader).await;

    let begun = registry
        .oauth_begin("com.oauth", "account", "device")
        .await
        .unwrap();
    registry
        .inner
        .oauth_sessions
        .lock()
        .await
        .get_mut(&begun.session_id)
        .unwrap()
        .next_poll_at_ms = 0;
    let poll = {
        let registry = registry.clone();
        let session = begun.session_id.clone();
        tokio::spawn(async move { registry.oauth_poll(&session).await })
    };
    wait_for_invocation(&registry).await;
    let mut clear = {
        let registry = registry.clone();
        tokio::spawn(async move { registry.clear_data("com.oauth").await })
    };
    assert!(
        tokio::time::timeout(Duration::from_millis(200), &mut clear)
            .await
            .is_err(),
        "clear must wait for the poll's per-plugin write gate"
    );
    std::fs::write(source.path().join("oauth-release.txt"), "go").unwrap();

    let polled = tokio::time::timeout(Duration::from_secs(15), poll)
        .await
        .expect("the released poll must complete")
        .unwrap()
        .unwrap();
    assert!(matches!(
        polled,
        OAuthPollResponse::Completed { added: 1, .. }
    ));
    clear.await.unwrap().unwrap();
    assert!(registry
        .inner
        .state
        .resources("com.oauth", "account")
        .await
        .unwrap()
        .is_empty());
    assert!(!directory.path().join("plugins/data/com.oauth").exists());
    assert!(matches!(
        registry.oauth_poll(&begun.session_id).await.unwrap(),
        OAuthPollResponse::Failed { .. }
    ));
}
