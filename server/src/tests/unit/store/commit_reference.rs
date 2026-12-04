//! Commit destination references and plugin settings concurrency.
//!
//! These cases pin the commit/plugin boundary the plugin-level test cannot reach without
//! running a Deno worker: a saved `custom` reference is maintained inside the
//! model mutation transaction, an unavailable identity is refused instead of
//! being redirected, and concurrent settings writes do not lose each other.
use super::*;
use crate::Error;
use crate::{
    model::{ModelConfigInput, ModelDirectory},
    plugin::PluginModelDescriptor,
};

const UPSTREAM: &str = "org/same";

fn descriptor(provider: &str) -> PluginModelDescriptor {
    PluginModelDescriptor {
        id: ModelDirectory::plugin_model_id("dev.b42", provider, UPSTREAM),
        plugin_id: "dev.b42".into(),
        plugin_name: "Fixture Plugin".into(),
        provider_id: provider.into(),
        model_id: UPSTREAM.into(),
        display_name: "Same model".into(),
        provider_type: "test".into(),
        // Always true on a descriptor; availability is the directory's job.
        enabled: true,
        effort_options: vec!["low".into()],
        context_options: vec!["200k".into()],
        ..Default::default()
    }
}

fn builtin_input() -> ModelConfigInput {
    serde_json::from_value(serde_json::json!({
        "display_name": "Commit model",
        "type": "openai",
        "base_url": "https://commit.example/v1/chat/completions",
        "api_key": "commit-key",
        "tooltip_data": "Commit model",
        "model_id": "org/commit",
    }))
    .unwrap()
}

async fn select_custom(store: &Store, model_id: &str) {
    let saved = store
        .set_commit_settings(CommitSettings {
            mode: CommitMode::Custom,
            model_id: model_id.into(),
            prompt: "keep".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(saved.mode, CommitMode::Custom);
    assert_eq!(saved.model_id, model_id);
}

/// A disabled or no-longer-configured plugin model keeps its saved reference and
/// is refused. The sibling provider stays selectable, so the refusal cannot be
/// explained by a global fallback.
#[tokio::test]
async fn unavailable_plugin_selection_stays_saved_and_is_refused_without_fallback() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let first = descriptor("first");
    let second = descriptor("second");
    let configured = ModelDirectory::new(&[], &[first.clone(), second.clone()]).unwrap();
    for id in [first.id.as_str(), second.id.as_str()] {
        assert_eq!(resolve_commit_model(&configured, id).unwrap().id(), id);
    }
    select_custom(&store, &first.id).await;

    // `configured_models()` drops the disabled model before the directory exists.
    let after_disable = ModelDirectory::new(&[], std::slice::from_ref(&second)).unwrap();
    let error = resolve_commit_model(&after_disable, &first.id).unwrap_err();
    assert!(
        error.to_string().contains("not configured or is disabled"),
        "{error}"
    );
    let persisted = store.commit_settings().await.unwrap();
    assert_eq!(persisted.mode, CommitMode::Custom);
    assert_eq!(persisted.model_id, first.id);
    assert_eq!(persisted.prompt, "keep");
    assert_eq!(
        resolve_commit_model(&after_disable, &second.id)
            .unwrap()
            .id(),
        second.id
    );
    assert_ne!(store.commit_settings().await.unwrap().model_id, second.id);
}

/// A built-in identity change rewrites the saved reference in the same
/// transaction. Clearing the upstream model name turns the row into a draft:
/// the reference follows the new identity, and resolution then refuses it
/// instead of silently routing to another model or to direct.
#[tokio::test]
async fn builtin_identity_change_tracks_reference_and_refuses_becoming_a_draft() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let model = store.create_model(&builtin_input()).await.unwrap();
    select_custom(&store, &model.model_hash).await;

    // Identity change through the API key.
    let mut changed = model.clone().into_input();
    changed.api_key = "replacement-key".into();
    let renamed = store
        .update_model(&model.model_hash, &changed)
        .await
        .unwrap();
    assert_ne!(renamed.model_hash, model.model_hash);
    let settings = store.commit_settings().await.unwrap();
    assert_eq!(settings.mode, CommitMode::Custom);
    assert_eq!(settings.model_id, renamed.model_hash);
    assert_eq!(settings.prompt, "keep");
    let models = store.models().await.unwrap();
    let directory = ModelDirectory::new(&models, &[]).unwrap();
    assert_eq!(
        resolve_commit_model(&directory, &settings.model_id)
            .unwrap()
            .id(),
        renamed.model_hash
    );

    // Clearing the upstream model name makes the row a draft, which cannot
    // execute. The saved reference follows the identity and is then refused.
    let mut draft = renamed.clone().into_input();
    draft.model_id.clear();
    let draft = store
        .update_model(&renamed.model_hash, &draft)
        .await
        .unwrap();
    assert_ne!(draft.model_hash, renamed.model_hash);
    let settings = store.commit_settings().await.unwrap();
    assert_eq!(settings.mode, CommitMode::Custom);
    assert_eq!(settings.model_id, draft.model_hash);
    let models = store.models().await.unwrap();
    let directory = ModelDirectory::new(&models, &[]).unwrap();
    let error = resolve_commit_model(&directory, &settings.model_id).unwrap_err();
    assert!(error.to_string().contains("draft"), "{error}");
    assert_eq!(store.commit_settings().await.unwrap(), settings);
}

