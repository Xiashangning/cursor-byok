//! Gated delete/reorder behavior, rollback coverage, and lock ownership tests.
use crate::model::{ModelConfig, ModelConfigInput};

use super::*;

async fn create_model(f: &CatalogFixture, model_id: &str, sort_order: i64) -> ModelConfig {
    let mut input = target(model_id);
    input.sort_order = sort_order;
    let mut created = f.catalog.create_models(&[input]).await.unwrap();
    created.remove(0)
}

fn model_input(model_id: &str, sort_order: i64) -> ModelConfigInput {
    ModelConfigInput {
        sort_order,
        display_name: format!("Model {model_id}"),
        group_name: None,
        base_url: "https://cold.example.com/v1".into(),
        use_full_url: false,
        api_key: "cold-key".into(),
        tooltip_data: "note".into(),
        model_id: model_id.into(),
        fast_model_id: String::new(),
        default_context: None,
        default_effort: None,
        effort_options: Vec::new(),
        context_options: Vec::new(),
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

#[tokio::test]
async fn deleting_selected_commit_model_restores_direct_and_unlinks_calls() {
    let f = fixture().await;
    let model = create_model(&f, "commit-model", 1).await;
    select_commit(&f.store, &model.model_hash).await;
    add_linked_call(&f.store, &model.model_hash, "linked-call").await;

    f.catalog.delete_model(&model.model_hash).await.unwrap();

    assert!(f.store.model(&model.model_hash).await.unwrap().is_none());
    let settings = f.store.commit_settings().await.unwrap();
    assert_eq!(
        settings,
        CommitSettings {
            mode: CommitMode::Direct,
            model_id: String::new(),
            parameters: Default::default(),
            prompt: "Keep prompt".into(),
            prompt_locale: CommitPromptLocale::EnUs,
        }
    );
    let call = f.store.llm_call("linked-call").await.unwrap().unwrap();
    assert_eq!(call.model_hash, None);
    assert_eq!(call.model_id, "upstream");
    f.plugins.shutdown().await.unwrap();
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
        let f = fixture().await;
        let model = create_model(&f, "commit-model", 1).await;
        crate::model_catalog::test_support::write_commit_settings(
            &f.store,
            CommitSettings {
                mode: CommitMode::Custom,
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
        add_linked_call(&f.store, &model.model_hash, "linked-call").await;
        let before = snapshot(&f.store).await;
        sqlx::query(trigger).execute(f.store.pool()).await.unwrap();

        let error = f.catalog.delete_model(&model.model_hash).await.unwrap_err();
        assert!(error.to_string().contains(expected_error), "{error}");
        assert_eq!(snapshot(&f.store).await, before);
        f.plugins.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn deleting_unselected_model_preserves_direct_settings_and_missing_settings_row() {
    for saved_direct_settings in [false, true] {
        let f = fixture().await;
        let model = create_model(&f, "unused-model", 1).await;
        if saved_direct_settings {
            crate::model_catalog::test_support::write_commit_settings(
                &f.store,
                CommitSettings {
                    prompt: "Keep the direct preference".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        }
        add_linked_call(&f.store, &model.model_hash, "linked-call").await;
        let before = snapshot(&f.store).await;

        f.catalog.delete_model(&model.model_hash).await.unwrap();

        assert!(f.store.model(&model.model_hash).await.unwrap().is_none());
        let after = snapshot(&f.store).await;
        assert_eq!(after["commit"], before["commit"]);
        assert!(f.store.commit_settings().await.unwrap().is_direct());
        assert_eq!(
            f.store
                .llm_call("linked-call")
                .await
                .unwrap()
                .unwrap()
                .model_hash,
            None
        );
        f.plugins.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn deleting_selected_model_rolls_back_when_call_unlink_fails() {
    let f = fixture().await;
    let model = create_model(&f, "commit-model", 1).await;
    crate::model_catalog::test_support::write_commit_settings(
        &f.store,
        CommitSettings {
            mode: CommitMode::Custom,
            model_id: model.model_hash.clone(),
            prompt: "Keep this prompt".into(),
            parameters: crate::model::SelectionParameters {
                fast: Some(true),
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .await
    .unwrap();
    add_linked_call(&f.store, &model.model_hash, "linked-call").await;
    let before = snapshot(&f.store).await;
    // Fire only after Commit clearing has actually happened in this transaction.
    sqlx::query("CREATE TRIGGER reject_call_unlink BEFORE UPDATE OF model_hash ON llm_calls WHEN OLD.model_hash IS NOT NULL AND NEW.model_hash IS NULL AND (SELECT json_extract(value_json, '$.model_id') FROM service_settings WHERE setting_key = 'commit_settings') = '' BEGIN SELECT RAISE(ABORT, 'unlink failed after commit reset'); END")
        .execute(f.store.pool())
        .await
        .unwrap();

    let error = f.catalog.delete_model(&model.model_hash).await.unwrap_err();

    assert!(
        error
            .to_string()
            .contains("unlink failed after commit reset"),
        "{error}"
    );
    assert_eq!(snapshot(&f.store).await, before);
    f.plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn deleting_selected_model_rolls_back_when_delete_affects_zero_rows() {
    let f = fixture().await;
    let model = create_model(&f, "commit-model", 1).await;
    crate::model_catalog::test_support::write_commit_settings(
        &f.store,
        CommitSettings {
            mode: CommitMode::Custom,
            model_id: model.model_hash.clone(),
            prompt: "Keep on zero deleted rows".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    add_linked_call(&f.store, &model.model_hash, "linked-call").await;
    let before = snapshot(&f.store).await;
    // IGNORE returns a successful SQL execution with zero affected rows, only
    // after both earlier writes. This targets the rows_affected guard, not '?'.
    sqlx::query("CREATE TRIGGER skip_model_delete BEFORE DELETE ON model_configs WHEN (SELECT json_extract(value_json, '$.model_id') FROM service_settings WHERE setting_key = 'commit_settings') = '' AND (SELECT model_hash FROM llm_calls WHERE call_id = 'linked-call') IS NULL BEGIN SELECT RAISE(IGNORE); END")
        .execute(f.store.pool())
        .await
        .unwrap();

    let error = f.catalog.delete_model(&model.model_hash).await.unwrap_err();

    assert!(
        matches!(error, Error::ModelNotFound(ref id) if id == &format!("model {}", model.model_hash)),
        "{error}"
    );
    assert_eq!(snapshot(&f.store).await, before);
    f.plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn deleting_missing_selected_model_preserves_the_dangling_settings_and_call() {
    let f = fixture().await;
    let model = create_model(&f, "commit-model", 1).await;
    crate::model_catalog::test_support::write_commit_settings(
        &f.store,
        CommitSettings {
            mode: CommitMode::Custom,
            model_id: model.model_hash.clone(),
            prompt: "Do not guess a replacement".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    add_linked_call(&f.store, &model.model_hash, "linked-call").await;
    // Construct corrupt external state; a failed delete must not repair it by
    // silently committing a switch to direct forwarding.
    sqlx::query("DELETE FROM model_configs WHERE model_hash = ?")
        .bind(&model.model_hash)
        .execute(f.store.pool())
        .await
        .unwrap();
    let before = snapshot(&f.store).await;

    let error = f.catalog.delete_model(&model.model_hash).await.unwrap_err();

    assert!(
        matches!(error, Error::ModelNotFound(ref id) if id == &format!("model {}", model.model_hash)),
        "{error}"
    );
    assert_eq!(snapshot(&f.store).await, before);
    f.plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn deleting_missing_model_reports_not_found_without_side_effects() {
    let f = fixture().await;
    let kept = create_model(&f, "kept-model", 1).await;
    add_linked_call(&f.store, &kept.model_hash, "linked-call").await;
    let before = snapshot(&f.store).await;

    assert_not_found(f.catalog.delete_model("missing-hash").await.unwrap_err());

    assert!(f.store.model(&kept.model_hash).await.unwrap().is_some());
    assert_eq!(snapshot(&f.store).await, before);
    f.plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn deleting_model_rolls_back_unlink_when_model_delete_fails() {
    let f = fixture().await;
    let removed = create_model(&f, "removed-model", 1).await;
    let kept = create_model(&f, "kept-model", 2).await;
    let selected = crate::model_catalog::test_support::write_commit_settings(
        &f.store,
        CommitSettings {
            mode: CommitMode::Custom,
            model_id: kept.model_hash.clone(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    add_linked_call(&f.store, &removed.model_hash, "linked-call").await;
    let before = snapshot(&f.store).await;
    sqlx::query("CREATE TRIGGER reject_model_delete BEFORE DELETE ON model_configs BEGIN SELECT RAISE(ABORT, 'model delete failed'); END")
        .execute(f.store.pool())
        .await
        .unwrap();

    let error = f
        .catalog
        .delete_model(&removed.model_hash)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("model delete failed"), "{error}");
    assert_eq!(snapshot(&f.store).await, before);

    sqlx::query("DROP TRIGGER reject_model_delete")
        .execute(f.store.pool())
        .await
        .unwrap();
    f.catalog.delete_model(&removed.model_hash).await.unwrap();
    assert!(f.store.model(&removed.model_hash).await.unwrap().is_none());
    assert_eq!(
        f.store
            .llm_call("linked-call")
            .await
            .unwrap()
            .unwrap()
            .model_hash,
        None
    );
    assert_eq!(f.store.commit_settings().await.unwrap(), selected);
    f.plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn corrupt_commit_settings_reject_deletion_without_overwriting_the_row() {
    let f = fixture().await;
    let model = create_model(&f, "commit-model", 1).await;
    sqlx::query("INSERT INTO service_settings(setting_key, value_json) VALUES ('commit_settings', 'not json')")
        .execute(f.store.pool())
        .await
        .unwrap();
    let before = snapshot(&f.store).await;

    let error = f.catalog.delete_model(&model.model_hash).await.unwrap_err();

    assert!(error.to_string().contains("commit_settings"), "{error}");
    assert!(
        error.to_string().contains("model deletion was not applied"),
        "{error}"
    );
    assert_eq!(snapshot(&f.store).await, before);
    f.plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn reorder_models_rolls_back_when_second_update_fails() {
    let f = fixture().await;
    let first = create_model(&f, "first-model", 1).await;
    let second = create_model(&f, "second-model", 2).await;
    let before = snapshot(&f.store).await;
    sqlx::query("CREATE TRIGGER reject_second_reorder BEFORE UPDATE OF sort_order ON model_configs WHEN OLD.display_name = 'Model first-model' AND (SELECT sort_order FROM model_configs WHERE display_name = 'Model second-model') = 1 BEGIN SELECT RAISE(ABORT, 'second reorder update failed'); END")
        .execute(f.store.pool())
        .await
        .unwrap();

    let error = f
        .catalog
        .reorder_models(&[second.model_hash, first.model_hash])
        .await
        .unwrap_err();

    assert!(
        error.to_string().contains("second reorder update failed"),
        "{error}"
    );
    assert_eq!(snapshot(&f.store).await, before);
    f.plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn model_sort_waits_for_write_ownership_before_reading() {
    let f = fixture().await;
    let write = f.store.lock_writes().await;
    f.store.pool().close().await;
    let sorting = f.catalog.reorder_models(&[]);
    tokio::pin!(sorting);
    assert!(futures_util::poll!(&mut sorting).is_pending());
    drop(write);
    assert!(sorting.await.is_err());
    f.plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn model_order_replacement_validates_complete_model_set() {
    let f = fixture().await;
    let first = create_model(&f, "model-a", 1).await;
    let second = create_model(&f, "model-b", 2).await;
    select_commit(&f.store, &first.model_hash).await;
    add_linked_call(&f.store, &first.model_hash, "linked-call").await;
    sqlx::query("UPDATE model_configs SET updated_at_ms = 0")
        .execute(f.store.pool())
        .await
        .unwrap();
    let before_commit = f.store.commit_settings().await.unwrap();
    let before_call = f.store.llm_call("linked-call").await.unwrap().unwrap();
    let first_before = f.store.model(&first.model_hash).await.unwrap().unwrap();

    let reordered = f
        .catalog
        .reorder_models(&[second.model_hash.clone(), first.model_hash.clone()])
        .await
        .unwrap();

    assert_eq!(reordered.len(), 2);
    assert_eq!(reordered[0].model_hash, second.model_hash);
    assert_eq!(reordered[0].sort_order, 1);
    assert_eq!(reordered[1].model_hash, first.model_hash);
    assert_eq!(reordered[1].sort_order, 2);
    assert!(reordered[0].updated_at_ms > 0);
    assert_eq!(reordered[0].updated_at_ms, reordered[1].updated_at_ms);
    assert_eq!(
        f.store
            .models()
            .await
            .unwrap()
            .iter()
            .map(|model| model.model_hash.clone())
            .collect::<Vec<_>>(),
        vec![second.model_hash.clone(), first.model_hash.clone()]
    );
    let first_after = f.store.model(&first.model_hash).await.unwrap().unwrap();
    assert_eq!(first_after.model_id, first.model_id);
    assert_eq!(first_after.display_name, first.display_name);
    assert_eq!(first_after.api_key, first_before.api_key);
    assert_eq!(f.store.commit_settings().await.unwrap(), before_commit);
    let call = f.store.llm_call("linked-call").await.unwrap().unwrap();
    assert_eq!(call.model_hash, before_call.model_hash);
    assert_eq!(call.model_id, before_call.model_id);

    let before = snapshot(&f.store).await;
    for hashes in [
        vec![second.model_hash.clone()],
        vec![
            second.model_hash.clone(),
            first.model_hash.clone(),
            "extra".into(),
        ],
        vec![second.model_hash.clone(), second.model_hash.clone()],
        vec![second.model_hash.clone(), "stale".into()],
    ] {
        let error = f.catalog.reorder_models(&hashes).await.unwrap_err();
        assert_conflict(error);
        assert_eq!(snapshot(&f.store).await, before);
    }
    f.plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn delete_and_reorder_do_not_require_warmed_plugin_inventory() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        root.path().join("cold-order.db").display()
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
    let first = crate::model_catalog::test_support::create_model(&store, &model_input("cold-a", 1))
        .await
        .unwrap();
    let second =
        crate::model_catalog::test_support::create_model(&store, &model_input("cold-b", 2))
            .await
            .unwrap();

    let reordered = catalog
        .reorder_models(&[second.model_hash.clone(), first.model_hash.clone()])
        .await
        .unwrap();
    assert_eq!(reordered[0].model_hash, second.model_hash);
    assert_eq!(reordered[1].model_hash, first.model_hash);

    catalog.delete_model(&first.model_hash).await.unwrap();
    assert!(store.model(&first.model_hash).await.unwrap().is_none());
    plugins.shutdown().await.unwrap();
}
