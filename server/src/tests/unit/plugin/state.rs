use super::*;
#[path = "settings_ids.rs"]
mod settings_ids;
#[path = "state_cleanup.rs"]
mod state_cleanup;
#[path = "state_validation.rs"]
mod state_validation;

#[test]
fn cooling_without_deadline_is_available_and_expired_snapshot_is_ready() {
    for retry_at_ms in [None, Some(0)] {
        let state = ResourceState::Cooling {
            retry_at_ms,
            message: Some("old".into()),
        };
        assert!(state.is_ready(1));
        let record = ResourceRecord {
            id: "id".into(),
            key: "key".into(),
            private_data: serde_json::Value::Null,
            state,
            created_at_ms: 0,
            updated_at_ms: 0,
        };
        assert_eq!(
            record.snapshot("account")["state"],
            serde_json::json!({"status":"ready"})
        );
    }
}

fn store() -> (tempfile::TempDir, PluginStateStore) {
    let root = tempfile::tempdir().unwrap();
    let data = PluginDataStore::for_test(root.path().join("data")).unwrap();
    (root, PluginStateStore::new(data))
}

#[tokio::test]
async fn upserts_resources_by_key_and_applies_patches() {
    let (_root, store) = store();
    let outcome = store
        .upsert_resources(
            "dev.example",
            "account",
            vec![ResourceDraft {
                key: "acct-1".into(),
                private_data: serde_json::json!({"token":"one"}),
                state: None,
            }],
        )
        .await
        .unwrap();
    assert_eq!(outcome.added, 1);
    let outcome = store
        .upsert_resources(
            "dev.example",
            "account",
            vec![ResourceDraft {
                key: "acct-1".into(),
                private_data: serde_json::json!({"token":"two"}),
                state: None,
            }],
        )
        .await
        .unwrap();
    assert_eq!(outcome.updated, 1);
    let records = store.resources("dev.example", "account").await.unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].private_data["token"], "two");

    store
        .apply_patch(
            "dev.example",
            "account",
            &records[0],
            ResourcePatch {
                private_data: None,
                state: Some(ResourceStateInput::Cooling {
                    retry_at_ms: Some(200),
                    message: None,
                }),
            },
        )
        .await
        .unwrap();
    let records = store.resources("dev.example", "account").await.unwrap();
    assert!(!records[0].state.is_ready(100));
    assert!(records[0].state.is_ready(300), "cooling expires over time");
}

#[tokio::test]
async fn patch_persistence_failures_are_propagated() {
    let (root, store) = store();
    store
        .upsert_resources(
            "dev.example",
            "account",
            vec![ResourceDraft {
                key: "acct-1".into(),
                private_data: serde_json::json!({"token":"one"}),
                state: None,
            }],
        )
        .await
        .unwrap();
    let record = store
        .resources("dev.example", "account")
        .await
        .unwrap()
        .remove(0);
    let plugin_directory = root.path().join("data/dev.example");
    std::fs::remove_dir_all(&plugin_directory).unwrap();
    std::fs::write(&plugin_directory, "blocks directory creation").unwrap();

    let result = store
        .apply_patch(
            "dev.example",
            "account",
            &record,
            ResourcePatch {
                private_data: Some(serde_json::json!({"token":"rotated"})),
                state: None,
            },
        )
        .await;
    assert!(
        matches!(&result, Err(Error::Config(message)) if message.contains("plugin data ")),
        "patch persistence must surface the plugin data failure: {result:?}"
    );
}

#[tokio::test]
async fn replaces_model_catalogs() {
    let (_root, store) = store();
    let model = StoredModel::from_definition(&serde_json::json!({
        "id": "gpt-test",
        "displayName": "GPT Test",
        "capabilities": {"images": true},
        "effortOptions": ["low", "XHIGH", " "],
        "contextOptions": ["200k", "200K", "1m"],
        "privateData": {"reasoningEfforts": ["low"]},
    }))
    .unwrap();
    store
        .replace_models("dev.example", "codex", &[model])
        .await
        .unwrap();
    let models = store.models("dev.example", "codex").await.unwrap();
    assert_eq!(models.len(), 1);
    assert!(models[0].images);
    // 选项按覆盖路径的同一规则归一:小写、去空、保序去重。
    assert_eq!(models[0].effort_options, vec!["low", "xhigh"]);
    assert_eq!(models[0].context_options, vec!["200k", "1m"]);
    assert_eq!(models[0].private_data["reasoningEfforts"][0], "low");
    assert_eq!(
        models[0].snapshot()["contextOptions"],
        serde_json::json!(["200k", "1m"])
    );
}