/// `direct` is the only destination without a model: a stale `model_id` and
/// parameters are dropped on save, so a removed model cannot linger as an
/// implicit destination.
#[tokio::test]
async fn direct_clears_the_model_reference_and_parameters() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let saved = store
        .set_commit_settings(CommitSettings {
            mode: CommitMode::Direct,
            model_id: "07929241".into(),
            parameters: crate::model::SelectionParameters {
                context: Some("1m".into()),
                ..Default::default()
            },
            prompt: "keep".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(saved.mode, CommitMode::Direct);
    assert!(saved.model_id.is_empty());
    assert_eq!(saved.parameters, Default::default());
    assert_eq!(saved.prompt, "keep");
    assert_eq!(store.commit_settings().await.unwrap(), saved);
}

/// An unreadable `commit_settings` row must abort model identity maintenance
/// instead of leaving a renamed model with a stale reference.
#[tokio::test]
async fn corrupt_commit_row_blocks_identity_maintenance_without_partial_writes() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let model = store.create_model(&builtin_input()).await.unwrap();
    select_custom(&store, &model.model_hash).await;
    // Construct corrupt external state: the row can no longer be read, so it
    // cannot be rewritten consistently.
    Store::write_setting(store.pool(), COMMIT_SETTINGS_KEY, "not json")
        .await
        .unwrap();
    let error = store.commit_settings().await.unwrap_err();
    assert!(matches!(error, Error::Json(_)), "{error}");

    let mut changed = model.clone().into_input();
    changed.api_key = "replacement-key".into();
    let error = store
        .update_model(&model.model_hash, &changed)
        .await
        .unwrap_err();

    assert!(
        error.to_string().contains("invalid commit_settings"),
        "{error}"
    );
    assert_eq!(
        store
            .model(&model.model_hash)
            .await
            .unwrap()
            .map(|saved| saved.api_key),
        Some("commit-key".into())
    );
    assert_eq!(
        store
            .read_setting(COMMIT_SETTINGS_KEY)
            .await
            .unwrap()
            .as_deref(),
        Some("not json")
    );
    assert_eq!(store.models().await.unwrap().len(), 1);
}

/// Two per-model overrides are read-modify-write cycles over one JSON map:
/// without the store write lock the second save reads the map from before the
/// first write and drops it. Both providers of one plugin must survive, and
/// their keys stay distinct.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_overrides_keep_both_providers_of_one_plugin() {
    let first = descriptor("first");
    let second = descriptor("second");
    assert_ne!(first.id, second.id);
    let override_named = |name: &str| PluginModelOverride {
        display_name: Some(name.into()),
        ..Default::default()
    };
    for _ in 0..20 {
        let store = Store::connect("sqlite::memory:").await.unwrap();
        let store_a = store.clone();
        let store_b = store.clone();
        let id_a = first.id.clone();
        let id_b = second.id.clone();
        let (save_a, save_b) = tokio::join!(
            tokio::spawn(async move {
                store_a
                    .set_plugin_model_override(&id_a, override_named("first"))
                    .await
            }),
            tokio::spawn(async move {
                store_b
                    .set_plugin_model_override(&id_b, override_named("second"))
                    .await
            }),
        );
        save_a.unwrap().unwrap();
        save_b.unwrap().unwrap();

        let overrides = store.plugin_model_overrides().await.unwrap();
        assert_eq!(
            overrides
                .get(&first.id)
                .and_then(|over| over.display_name.as_deref()),
            Some("first"),
            "the first provider's override was lost: {overrides:?}"
        );
        assert_eq!(
            overrides
                .get(&second.id)
                .and_then(|over| over.display_name.as_deref()),
            Some("second"),
            "the second provider's override was lost: {overrides:?}"
        );
    }
}
