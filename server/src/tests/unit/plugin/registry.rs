use super::*;
#[path = "registry_defaults.rs"]
mod registry_defaults;
#[path = "registry_deno.rs"]
mod registry_deno;
use futures_util::StreamExt;
use tokio::sync::mpsc;

async fn test_registry() -> (tempfile::TempDir, PluginRegistry) {
    let directory = tempfile::tempdir().unwrap();
    let store = crate::store::Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("plugin-selection.db").display()
    ))
    .await
    .unwrap();
    let runtime = PluginRuntime::at(directory.path().join("plugins/runtime")).unwrap();
    let registry = PluginRegistry::at(
        store,
        runtime,
        "test".into(),
        directory.path().to_path_buf(),
    )
    .unwrap();
    (directory, registry)
}

#[tokio::test]
async fn configured_model_read_failure_is_not_an_empty_inventory() {
    let (root, mut registry) = test_registry().await;
    Arc::get_mut(&mut registry.inner).unwrap().runtime = PluginRuntime::for_test(
        root.path().join("test-runtime"),
        PathBuf::from("unused-test-runtime"),
    )
    .unwrap();
    sqlx::query("DROP TABLE service_settings")
        .execute(registry.inner.store.pool())
        .await
        .unwrap();

    let error = registry.configured_models().await.unwrap_err();

    assert!(
        matches!(error, Error::Database(_) | Error::Store(_)),
        "unexpected error: {error}"
    );
}

#[tokio::test]
async fn plugin_catalog_scan_failure_is_not_an_empty_inventory() {
    let (root, mut registry) = test_registry().await;
    Arc::get_mut(&mut registry.inner).unwrap().runtime = PluginRuntime::for_test(
        root.path().join("test-runtime"),
        PathBuf::from("unused-test-runtime"),
    )
    .unwrap();
    let installed = root.path().join("plugins/installed");
    std::fs::remove_dir_all(&installed).unwrap();
    std::fs::write(&installed, "not a directory").unwrap();

    let error = registry.configured_models().await.unwrap_err();

    assert!(matches!(error, Error::Io(_)), "unexpected error: {error}");
}

#[tokio::test]
async fn clear_repairs_damaged_data_without_deno() {
    let (directory, registry) = test_registry().await;
    let plugin_id = "com.damaged";
    let path = directory.path().join("plugins/data/com.damaged");
    std::fs::create_dir_all(&path).unwrap();
    std::fs::write(path.join("resources-account.json"), "{damaged").unwrap();
    registry
        .inner
        .quota_summaries
        .write()
        .await
        .insert("com.damaged/account".into(), "stale".into());
    registry
        .inner
        .model_notes
        .write()
        .await
        .insert("com.damaged/provider".into(), HashMap::new());
    registry.clear_data(plugin_id).await.unwrap();
    assert!(!path.exists());
    assert!(registry.inner.quota_summaries.read().await.is_empty());
    assert!(registry.inner.model_notes.read().await.is_empty());
    assert!(registry.clear_data("..").await.is_err());
    assert!(directory.path().join("plugins/installed").exists());
}

#[tokio::test]
async fn clear_fails_an_in_flight_oauth_session_and_does_not_recreate_data() {
    let (directory, registry) = test_registry().await;
    let plugin_id = "com.damaged";
    let path = directory.path().join("plugins/data/com.damaged");
    std::fs::create_dir_all(&path).unwrap();
    std::fs::write(path.join("resources-account.json"), "{damaged").unwrap();
    registry.inner.oauth_sessions.lock().await.insert(
        "late-session".into(),
        OAuthSession {
            plugin_id: plugin_id.into(),
            resource_type: "account".into(),
            method_id: "device".into(),
            session: serde_json::Value::Null,
            expires_at_ms: i64::MAX,
            poll_interval_ms: 1000,
            next_poll_at_ms: 0,
            flow: OAuthFlow::DeviceCode,
        },
    );
    registry.clear_data(plugin_id).await.unwrap();
    assert!(!path.exists());
    assert!(matches!(
        registry.oauth_poll("late-session").await.unwrap(),
        OAuthPollResponse::Failed { .. }
    ));
    assert!(!path.exists(), "late OAuth must not recreate deleted data");
}

