use super::*;

#[tokio::test]
async fn create_update_preserves_explicit_secrets_and_tracks_identity_side_effects() {
    let f = fixture().await;
    let created = f.catalog.create_models(&[target("model-a")]).await.unwrap();
    assert_eq!(created.len(), 1);
    let created = &created[0];
    assert_eq!(created.api_key, "secret-key");
    assert_eq!(
        created.custom_headers["Authorization"],
        "Bearer secret-header"
    );
    let old_hash = created.model_hash.clone();
    select_commit(&f.store, &old_hash).await;
    add_linked_call(&f.store, &old_hash, "linked-call").await;

    // Canonical equivalence allows preserve while upstream model_id changes.
    let mut preserved = preserve_target("model-b");
    preserved.base_url = "  HTTPS://API.EXAMPLE.COM:443/v1/  ".into();
    let updated = f
        .catalog
        .update_models(&[update_item(&old_hash, preserved)])
        .await
        .unwrap();
    let updated = &updated[0];
    assert_ne!(updated.model_hash, old_hash);
    assert_eq!(updated.base_url, "https://api.example.com/v1");
    assert_eq!(updated.model_id, "model-b");
    assert_eq!(updated.api_key, "secret-key");
    assert_eq!(
        updated.custom_headers["Authorization"],
        "Bearer secret-header"
    );
    assert!(f.store.model(&old_hash).await.unwrap().is_none());
    let settings = f.store.commit_settings().await.unwrap();
    assert_eq!(settings.model_id, updated.model_hash);
    assert_eq!(settings.prompt, "Keep prompt");
    let call = f.store.llm_call("linked-call").await.unwrap().unwrap();
    assert_eq!(call.model_hash, None);

    // Literal marker under explicit replace is stored literally; omitted header clears.
    let mut replaced = target("model-b");
    replaced.api_key = SecretOperation::Replace {
        value: crate::model::REDACTED_SECRET.into(),
    };
    replaced.custom_headers = [(
        "X-Tenant".into(),
        HeaderTarget::Literal(crate::model::REDACTED_SECRET.into()),
    )]
    .into_iter()
    .collect();
    let next = f
        .catalog
        .update_models(&[update_item(&updated.model_hash, replaced)])
        .await
        .unwrap();
    let stored = f.store.model(&next[0].model_hash).await.unwrap().unwrap();
    assert_eq!(stored.api_key, crate::model::REDACTED_SECRET);
    assert_eq!(
        stored.custom_headers["X-Tenant"],
        crate::model::REDACTED_SECRET
    );
    assert!(stored.custom_headers.get("Authorization").is_none());
    f.plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn explicit_secret_operations_matrix_is_enforced_for_create_update_and_duplicate() {
    let f = fixture().await;
    let created = f.catalog.create_models(&[target("model-a")]).await.unwrap();
    let hash = created[0].model_hash.clone();

    let mut preserve = preserve_target("model-a");
    preserve.base_url = "https://other.example.com/v1".into();
    let error = f
        .catalog
        .update_models(&[update_item(&hash, preserve)])
        .await
        .unwrap_err();
    assert_validation(error);

    let mut clear_key = target("model-a");
    clear_key.api_key = SecretOperation::Clear;
    assert_validation(
        f.catalog
            .create_models(&[clear_key.clone()])
            .await
            .unwrap_err(),
    );
    assert_validation(
        f.catalog
            .update_models(&[update_item(&hash, clear_key)])
            .await
            .unwrap_err(),
    );

    let mut preserve_missing = preserve_target("model-a");
    preserve_missing.custom_headers = [(
        "X-Missing".into(),
        HeaderTarget::Preserve(crate::model::PreserveHeaderOperation {
            op: crate::model::PreserveHeaderOp::Preserve,
        }),
    )]
    .into_iter()
    .collect();
    assert_validation(
        f.catalog
            .update_models(&[update_item(&hash, preserve_missing.clone())])
            .await
            .unwrap_err(),
    );
    assert_validation(
        f.catalog
            .duplicate_model(&hash, &preserve_missing)
            .await
            .unwrap_err(),
    );

    let mut create_preserve = preserve_target("new-model");
    create_preserve.api_key = SecretOperation::Preserve;
    assert_validation(
        f.catalog
            .create_models(&[create_preserve])
            .await
            .unwrap_err(),
    );

    // Sensitive header clear is allowed by omitting it from the complete map.
    let mut cleared = target("model-a");
    cleared.api_key = SecretOperation::Preserve;
    cleared.custom_headers = [("X-Tenant".into(), HeaderTarget::Literal("tenant-a".into()))]
        .into_iter()
        .collect();
    let updated = f
        .catalog
        .update_models(&[update_item(&hash, cleared)])
        .await
        .unwrap();
    let stored = f
        .store
        .model(&updated[0].model_hash)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.api_key, "secret-key");
    assert!(stored.custom_headers.get("Authorization").is_none());
    f.plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn duplicate_save_is_atomic_and_never_mutates_source() {
    let f = fixture().await;
    let source = f.catalog.create_models(&[target("model-a")]).await.unwrap();
    let source = &source[0];
    let source_before = serde_json::to_value(source).unwrap();

    let mut copy = preserve_target("model-copy");
    copy.display_name = "Copy".into();
    let target = f
        .catalog
        .duplicate_model(&source.model_hash, &copy)
        .await
        .unwrap();
    assert_ne!(target.model_hash, source.model_hash);
    assert_eq!(target.api_key, "secret-key");
    assert_eq!(
        target.custom_headers["Authorization"],
        "Bearer secret-header"
    );
    assert_eq!(
        serde_json::to_value(f.store.model(&source.model_hash).await.unwrap().unwrap()).unwrap(),
        source_before
    );
    assert_eq!(f.store.models().await.unwrap().len(), 2);

    assert_not_found(
        f.catalog
            .duplicate_model("missing", &copy)
            .await
            .unwrap_err(),
    );
    let mut empty_id = copy.clone();
    empty_id.model_id.clear();
    assert_validation(
        f.catalog
            .duplicate_model(&source.model_hash, &empty_id)
            .await
            .unwrap_err(),
    );
    let mut conflict = preserve_target("model-a");
    conflict.display_name = "Conflict".into();
    assert_conflict(
        f.catalog
            .duplicate_model(&source.model_hash, &conflict)
            .await
            .unwrap_err(),
    );
    let mut changed_url = preserve_target("model-copy");
    changed_url.base_url = "https://other.example.com/v1".into();
    assert_validation(
        f.catalog
            .duplicate_model(&source.model_hash, &changed_url)
            .await
            .unwrap_err(),
    );

    sqlx::query("CREATE TRIGGER reject_duplicate BEFORE INSERT ON model_configs BEGIN SELECT RAISE(ABORT, 'duplicate insert failed'); END")
        .execute(f.store.pool())
        .await
        .unwrap();
    let mut rolled_back = preserve_target("model-rollback");
    rolled_back.display_name = "Rollback".into();
    let error = f
        .catalog
        .duplicate_model(&source.model_hash, &rolled_back)
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("duplicate insert failed"),
        "{error}"
    );
    assert_eq!(f.store.models().await.unwrap().len(), 2);
    assert!(f
        .store
        .models()
        .await
        .unwrap()
        .iter()
        .all(|model| model.model_id != "model-rollback"));
    assert_eq!(
        f.store
            .models()
            .await
            .unwrap()
            .iter()
            .filter(|model| model.model_id.is_empty())
            .count(),
        0
    );
    f.plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn unified_group_batch_is_atomic_for_conflicts_validation_and_stale_hashes() {
    let f = fixture().await;
    let created = f
        .catalog
        .create_models(&[target("model-a"), target("model-b")])
        .await
        .unwrap();
    let first_hash = created[0].model_hash.clone();
    let second_hash = created[1].model_hash.clone();

    assert_validation(f.catalog.update_models(&[]).await.unwrap_err());

    let mut first_edit = preserve_target("model-a");
    first_edit.display_name = "Renamed A".into();
    let mut second_edit = preserve_target("model-b");
    second_edit.display_name = "Renamed B".into();
    let updated = f
        .catalog
        .update_models(&[
            update_item(&first_hash, first_edit.clone()),
            update_item(&second_hash, second_edit),
        ])
        .await
        .unwrap();
    assert_eq!(updated.len(), 2);
    assert_eq!(updated[0].display_name, "Renamed A");
    assert_eq!(updated[1].display_name, "Renamed B");

    // Stale current hash rejects the whole batch.
    assert_not_found(
        f.catalog
            .update_models(&[
                update_item(&first_hash, first_edit.clone()),
                update_item("missing-hash", preserve_target("model-b")),
            ])
            .await
            .unwrap_err(),
    );

    // Duplicate addressing of one current hash is a conflict.
    assert_conflict(
        f.catalog
            .update_models(&[
                update_item(&first_hash, first_edit.clone()),
                update_item(&first_hash, preserve_target("model-a")),
            ])
            .await
            .unwrap_err(),
    );

    // Target conflict with another existing model rejects all items.
    let mut colliding = preserve_target("model-b");
    colliding.display_name = "Collision".into();
    assert_conflict(
        f.catalog
            .update_models(&[update_item(&first_hash, colliding)])
            .await
            .unwrap_err(),
    );

    // Validation failure later in the batch rolls back the earlier valid edit.
    let mut invalid = preserve_target("model-b");
    invalid.model_id.clear();
    assert_validation(
        f.catalog
            .update_models(&[
                update_item(&first_hash, first_edit),
                update_item(&second_hash, invalid),
            ])
            .await
            .unwrap_err(),
    );
    let stored = f.store.models().await.unwrap();
    assert_eq!(stored.len(), 2);
    assert_eq!(
        stored
            .iter()
            .find(|model| model.model_hash == first_hash)
            .unwrap()
            .display_name,
        "Renamed A"
    );
    assert_eq!(
        stored
            .iter()
            .find(|model| model.model_hash == second_hash)
            .unwrap()
            .display_name,
        "Renamed B"
    );
    f.plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn single_and_group_url_changes_allow_replacement_key_and_ordinary_headers() {
    let f = fixture().await;
    let ordinary = |model_id: &str| {
        let mut input = target(model_id);
        input.custom_headers = [
            (
                "User-Agent".into(),
                HeaderTarget::Literal("codex-cli".into()),
            ),
            (
                "originator".into(),
                HeaderTarget::Literal("codex_cli_rs".into()),
            ),
            ("X-Tenant".into(), HeaderTarget::Literal("tenant-a".into())),
        ]
        .into_iter()
        .collect();
        input
    };
    // Desktop sends preserve for every unchanged loaded header; ordinary
    // preserves must not trigger the credential URL guard.
    let preserved_ordinary = || {
        [
            (
                "User-Agent".into(),
                HeaderTarget::Preserve(crate::model::PreserveHeaderOperation {
                    op: crate::model::PreserveHeaderOp::Preserve,
                }),
            ),
            (
                "originator".into(),
                HeaderTarget::Preserve(crate::model::PreserveHeaderOperation {
                    op: crate::model::PreserveHeaderOp::Preserve,
                }),
            ),
            (
                "X-Tenant".into(),
                HeaderTarget::Preserve(crate::model::PreserveHeaderOperation {
                    op: crate::model::PreserveHeaderOp::Preserve,
                }),
            ),
        ]
        .into_iter()
        .collect()
    };
    let created = f
        .catalog
        .create_models(&[ordinary("model-a"), ordinary("model-b")])
        .await
        .unwrap();

    let mut single = ordinary("model-a");
    single.base_url = "https://other.example.com/v1".into();
    single.api_key = SecretOperation::Replace {
        value: "replacement-key".into(),
    };
    single.custom_headers = preserved_ordinary();
    let updated = f
        .catalog
        .update_models(&[update_item(&created[0].model_hash, single)])
        .await
        .unwrap();
    assert_eq!(updated[0].base_url, "https://other.example.com/v1");
    assert_eq!(updated[0].api_key, "replacement-key");
    assert_eq!(updated[0].custom_headers["User-Agent"], "codex-cli");
    assert_eq!(updated[0].custom_headers["originator"], "codex_cli_rs");
    assert_eq!(updated[0].custom_headers["X-Tenant"], "tenant-a");

    let mut first = ordinary("model-a");
    first.base_url = "https://group.example.com/v1".into();
    first.api_key = SecretOperation::Replace {
        value: "group-key".into(),
    };
    first.custom_headers = preserved_ordinary();
    let mut second = ordinary("model-b");
    second.base_url = "https://group.example.com/v1".into();
    second.api_key = SecretOperation::Replace {
        value: "group-key".into(),
    };
    second.custom_headers = preserved_ordinary();
    let updated = f
        .catalog
        .update_models(&[
            update_item(&updated[0].model_hash, first),
            update_item(&created[1].model_hash, second),
        ])
        .await
        .unwrap();
    assert_eq!(updated.len(), 2);
    for model in &updated {
        assert_eq!(model.base_url, "https://group.example.com/v1");
        assert_eq!(model.api_key, "group-key");
        assert_eq!(model.custom_headers["User-Agent"], "codex-cli");
        assert_eq!(model.custom_headers["originator"], "codex_cli_rs");
        assert_eq!(model.custom_headers["X-Tenant"], "tenant-a");
    }
    f.plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn canonical_equivalent_group_url_change_allows_preserved_key_and_ordinary_headers() {
    let f = fixture().await;
    let created = f
        .catalog
        .create_models(&[target("model-a"), target("model-b")])
        .await
        .unwrap();
    let preserved = || {
        [
            (
                "Authorization".into(),
                HeaderTarget::Preserve(crate::model::PreserveHeaderOperation {
                    op: crate::model::PreserveHeaderOp::Preserve,
                }),
            ),
            (
                "X-Tenant".into(),
                HeaderTarget::Preserve(crate::model::PreserveHeaderOperation {
                    op: crate::model::PreserveHeaderOp::Preserve,
                }),
            ),
        ]
        .into_iter()
        .collect()
    };
    let items = created
        .iter()
        .map(|model| {
            let mut input = target(&model.model_id);
            input.base_url = "  HTTPS://API.EXAMPLE.COM:443/v1/  ".into();
            input.api_key = SecretOperation::Preserve;
            input.custom_headers = preserved();
            update_item(&model.model_hash, input)
        })
        .collect::<Vec<_>>();
    let updated = f.catalog.update_models(&items).await.unwrap();
    assert_eq!(updated.len(), 2);
    for (model, original) in updated.iter().zip(&created) {
        assert_eq!(model.model_hash, original.model_hash);
        assert_eq!(model.base_url, "https://api.example.com/v1");
        assert_eq!(model.api_key, "secret-key");
        assert_eq!(
            model.custom_headers["Authorization"],
            "Bearer secret-header"
        );
        assert_eq!(model.custom_headers["X-Tenant"], "tenant-a");
    }
    f.plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn group_real_url_change_with_preserved_key_rejects_whole_batch() {
    let f = fixture().await;
    let created = f
        .catalog
        .create_models(&[target("model-a"), target("model-b")])
        .await
        .unwrap();
    let before = snapshot(&f.store).await;
    let item = |model_id: &str| {
        let mut input = target(model_id);
        input.base_url = "https://new.example.com/v1".into();
        input.api_key = SecretOperation::Preserve;
        input.custom_headers = [(
            "X-Tenant".into(),
            HeaderTarget::Preserve(crate::model::PreserveHeaderOperation {
                op: crate::model::PreserveHeaderOp::Preserve,
            }),
        )]
        .into_iter()
        .collect();
        input
    };
    let error = f
        .catalog
        .update_models(&[
            update_item(&created[0].model_hash, item("model-a")),
            update_item(&created[1].model_hash, item("model-b")),
        ])
        .await
        .unwrap_err();
    match error {
        Error::ModelValidation(message) => {
            assert!(
                message.contains("unchanged canonical base URL"),
                "{message}"
            )
        }
        other => panic!("expected validation error, got {other}"),
    }
    assert_eq!(snapshot(&f.store).await, before);
    f.plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn group_url_change_with_sensitive_header_preserve_rejects_whole_batch() {
    let f = fixture().await;
    let created = f
        .catalog
        .create_models(&[target("model-a"), target("model-b")])
        .await
        .unwrap();
    let before = snapshot(&f.store).await;
    let mut first = target("model-a");
    first.base_url = "https://other.example.com/v1".into();
    first.api_key = SecretOperation::Replace {
        value: "new-key".into(),
    };
    first.custom_headers = [("X-Tenant".into(), HeaderTarget::Literal("tenant-a".into()))]
        .into_iter()
        .collect();
    let mut second = target("model-b");
    second.base_url = "https://other.example.com/v1".into();
    second.api_key = SecretOperation::Replace {
        value: "new-key".into(),
    };
    // Even a disabled-but-stored sensitive header keeps its action; preserve on
    // a URL change is intentionally rejected atomically rather than cleared.
    second.custom_headers_enabled = false;
    second.custom_headers = [(
        "Authorization".into(),
        HeaderTarget::Preserve(crate::model::PreserveHeaderOperation {
            op: crate::model::PreserveHeaderOp::Preserve,
        }),
    )]
    .into_iter()
    .collect();
    let error = f
        .catalog
        .update_models(&[
            update_item(&created[0].model_hash, first),
            update_item(&created[1].model_hash, second),
        ])
        .await
        .unwrap_err();
    match error {
        Error::ModelValidation(message) => assert!(
            message.contains("Authorization") && message.contains("unchanged canonical base URL"),
            "{message}"
        ),
        other => panic!("expected validation error, got {other}"),
    }
    assert_eq!(snapshot(&f.store).await, before);
    f.plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn duplicate_inherits_group_name_from_existing_snapshot() {
    let f = fixture().await;
    let mut grouped = target("model-source");
    grouped.group_name = Some("Team".into());
    let source = f.catalog.create_models(&[grouped]).await.unwrap();

    let mut copy = preserve_target("model-copy");
    copy.group_name = None;
    let duplicated = f
        .catalog
        .duplicate_model(&source[0].model_hash, &copy)
        .await
        .unwrap();
    assert_eq!(duplicated.group_name.as_deref(), Some("Team"));

    let mut explicit = preserve_target("model-copy-explicit");
    explicit.group_name = Some("Other".into());
    let duplicated = f
        .catalog
        .duplicate_model(&source[0].model_hash, &explicit)
        .await
        .unwrap();
    assert_eq!(duplicated.group_name.as_deref(), Some("Other"));

    let mut first = target("batch-first");
    first.base_url = "https://batch.example.com/v1".into();
    first.group_name = Some("BatchTeam".into());
    let mut second = target("batch-second");
    second.base_url = "https://batch.example.com/v1".into();
    second.group_name = None;
    let created = f.catalog.create_models(&[first, second]).await.unwrap();
    assert_eq!(created[0].group_name.as_deref(), Some("BatchTeam"));
    assert_eq!(created[1].group_name, None);
    f.plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn create_inherits_group_name_and_rejects_intra_batch_and_existing_conflicts() {
    let f = fixture().await;
    let mut grouped = target("model-a");
    grouped.group_name = Some("Team".into());
    let first = f.catalog.create_models(&[grouped]).await.unwrap();
    assert_eq!(first[0].group_name.as_deref(), Some("Team"));

    let mut inherited = target("model-b");
    inherited.group_name = None;
    let second = f.catalog.create_models(&[inherited]).await.unwrap();
    assert_eq!(second[0].group_name.as_deref(), Some("Team"));

    let mut duplicate = target("model-c");
    duplicate.group_name = None;
    let error = f
        .catalog
        .create_models(&[duplicate.clone(), duplicate])
        .await
        .unwrap_err();
    assert_conflict(error);
    assert_eq!(f.store.models().await.unwrap().len(), 2);

    let mut existing = target("model-a");
    existing.group_name = None;
    assert_conflict(f.catalog.create_models(&[existing]).await.unwrap_err());
    f.plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn full_plugin_inventory_collision_applies_to_create_update_and_duplicate_even_when_disabled()
{
    let (f, plugin_id) = plugin_collision_fixture().await;
    let existing = f.catalog.create_models(&[target("model-a")]).await.unwrap();
    let existing_hash = existing[0].model_hash.clone();
    assert_conflict(
        f.catalog
            .create_models(&[collision_builtin_target()])
            .await
            .unwrap_err(),
    );
    assert_conflict(
        f.catalog
            .update_models(&[update_item(&existing_hash, collision_builtin_target())])
            .await
            .unwrap_err(),
    );
    assert_conflict(
        f.catalog
            .duplicate_model(&existing_hash, &collision_builtin_target())
            .await
            .unwrap_err(),
    );
    assert_eq!(f.store.models().await.unwrap().len(), 1);
    f.store
        .set_disabled_plugin_models(&disabled_set(&plugin_id))
        .await
        .unwrap();
    f.plugins
        .set_plugin_model_override_for_test(&plugin_id, collision_plugin_override())
        .await
        .unwrap();
    assert_conflict(
        f.catalog
            .create_models(&[collision_builtin_target()])
            .await
            .unwrap_err(),
    );
    assert_eq!(f.store.models().await.unwrap().len(), 1);
    f.plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn unready_runtime_with_warmed_cache_rejects_plugin_inventory_collision() {
    let f = fixture().await;
    f.plugins.set_runtime_ready_for_test(false);
    let descriptor = f
        .plugins
        .seed_catalog_model_for_test(
            "dev.collision",
            "provider",
            "upstream-collision-6210",
            "Collision Plugin Model",
        )
        .await
        .unwrap();
    assert_eq!(descriptor.id, "18c59e");
    assert_conflict(
        f.catalog
            .create_models(&[collision_builtin_target()])
            .await
            .unwrap_err(),
    );
    assert!(f.store.models().await.unwrap().is_empty());
    f.plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn runtime_readiness_transition_during_save_keeps_plugin_inventory() {
    let f = fixture().await;
    let descriptor = f
        .plugins
        .seed_catalog_model_for_test(
            "dev.collision",
            "provider",
            "upstream-collision-6210",
            "Collision Plugin Model",
        )
        .await
        .unwrap();
    assert_eq!(descriptor.id, "18c59e");
    f.plugins.set_runtime_ready_for_test(false);
    let store_write = f.store.lock_writes().await;
    let catalog = f.catalog.clone();
    let save =
        tokio::spawn(async move { catalog.create_models(&[collision_builtin_target()]).await });
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if f.plugins.model_gate_held_for_test() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("save must hold the plugin gate while waiting on the store write lock");
    f.plugins.set_runtime_ready_for_test(true);
    drop(store_write);
    let error = save.await.unwrap().unwrap_err();
    assert_conflict(error);
    assert!(f.store.models().await.unwrap().is_empty());
    f.plugins.shutdown().await.unwrap();
}

async fn cold_unready_catalog() -> (tempfile::TempDir, Store, PluginRegistry, ModelCatalog) {
    let root = tempfile::tempdir().unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        root.path().join("cold-inventory.db").display()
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

#[tokio::test]
async fn cold_unready_empty_plugin_inventory_allows_builtin_create_update_and_duplicate() {
    let (_root, store, plugins, catalog) = cold_unready_catalog().await;
    let created = catalog
        .create_models(&[target("cold-model-a")])
        .await
        .unwrap();
    let hash = created[0].model_hash.clone();
    let mut changed = preserve_target("cold-model-a");
    changed.display_name = "Renamed".into();
    let updated = catalog
        .update_models(&[update_item(&hash, changed)])
        .await
        .unwrap();
    let duplicate = catalog
        .duplicate_model(&updated[0].model_hash, &preserve_target("cold-model-b"))
        .await
        .unwrap();
    assert_ne!(duplicate.model_hash, updated[0].model_hash);
    assert_eq!(store.models().await.unwrap().len(), 2);
    plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn cold_unready_persisted_plugin_models_fail_closed_for_builtin_saves() {
    let (root, store, plugins, catalog) = cold_unready_catalog().await;
    let created = catalog
        .create_models(&[target("cold-model-a")])
        .await
        .unwrap();
    let hash = created[0].model_hash.clone();
    let persisted = root.path().join("plugins/data/dev.persisted");
    std::fs::create_dir_all(&persisted).unwrap();
    std::fs::write(
        persisted.join("models-provider.json"),
        r#"[{"id":"persisted","display_name":"Persisted"}]"#,
    )
    .unwrap();
    let mut changed = preserve_target("cold-model-a");
    changed.display_name = "Renamed".into();
    for error in [
        catalog
            .create_models(&[target("cold-model-b")])
            .await
            .unwrap_err(),
        catalog
            .update_models(&[update_item(&hash, changed)])
            .await
            .unwrap_err(),
        catalog
            .duplicate_model(&hash, &preserve_target("cold-copy"))
            .await
            .unwrap_err(),
    ] {
        assert!(
            matches!(&error, Error::Config(message) if message.contains("warmed")),
            "{error}"
        );
    }
    assert_eq!(store.models().await.unwrap().len(), 1);
    plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn create_batch_rolls_back_all_rows_when_an_insert_trigger_fails() {
    let f = fixture().await;
    sqlx::query("CREATE TRIGGER reject_second_insert BEFORE INSERT ON model_configs WHEN NEW.model_id = 'model-b' BEGIN SELECT RAISE(ABORT, 'second insert failed'); END")
        .execute(f.store.pool())
        .await
        .unwrap();
    let error = f
        .catalog
        .create_models(&[target("model-a"), target("model-b")])
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("second insert failed"),
        "{error}"
    );
    assert!(f.store.models().await.unwrap().is_empty());
    f.plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn update_batch_rolls_back_earlier_rows_when_a_later_row_update_fails() {
    let f = fixture().await;
    let created = f
        .catalog
        .create_models(&[target("model-a"), target("model-b")])
        .await
        .unwrap();
    let first_hash = created[0].model_hash.clone();
    let second_hash = created[1].model_hash.clone();
    let before = snapshot(&f.store).await;
    sqlx::query("CREATE TRIGGER reject_second_update BEFORE UPDATE ON model_configs WHEN OLD.model_id = 'model-b' BEGIN SELECT RAISE(ABORT, 'second model update failed'); END")
        .execute(f.store.pool())
        .await
        .unwrap();
    let mut first = preserve_target("model-a");
    first.display_name = "Renamed A".into();
    let mut second = preserve_target("model-b");
    second.display_name = "Renamed B".into();
    let error = f
        .catalog
        .update_models(&[
            update_item(&first_hash, first),
            update_item(&second_hash, second),
        ])
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("second model update failed"),
        "{error}"
    );
    assert_eq!(snapshot(&f.store).await, before);
    f.plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn update_rolls_back_commit_and_calls_when_corrupt_commit_row_blocks_identity_change() {
    let f = fixture().await;
    let created = f.catalog.create_models(&[target("model-a")]).await.unwrap();
    let hash = created[0].model_hash.clone();
    add_linked_call(&f.store, &hash, "linked-call").await;
    sqlx::query(
        "INSERT OR REPLACE INTO service_settings(setting_key, value_json) VALUES ('commit_settings', 'not json')",
    )
    .execute(f.store.pool())
    .await
    .unwrap();
    let before = snapshot(&f.store).await;
    let mut changed = preserve_target("model-b");
    changed.base_url = "https://api.example.com/v1".into();
    let error = f
        .catalog
        .update_models(&[update_item(&hash, changed)])
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("invalid commit_settings"),
        "{error}"
    );
    assert_eq!(snapshot(&f.store).await, before);
    f.plugins.shutdown().await.unwrap();
}