#[tokio::test]
async fn clear_repairs_malformed_model_identity_without_deno() {
    let (directory, registry) = test_registry().await;
    let plugin_id = "com.damaged";
    let path = directory.path().join("plugins/data/com.damaged");
    std::fs::create_dir_all(&path).unwrap();
    std::fs::write(path.join("models-bad key.json"), r#"[{"id":"model"}]"#).unwrap();
    registry.clear_data(plugin_id).await.unwrap();
    assert!(!path.exists(), "malformed identity must not block repair");
}

#[tokio::test]
async fn explicit_roots_contain_initialization_and_resource_writes() {
    let (directory, registry) = test_registry().await;
    let (other_directory, other) = test_registry().await;
    for (directory, registry) in [(&directory, &registry), (&other_directory, &other)] {
        let root = directory.path();
        // The loader canonicalizes its SDK root at creation (Deno resolves cwd
        // through symlinks), so compare against the canonical identity.
        let sdk = root.join("plugins/runtime/sdk/v1").canonicalize().unwrap();
        let loader = registry.inner.catalog.loader();
        assert_eq!(loader.sdk_dir(), sdk);
        assert_eq!(loader.deno_dir(), sdk.join("cache"));
        assert_eq!(loader.worker_path(), sdk.join("worker.ts"));
        assert_eq!(loader.import_map(), sdk.join("import-map.json"));
        assert!(root.join("plugins/data").is_dir());
        assert!(root.join("plugins/installed/.install.lock").is_file());
        assert!(root
            .join("plugins/installed/codex-auth/plugin.json")
            .is_file());
        assert!(sdk.join("protocol/openai_responses.ts").is_file());
        assert!(registry.inner.runtime.executable().is_none());
        assert!(registry.inner.workers.lock().await.is_empty());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for path in [
                root.join("plugins/data"),
                root.join("plugins/installed"),
                sdk.clone(),
                sdk.join("protocol"),
                sdk.join("cache"),
            ] {
                assert_eq!(
                    std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
                    0o700
                );
            }
            assert_eq!(
                std::fs::metadata(loader.worker_path())
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
    }
    registry
        .seed_resources("com.test", "account", vec![free_draft("isolated")])
        .await;
    let plugin_data = directory.path().join("plugins/data/com.test");
    assert!(std::fs::read_dir(plugin_data).unwrap().next().is_some());
    assert!(!other_directory
        .path()
        .join("plugins/data/com.test")
        .exists());
    assert!(other
        .inner
        .state
        .resources("com.test", "account")
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        registry
            .inner
            .state
            .resources("com.test", "account")
            .await
            .unwrap()[0]
            .key,
        "isolated"
    );
}

/// 就绪优先级 + 亲和键共同决定候选顺序:Pro 排在 Free 前,
/// 同级按 ID 决胜;亲和键哈希只决定旋转起点,不改变相对顺序。
#[tokio::test]
async fn select_resources_orders_by_identity_and_rotates_for_affinity() {
    let (_directory, registry) = test_registry().await;
    let by_key = registry
        .seed_resources(
            "com.test",
            "account",
            vec![free_draft("f1"), pro_draft("p1"), free_draft("f2")],
        )
        .await;
    let mut keys = ["f1", "p1", "f2"];
    keys.sort_by_key(|key| by_key[*key].clone());
    let expected: Vec<&str> = keys.into_iter().map(|key| by_key[key].as_str()).collect();
    let no_affinity = registry
        .select_resources("com.test", "account", None)
        .await
        .unwrap();
    assert_eq!(ids(&no_affinity), expected, "账号顺序只依赖稳定 ID");
    let rotated = registry
        .select_resources("com.test", "account", Some("session-a"))
        .await
        .unwrap();
    let start = selection::affinity_index("session-a", 3);
    let expected_rotation: Vec<&str> = expected
        .iter()
        .cycle()
        .skip(start)
        .take(3)
        .copied()
        .collect();
    assert_eq!(
        ids(&rotated),
        expected_rotation,
        "亲和只旋转,不改变相对顺序"
    );
}

/// 停用账号与冷却中账号被过滤;全部冷却时报错。
#[tokio::test]
async fn select_resources_excludes_disabled_and_cooling_accounts() {
    let (_directory, registry) = test_registry().await;
    let by_key = registry
        .seed_resources(
            "com.test",
            "account",
            vec![free_draft("keep"), pro_draft("off"), pro_draft("cool")],
        )
        .await;
    registry
        .inner
        .store
        .set_disabled_plugin_accounts(&std::collections::HashSet::from([by_key["off"].clone()]))
        .await
        .unwrap();
    registry
        .cool_account("com.test", "account", &by_key["cool"], 86_400_000)
        .await;
    let candidates = registry
        .select_resources("com.test", "account", None)
        .await
        .unwrap();
    assert_eq!(
        ids(&candidates),
        [by_key["keep"].as_str()],
        "停用与冷却中的账号被排除"
    );
    registry
        .cool_account("com.test", "account", &by_key["keep"], 86_400_000)
        .await;
    let error = registry
        .select_resources("com.test", "account", None)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("cooling or rate-limited"));
}

#[tokio::test]
#[ignore = "requires deno"]
async fn empty_model_catalog_replaces_stale_models_and_refresh_uses_current_token() {
    let source = tempfile::tempdir().unwrap();
    let entry_path = source.path().join("main.ts");
    std::fs::write(
        &entry_path,
        include_str!("../../fixtures/plugin/state_lifecycle.ts"),
    )
    .unwrap();
    let executable = PathBuf::from("deno");
    let loader = super::super::definition::PluginDefinitionLoader::for_test(source.path()).unwrap();
    let definition = loader
        .load(&executable, source.path(), &entry_path)
        .await
        .unwrap();
    let entry = PluginEntry {
        directory: source.path().to_path_buf(), entry: entry_path,
        manifest: serde_json::from_value(serde_json::json!({"apiVersion":1,"id":"com.state","name":"State","version":"1.0.0","icon":"unused.svg","entry":"main.ts"})).unwrap(),
        definition, icon: String::new(),
    };
    let (_data, mut registry) = test_registry().await;
    Arc::get_mut(&mut registry.inner).unwrap().runtime =
        PluginRuntime::for_test(source.path().join("runtime"), executable.clone()).unwrap();
    *registry.inner.entries.write().await = Some(vec![entry.clone()]);
    let worker = Arc::new(PluginWorker::new(
        &entry,
        executable.clone(),
        loader,
        registry.inner.store.clone(),
    ));
    registry
        .inner
        .workers
        .lock()
        .await
        .insert("com.state".into(), worker.clone());
    let old =
        StoredModel::from_definition(&serde_json::json!({"id":"old","displayName":"Old"})).unwrap();
    registry
        .inner
        .state
        .replace_models("com.state", "empty", &[old])
        .await
        .unwrap();
    assert_eq!(registry.sync_models("com.state", "empty").await.unwrap(), 0);
    assert!(registry
        .inner
        .state
        .models("com.state", "empty")
        .await
        .unwrap()
        .is_empty());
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
    registry
        .refresh_record(&entry, &executable, "account", &stale)
        .await
        .unwrap();
    let current = registry
        .find_record("com.state", "account", &stale.id)
        .await
        .unwrap();
    assert_eq!(
        current.private_data,
        serde_json::json!({"token":"current","seenToken":"current"})
    );
    let _ = worker.stop().await;
}

#[tokio::test]
#[ignore = "requires deno"]
async fn vendor_browser_callback_persists_resources_and_syncs_models() {
    let executable = PathBuf::from("deno");
    let fixture = tempfile::tempdir().unwrap();
    let entry_path = fixture.path().join("main.ts");
    std::fs::write(
        &entry_path,
        include_str!("../../fixtures/plugin/browser_oauth.ts"),
    )
    .unwrap();
    let loader =
        super::super::definition::PluginDefinitionLoader::for_test(fixture.path()).unwrap();
    let definition = loader
        .load(&executable, fixture.path(), &entry_path)
        .await
        .unwrap();
    let entry = PluginEntry {
        directory: fixture.path().to_owned(),
        entry: entry_path,
        manifest: serde_json::from_value(serde_json::json!({
            "apiVersion":1, "id":"com.vendor", "name":"Vendor", "version":"1.0.0", "icon":"unused.svg", "entry":"main.ts"
        }))
        .unwrap(),
        definition,
        icon: String::new(),
    };
    let (_root, mut registry) = test_registry().await;
    Arc::get_mut(&mut registry.inner).unwrap().runtime =
        PluginRuntime::for_test(fixture.path().join("runtime"), executable).unwrap();
    *registry.inner.entries.write().await = Some(vec![entry.clone()]);
    let begun = registry
        .oauth_begin("com.vendor", "account", "vendor-browser")
        .await
        .unwrap();
    let authorization = url::Url::parse(&begun.verification_url).unwrap();
    let redirect = authorization
        .query_pairs()
        .find(|(name, _)| name == "redirect_uri")
        .map(|(_, value)| value.into_owned())
        .unwrap();
    let state = authorization
        .query_pairs()
        .find(|(name, _)| name == "state")
        .map(|(_, value)| value.into_owned())
        .unwrap();
    let client = reqwest::Client::new();
    let callback = format!(
        "{redirect}?loginTraceID={state}&userJwt=%7B%22Token%22%3A%22fake-token%22%2C%22RefreshToken%22%3A%22fake-refresh%22%7D&userInfo=%7B%22UserID%22%3A%22user-1%22%7D"
    );
    let browser = tokio::spawn({
        let client = client.clone();
        async move {
            client
                .get(callback)
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap()
        }
    });
    let completed = loop {
        match registry.oauth_poll(&begun.session_id).await.unwrap() {
            OAuthPollResponse::Pending { .. } => tokio::time::sleep(Duration::from_millis(5)).await,
            completed => break completed,
        }
    };
    assert!(
        matches!(
            completed,
            OAuthPollResponse::Completed {
                added: 1,
                model_sync_error: None,
                ..
            }
        ),
        "vendor callback must reach the plugin worker and sync models"
    );
    let resources = registry
        .inner
        .state
        .resources("com.vendor", "account")
        .await
        .unwrap();
    assert_eq!(resources.len(), 1);
    assert_eq!(resources[0].private_data["access_token"], "fake-token");
    assert_eq!(resources[0].private_data["refresh_token"], "fake-refresh");
    assert_eq!(resources[0].private_data["device"], "device-1");
    assert_eq!(
        registry
            .inner
            .state
            .models("com.vendor", "vendor")
            .await
            .unwrap()[0]
            .id,
        "model-from-callback"
    );
    let page = browser.await.unwrap();
    assert!(page.contains("Resource added"));
    assert!(!page.contains("fake-token"));
    registry.shutdown().await.unwrap();
}

/// One failover fixture run. The fixture and registry temp dirs stay alive
/// here so the model stream's post-Done cleanup can finish.
struct FailoverRun {
    _fixture: tempfile::TempDir,
    _registry_root: tempfile::TempDir,
    registry: PluginRegistry,
    worker: Arc<PluginWorker>,
    events: Vec<crate::Result<ModelEvent>>,
    call_status: String,
}

impl FailoverRun {
    fn text(&self) -> String {
        self.events
            .iter()
            .filter_map(|event| match event {
                Ok(ModelEvent::TextDelta(text)) => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    fn event_count(&self, matches: impl Fn(&crate::Result<ModelEvent>) -> bool) -> usize {
        self.events.iter().filter(|event| matches(event)).count()
    }

    async fn resources(&self) -> Vec<ResourceRecord> {
        self.registry
            .inner
            .state
            .resources("com.test", "account")
            .await
            .unwrap()
    }

    async fn invalid_resources(&self) -> usize {
        self.resources()
            .await
            .iter()
            .filter(|record| {
                matches!(
                    record.state,
                    super::super::state::ResourceState::Invalid { .. }
                )
            })
            .count()
    }

    async fn stop(&self) {
        let _ = self.worker.stop().await;
    }
}

async fn failover_run(model_id: &str) -> FailoverRun {
    let executable = crate::deno::resolve()
        .expect("these tests run a real Deno plugin; install the pinned Deno or set BYOK_DENO");
    let fixture = tempfile::tempdir().unwrap();
    let entry_path = fixture.path().join("main.ts");
    std::fs::write(
        &entry_path,
        include_str!("../../fixtures/plugin/failover.ts"),
    )
    .unwrap();
    let loader =
        super::super::definition::PluginDefinitionLoader::for_test(fixture.path()).unwrap();
    let definition = loader
        .load(&executable, fixture.path(), &entry_path)
        .await
        .unwrap();
    let entry = PluginEntry {
        directory: fixture.path().to_owned(),
        entry: entry_path,
        manifest: serde_json::from_value(serde_json::json!({
            "apiVersion":1, "id":"com.test", "name":"Test", "version":"1.0.0", "icon":"unused.svg", "entry":"main.ts"
        }))
        .unwrap(),
        definition,
        icon: String::new(),
    };
    let (registry_root, mut registry) = test_registry().await;
    Arc::get_mut(&mut registry.inner).unwrap().runtime =
        PluginRuntime::for_test(fixture.path().join("runtime"), executable.clone()).unwrap();
    *registry.inner.entries.write().await = Some(vec![entry.clone()]);
    let worker = Arc::new(PluginWorker::new(
        &entry,
        executable.clone(),
        loader,
        registry.inner.store.clone(),
    ));
    registry
        .inner
        .workers
        .lock()
        .await
        .insert("com.test".into(), worker.clone());
    registry
        .seed_resources(
            "com.test",
            "account",
            vec![free_draft("a"), free_draft("b")],
        )
        .await;
    let stored: StoredModel = serde_json::from_value(serde_json::json!({
        "id": model_id, "display_name":"Fixture"
    }))
    .unwrap();
    registry
        .inner
        .state
        .replace_models("com.test", "test", std::slice::from_ref(&stored))
        .await
        .unwrap();
    let descriptor = PluginModelDescriptor::new(
        "com.test",
        "Test",
        "",
        &entry.definition.providers[0],
        &stored,
    );
    let call_id = format!("failover-{model_id}");
    let recorder = CallRecorder::start(
        registry.inner.store.clone(),
        crate::model::NewLlmCall {
            call_id: call_id.clone(),
            invocation_id: "invocation".into(),
            conversation_id: "conversation".into(),
            provider_call_index: 0,
            model_hash: Some(descriptor.id.clone()),
            provider_type: crate::model::ProviderType::Plugin,
            provider_url: "plugin://com.test/test".into(),
            request_type: crate::model::ProviderType::Plugin,
            request_url: "plugin://com.test/test".into(),
            model_id: stored.id.clone(),
            display_name: "Fixture".into(),
            reasoning_effort: None,
            context_window_tokens: None,
            fast: false,
            message_count: 0,
            tool_count: 0,
            detailed: false,
        },
    )
    .await
    .unwrap();
    let invocation = ModelInvocation {
        call_id: call_id.clone(),
        invocation_id: "invocation".into(),
        conversation_id: "conversation".into(),
        provider_call_index: 0,
        request: crate::model::ModelRequest {
            model: crate::model::ModelSpec::new(&descriptor.id),
            prompt: crate::model::PromptSpec {
                instructions: String::new(),
                tools: Vec::new(),
            },
            history: Vec::new(),
        },
    };
    let events = tokio::time::timeout(
        std::time::Duration::from_secs(15),
        registry
            .stream_model(
                descriptor,
                invocation,
                CancellationToken::new(),
                recorder.clone(),
            )
            .collect::<Vec<_>>(),
    )
    .await
    .unwrap();
    for event in &events {
        match event {
            Ok(event) => recorder.event(event).await.unwrap(),
            Err(error) => recorder.failed(error).await.unwrap(),
        }
    }
    let call_status = registry
        .inner
        .store
        .llm_call(&call_id)
        .await
        .unwrap()
        .unwrap()
        .status;
    FailoverRun {
        _fixture: fixture,
        _registry_root: registry_root,
        registry,
        worker,
        events,
        call_status,
    }
}

/// The real registry serializes disabled extra params as null. The provider and
/// the normal JSON network path must both accept that host-owned value.
#[tokio::test]
#[ignore = "requires deno"]
async fn disabled_extra_params_null_survives_real_registry_worker_and_network_override() {
    let run = failover_run("disabled-extra-params").await;
    assert_eq!(run.text(), "null;host", "{:?}", run.events);
    assert!(run.events.iter().all(Result::is_ok), "{:?}", run.events);
    assert_eq!(run.call_status, "completed");
    run.stop().await;
}

/// A resource error fails over only before any model output; once output has
/// started, the same error is terminal for the run.
#[tokio::test]
#[ignore = "requires deno"]
async fn worker_resource_errors_fail_over_only_before_output() {
    let before = failover_run("before-output").await;
    assert_eq!(before.text(), "attempt:2");
    assert_eq!(
        before.event_count(|event| matches!(event, Ok(ModelEvent::Start { .. }))),
        1,
        "exactly one model start"
    );
    assert!(
        before.events.iter().all(Result::is_ok),
        "{:?}",
        before.events
    );
    assert_eq!(before.call_status, "completed");
    assert_eq!(before.invalid_resources().await, 1);
    before.stop().await;

    let after = failover_run("after-output").await;
    assert_eq!(after.text(), "attempt:1");
    assert_eq!(
        after.event_count(|event| matches!(event, Ok(ModelEvent::Start { .. }))),
        1,
        "exactly one model start"
    );
    assert!(after.events.last().unwrap().is_err(), "{:?}", after.events);
    assert_eq!(after.call_status, "error");
    assert_eq!(after.invalid_resources().await, 1);
    after.stop().await;
}

/// A plugin result that arrives after Done cannot reopen the model run: the
/// run stays completed and Done stays the last model event.
#[tokio::test]
#[ignore = "requires deno"]
async fn post_done_plugin_failures_do_not_reopen_the_model_run() {
    for model_id in ["done-resource-error", "done-request-error", "done-throw"] {
        let run = failover_run(model_id).await;
        assert_eq!(run.text(), "terminal", "{model_id}");
        assert_eq!(
            run.event_count(|event| matches!(event, Ok(ModelEvent::Start { .. }))),
            1,
            "{model_id}: exactly one model start"
        );
        assert!(
            run.events.iter().all(Result::is_ok),
            "{model_id}: {:?}",
            run.events
        );
        assert_eq!(
            run.event_count(|event| matches!(event, Ok(ModelEvent::Done(_)))),
            1,
            "{model_id}"
        );
        assert!(
            matches!(run.events.last(), Some(Ok(ModelEvent::Done(_)))),
            "{model_id}: Done must be the final model event"
        );
        assert_eq!(run.call_status, "completed", "{model_id}");
        assert_eq!(run.invalid_resources().await, 0, "{model_id}");
        run.stop().await;
    }
}

/// A successful post-Done patch is persisted exactly once, after the model
/// terminal.
#[tokio::test]
#[ignore = "requires deno"]
async fn post_done_patch_is_persisted_exactly_once() {
    let run = failover_run("done-completed-patch").await;
    assert_eq!(run.text(), "terminal");
    assert!(run.events.iter().all(Result::is_ok), "{:?}", run.events);
    assert_eq!(run.call_status, "completed");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if run
                .resources()
                .await
                .iter()
                .any(|record| record.private_data["token"] == "rotated")
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the successful patch must actually be persisted");
    assert_eq!(
        run.resources()
            .await
            .iter()
            .filter(|record| record.private_data["token"] == "rotated")
            .count(),
        1,
        "successful token patch must outlive the model stream"
    );
    assert_eq!(run.invalid_resources().await, 0);
    run.stop().await;
}

/// The post-Done deadline cancels a plugin invocation that only settles on
/// abort, without stopping the worker.
#[tokio::test]
#[ignore = "requires deno"]
async fn post_done_deadline_cancels_a_pending_invocation() {
    let run = failover_run("done-pending").await;
    assert!(run.events.iter().all(Result::is_ok), "{:?}", run.events);
    assert_eq!(run.call_status, "completed");
    let idle = tokio::time::timeout(
        Duration::from_secs(20),
        run.worker.invoke(
            "resource.action",
            serde_json::json!({"resourceType":"account", "actionId":"wait-idle", "resource": {}}),
            CancellationToken::new(),
        ),
    )
    .await
    .expect("the post-Done deadline must cancel its invocation without stop()")
    .unwrap();
    assert_eq!(idle["title"], "idle");
    run.stop().await;
}

/// A plugin that never answers and ignores abort is still cleaned up by the
/// bounded post-Done deadline.
#[tokio::test]
#[ignore = "requires deno"]
async fn post_done_deadline_cleans_up_a_silent_invocation() {
    let run = failover_run("done-silent").await;
    assert!(run.events.iter().all(Result::is_ok), "{:?}", run.events);
    assert_eq!(run.call_status, "completed");
    assert!(
        !run.worker.inner.host.invocations.lock().await.is_empty(),
        "the post-Done cleanup must still own the invocation before its deadline"
    );
    let started = std::time::Instant::now();
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if run.worker.inner.host.invocations.lock().await.is_empty() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the 10s post-Done deadline must cancel a plugin that never answers");
    assert!(
        started.elapsed() >= Duration::from_secs(5),
        "invocation cleanup must come from the post-Done deadline, not an early drop"
    );
    run.stop().await;
}

/// A process exit after the model terminal must leave a usable new worker
/// generation instead of reusing the dead reader.
#[tokio::test]
#[ignore = "requires deno"]
async fn post_done_process_exit_forces_a_new_generation() {
    let run = failover_run("done-crash").await;
    assert_eq!(run.text(), "terminal");
    assert!(run.events.iter().all(Result::is_ok), "{:?}", run.events);
    assert_eq!(run.call_status, "completed");
    // The fixture exits Deno 150ms after the queued done event. Wait for the
    // old generation to fail instead of sleeping a fixed interval; failing the
    // generation clears its in-flight invocation, which is the observable
    // signal that the reader saw the exit.
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if run.worker.inner.host.invocations.lock().await.is_empty() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the post-Done process exit must fail the old generation");
    let value = tokio::time::timeout(
        Duration::from_secs(10),
        run.worker.invoke(
            "resource.action",
            serde_json::json!({"resourceType":"account", "actionId":"wait-idle", "resource": {}}),
            CancellationToken::new(),
        ),
    )
    .await
    .expect("the worker must restart after a post-Done process exit")
    .expect("the new generation must not inherit the old reader failure");
    assert_eq!(value["title"], "idle");
    assert_eq!(run.invalid_resources().await, 0);
    run.stop().await;
}

/// A worker whose child is a real long-lived `/usr/bin/tail` process.
#[cfg(unix)]
async fn sleeping_worker(
    root: &Path,
    store: Store,
    plugin_id: &str,
) -> (
    PluginEntry,
    PluginWorker,
    mpsc::UnboundedReceiver<WorkerStreamItem>,
) {
    use std::os::unix::fs::PermissionsExt;
    let executable = root.join(format!("{plugin_id}.sh"));
    std::fs::write(&executable, "#!/bin/sh\nexec /usr/bin/tail -f /dev/null\n").unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(root.join("unused.ts"), "// unused\n").unwrap();
    let loader = super::super::definition::PluginDefinitionLoader::for_test(root).unwrap();
    let entry = PluginEntry {
        directory: root.to_owned(),
        entry: root.join("unused.ts"),
        manifest: serde_json::from_value(serde_json::json!({
            "apiVersion": 1,
            "id": plugin_id,
            "name": "Sleeping fake worker",
            "version": "1.0.0",
            "entry": "unused.ts",
            "icon": "unused.svg"
        }))
        .unwrap(),
        definition: serde_json::from_value(serde_json::json!({"providers": []})).unwrap(),
        icon: String::new(),
    };
    let worker = PluginWorker::new(&entry, executable, loader, store);
    let items = worker
        .invoke_streaming(
            "test",
            serde_json::Value::Null,
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    (entry, worker, items)
}

#[cfg(unix)]
async fn worker_pid(worker: &PluginWorker) -> u32 {
    worker
        .child_pid_for_test()
        .await
        .expect("running worker child")
}

/// `None` means the child was reaped; a zombie would still be listed.
#[cfg(unix)]
fn process_state(pid: u32) -> Option<String> {
    let output = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .expect("ps");
    let state = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!state.is_empty()).then_some(state)
}

#[cfg(unix)]
fn wait_until_reaped(pid: u32) {
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        match process_state(pid) {
            None => return,
            Some(state) => {
                assert!(
                    std::time::Instant::now() < deadline,
                    "plugin child {pid} still exists as '{state}' after 2s"
                );
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

/// Process-level admission closes with the drained worker map, every worker's
/// stop must settle its in-flight calls, and no child may survive shutdown —
/// all while this test keeps the registry (and therefore every worker Arc)
/// alive.
#[cfg(unix)]
#[tokio::test]
async fn shutdown_stops_all_workers_settles_calls_and_rejects_new_admission() {
    let root = tempfile::tempdir().unwrap();
    let (_directory, registry) = test_registry().await;
    let mut entries = Vec::new();
    let mut pids = Vec::new();
    let mut in_flight = Vec::new();
    for plugin_id in ["com.n1.first", "com.n1.second", "com.n1.third"] {
        let (entry, worker, items) =
            sleeping_worker(root.path(), registry.inner.store.clone(), plugin_id).await;
        pids.push(worker_pid(&worker).await);
        registry
            .inner
            .workers
            .lock()
            .await
            .insert(plugin_id.into(), Arc::new(worker));
        entries.push(entry);
        in_flight.push(items);
    }
    assert_eq!(registry.inner.workers.lock().await.len(), 3);

    registry.shutdown().await.unwrap();

    assert!(
        registry.inner.workers.lock().await.is_empty(),
        "shutdown must atomically drain the production worker map"
    );
    for mut items in in_flight {
        let terminal = tokio::time::timeout(Duration::from_secs(2), items.recv())
            .await
            .expect("shutdown must settle the in-flight invocation")
            .expect("an invocation has exactly one terminal item");
        assert!(
            matches!(
                terminal,
                WorkerStreamItem::Result(Err(Error::Provider(ref message)))
                    if message == "plugin worker stopped"
            ),
            "unexpected terminal item: {terminal:?}"
        );
        assert!(
            tokio::time::timeout(Duration::from_secs(1), items.recv())
                .await
                .unwrap()
                .is_none(),
            "the invocation channel must close after the terminal item"
        );
    }
    for pid in pids {
        assert!(
            process_state(pid).is_none(),
            "plugin child {pid} must be reaped before shutdown returns"
        );
    }
    for entry in &entries {
        assert!(
            matches!(
                registry.acquire_worker(entry, Path::new("unused")).await,
                Err(Error::Cancelled)
            ),
            "closed registry must reject a new call for {}",
            entry.manifest.id
        );
    }
    assert!(
        registry.inner.workers.lock().await.is_empty(),
        "rejected calls must not recreate a worker"
    );
    registry
        .shutdown()
        .await
        .expect("repeated shutdown is a no-op");
}

/// Every worker must still be stopped when an earlier stop fails, and the
/// caller must receive all stop failures instead of only the first one.
#[cfg(unix)]
#[tokio::test]
async fn shutdown_reports_every_worker_stop_failure_after_draining() {
    let root = tempfile::tempdir().unwrap();
    let (_directory, registry) = test_registry().await;
    let mut pids = Vec::new();
    for plugin_id in ["com.b51.multi-stop-a", "com.b51.multi-stop-b"] {
        let (_entry, worker, _items) =
            sleeping_worker(root.path(), registry.inner.store.clone(), plugin_id).await;
        worker.fail_next_stop_for_test();
        pids.push(worker_pid(&worker).await);
        registry
            .inner
            .workers
            .lock()
            .await
            .insert(plugin_id.into(), Arc::new(worker));
    }

    let error = registry
        .shutdown()
        .await
        .expect_err("both injected stop failures must be reported");
    let message = error.to_string();
    assert!(message.contains("com.b51.multi-stop-a"), "{message}");
    assert!(message.contains("com.b51.multi-stop-b"), "{message}");
    assert!(
        registry.inner.workers.lock().await.is_empty(),
        "shutdown must continue stopping every worker after a failure"
    );
    for pid in pids {
        wait_until_reaped(pid);
    }
}

/// Cancelling `PluginRegistry::shutdown` while a worker stop is in progress
/// must leave the entry in the production table; the next owner resumes it and
/// the deferred reaper still collects the child.
#[cfg(unix)]
#[tokio::test]
async fn cancelling_shutdown_keeps_the_worker_for_the_next_owner() {
    let root = tempfile::tempdir().unwrap();
    let (_directory, registry) = test_registry().await;
    let plugin_id = "com.b51.cancelled-stop";
    let (_entry, worker, mut items) =
        sleeping_worker(root.path(), registry.inner.store.clone(), plugin_id).await;
    let pid = worker_pid(&worker).await;
    let gate = worker.gate_next_stop();
    registry
        .inner
        .workers
        .lock()
        .await
        .insert(plugin_id.into(), Arc::new(worker));

    let first = tokio::spawn({
        let registry = registry.clone();
        async move { registry.shutdown().await }
    });
    gate.entered.notified().await;
    first.abort();
    let _ = first.await;
    assert!(
        registry.inner.workers.lock().await.contains_key(plugin_id),
        "a cancelled stop must leave the worker in the table for the next owner"
    );

    registry.shutdown().await.unwrap();
    assert!(registry.inner.workers.lock().await.is_empty());
    wait_until_reaped(pid);
    let terminal = tokio::time::timeout(Duration::from_secs(2), items.recv())
        .await
        .expect("the resumed stop must settle the in-flight invocation")
        .expect("an invocation has exactly one terminal item");
    assert!(matches!(
        terminal,
        WorkerStreamItem::Result(Err(Error::Provider(ref message)))
            if message == "plugin worker stopped"
    ));
    assert!(tokio::time::timeout(Duration::from_secs(1), items.recv())
        .await
        .unwrap()
        .is_none());
}

/// A `terminate_generation` call can take the process outside the registry
/// table. `shutdown` must not return while that stop is still in flight.
#[cfg(unix)]
#[tokio::test]
async fn shutdown_waits_for_an_out_of_table_terminate_stop() {
    let root = tempfile::tempdir().unwrap();
    let (_directory, registry) = test_registry().await;
    let plugin_id = "com.b51.late-terminate";
    let (_entry, worker, _items) =
        sleeping_worker(root.path(), registry.inner.store.clone(), plugin_id).await;
    let pid = worker_pid(&worker).await;
    let worker = Arc::new(worker);
    let gate = worker.gate_next_stop();
    registry
        .inner
        .workers
        .lock()
        .await
        .insert(plugin_id.into(), worker.clone());

    let terminating = tokio::spawn({
        let worker = worker.clone();
        async move { worker.terminate_current_generation_for_test().await }
    });
    gate.entered.notified().await;
    let mut shutdown = tokio::spawn({
        let registry = registry.clone();
        async move { registry.shutdown().await }
    });
    assert!(
        tokio::time::timeout(Duration::from_millis(300), &mut shutdown)
            .await
            .is_err(),
        "registry shutdown returned while terminate_generation still owned the process"
    );
    gate.release.notify_one();
    assert!(terminating.await.unwrap());
    shutdown.await.unwrap().unwrap();
    wait_until_reaped(pid);
}

/// A stop error published by a shutdown that is cancelled while another stop
/// still settles must be delivered by the next complete shutdown, not lost
/// with the local vector.
#[cfg(unix)]
#[tokio::test]
async fn cancelled_shutdown_keeps_a_stop_error_for_the_next_owner() {
    use std::time::Instant;

    let root = tempfile::tempdir().unwrap();
    let (_directory, registry) = test_registry().await;
    let plugin_id = "com.b51.cancelled-error";
    let (_entry, worker, _items) =
        sleeping_worker(root.path(), registry.inner.store.clone(), plugin_id).await;
    let pid = worker_pid(&worker).await;
    let worker = Arc::new(worker);
    let gate = worker.gate_next_stop();
    registry
        .inner
        .workers
        .lock()
        .await
        .insert(plugin_id.into(), worker.clone());

    // Keep an out-of-table stop in flight so shutdown blocks in
    // `settle_stops` after it has already published the worker stop error.
    let terminating = tokio::spawn({
        let worker = worker.clone();
        async move { worker.terminate_current_generation_for_test().await }
    });
    gate.entered.notified().await;
    worker.fail_next_stop_for_test();
    let mut first = tokio::spawn({
        let registry = registry.clone();
        async move { registry.shutdown().await }
    });
    let deadline = Instant::now() + Duration::from_secs(2);
    while !registry.inner.workers.lock().await.is_empty() {
        assert!(
            Instant::now() < deadline,
            "shutdown did not drain the worker table"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(300), &mut first)
            .await
            .is_err(),
        "shutdown returned before the out-of-table stop settled"
    );
    first.abort();
    let _ = first.await;

    gate.release.notify_one();
    assert!(terminating.await.unwrap());
    let error = registry
        .shutdown()
        .await
        .expect_err("the cancelled shutdown's stop error must be delivered once");
    assert!(
        error.to_string().contains("injected plugin stop failure"),
        "unexpected error: {error}"
    );
    registry
        .shutdown()
        .await
        .expect("the settled stop error is delivered only once");
    wait_until_reaped(pid);
}

/// The background quota refresh must not retain the registry after its last
/// owner drops; otherwise an unserved App keeps Store/runtime/workers alive.
#[tokio::test]
async fn quota_refresh_does_not_retain_the_registry_after_drop() {
    let (_directory, registry) = test_registry().await;
    let weak = Arc::downgrade(&registry.inner);
    registry.start_quota_refresh();
    drop(registry);
    tokio::time::timeout(Duration::from_secs(2), async {
        while weak.upgrade().is_some() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("quota refresh retained the registry after its owner dropped");
}

/// A configured Fast variant is an alias of its base model: the upstream row
/// stays in plugin state for routing but never appears in a model list.
#[test]
fn fast_variant_upstream_ids_are_hidden_from_model_lists() {
    let descriptor = |model_id: &str, fast: Option<&str>| PluginModelDescriptor {
        id: format!("plugin:dev:p:{model_id}"),
        plugin_id: "dev".into(),
        plugin_name: "Dev".into(),
        provider_id: "p".into(),
        model_id: model_id.into(),
        display_name: model_id.into(),
        description: None,
        quota_summary: None,
        model_note: None,
        icon: String::new(),
        provider_type: "openai".into(),
        max_output_tokens: None,
        images: false,
        enabled: true,
        fast_model_id: fast.map(str::to_owned),
        effort_options: Vec::new(),
        context_options: Vec::new(),
        default_effort: None,
        default_context: None,
        custom_headers_enabled: false,
        custom_headers: Default::default(),
        default_headers: Default::default(),
        extra_params_enabled: false,
        extra_params: serde_json::json!({}),
    };
    let models = vec![
        descriptor("chat", Some("chat-fast")),
        descriptor("chat-fast", None),
        descriptor("other", None),
    ];
    assert_eq!(
        PluginRegistry::fast_variant_model_ids(&models),
        HashSet::from(["chat-fast".to_owned()])
    );
}
