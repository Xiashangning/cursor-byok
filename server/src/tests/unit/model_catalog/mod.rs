//! Real-SQLite model_catalog save orchestration tests.
use std::collections::HashSet;

use serde_json::{json, Value};

use crate::{
    model::{HeaderTarget, ModelBatchUpdateItem, ModelTargetInput, SecretOperation},
    model_catalog::ModelCatalog,
    plugin::{PluginRegistry, PluginRuntime},
    store::{CommitMode, CommitPromptLocale, CommitSettings, PluginModelOverride, Store},
    Error,
};

mod commit;
mod concurrency;
mod delete_reorder;
mod mutations;

pub(super) struct CatalogFixture {
    pub(super) _root: tempfile::TempDir,
    pub(super) store: Store,
    pub(super) plugins: PluginRegistry,
    pub(super) catalog: ModelCatalog,
}

pub(super) async fn fixture() -> CatalogFixture {
    let root = tempfile::tempdir().unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        root.path().join("catalog.db").display()
    ))
    .await
    .unwrap();
    let plugins =
        PluginRegistry::catalog_test_registry(store.clone(), root.path().to_path_buf()).unwrap();
    let catalog = ModelCatalog::new(store.clone(), plugins.clone());
    CatalogFixture {
        _root: root,
        store,
        plugins,
        catalog,
    }
}

pub(super) fn target(model_id: &str) -> ModelTargetInput {
    serde_json::from_value(json!({
        "sort_order": 1,
        "display_name": format!("Model {model_id}"),
        "group_name": null,
        "base_url": "https://api.example.com/v1",
        "use_full_url": false,
        "api_key": {"op": "replace", "value": "secret-key"},
        "tooltip_data": "note",
        "model_id": model_id,
        "fast_model_id": "",
        "default_context": null,
        "default_effort": null,
        "effort_options": ["low", "high"],
        "context_options": ["200k", "1m"],
        "openai_endpoint": "/v1/responses",
        "openai_extra_params_enabled": false,
        "openai_extra_params": {},
        "custom_headers_enabled": true,
        "custom_headers": {
            "Authorization": "Bearer secret-header",
            "X-Tenant": "tenant-a"
        },
        "context_window_tokens": null,
        "max_completion_tokens": null,
        "supports_images": false
    }))
    .unwrap()
}

pub(super) fn preserve_target(model_id: &str) -> ModelTargetInput {
    let mut input = target(model_id);
    input.api_key = SecretOperation::Preserve;
    input.custom_headers = [
        (
            "Authorization".into(),
            HeaderTarget::Preserve(crate::model::PreserveHeaderOperation {
                op: crate::model::PreserveHeaderOp::Preserve,
            }),
        ),
        ("X-Tenant".into(), HeaderTarget::Literal("tenant-a".into())),
    ]
    .into_iter()
    .collect();
    input
}

pub(super) fn update_item(current_hash: &str, input: ModelTargetInput) -> ModelBatchUpdateItem {
    ModelBatchUpdateItem {
        current_hash: current_hash.to_owned(),
        input,
    }
}

pub(super) async fn add_linked_call(store: &Store, hash: &str, call_id: &str) {
    sqlx::query(
        "INSERT INTO llm_calls(call_id, invocation_id, conversation_id, provider_call_index,
         model_hash, provider_type, provider_url, request_type, request_url, model_id,
         display_name, status, created_at_ms, message_count, tool_count, detailed)
         VALUES (?, 'invocation', 'conversation', 0, ?, 'openai-chat',
         'https://example.com', 'openai-chat', 'https://example.com', 'upstream',
         'Linked', 'completed', 1234, 1, 0, 0)",
    )
    .bind(call_id)
    .bind(hash)
    .execute(store.pool())
    .await
    .unwrap();
}

pub(super) async fn snapshot(store: &Store) -> Value {
    let commit: Option<String> = sqlx::query_scalar(
        "SELECT value_json FROM service_settings WHERE setting_key = 'commit_settings'",
    )
    .fetch_optional(store.pool())
    .await
    .unwrap();
    json!({
        "models": store.models().await.unwrap(),
        "calls": store.llm_calls(10).await.unwrap(),
        "commit": commit,
    })
}

pub(super) async fn select_commit(store: &Store, hash: &str) {
    crate::model_catalog::test_support::write_commit_settings(
        store,
        CommitSettings {
            mode: CommitMode::Custom,
            model_id: hash.into(),
            parameters: crate::model::SelectionParameters {
                context: Some("1m".into()),
                reasoning: Some("high".into()),
                fast: Some(true),
            },
            prompt: "Keep prompt".into(),
            prompt_locale: CommitPromptLocale::EnUs,
        },
    )
    .await
    .unwrap();
}

pub(super) async fn plugin_collision_fixture() -> (CatalogFixture, String) {
    let root = tempfile::tempdir().unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        root.path().join("plugin-collision.db").display()
    ))
    .await
    .unwrap();
    let plugins =
        PluginRegistry::catalog_test_registry(store.clone(), root.path().to_path_buf()).unwrap();
    let descriptor = plugins
        .seed_catalog_model_for_test(
            "dev.collision",
            "provider",
            "upstream-collision-6210",
            "Collision Plugin Model",
        )
        .await
        .unwrap();
    // Deterministic fixed collision pair: built-in input below hashes to the
    // same 6-hex ID as the real plugin registry descriptor.
    assert_eq!(descriptor.id, "18c59e");
    let catalog = ModelCatalog::new(store.clone(), plugins.clone());
    (
        CatalogFixture {
            _root: root,
            store,
            plugins,
            catalog,
        },
        descriptor.id,
    )
}

pub(super) fn collision_builtin_target() -> ModelTargetInput {
    let mut input = target("builtin-collision-2433");
    input.base_url = "https://example.com/v1/responses".into();
    input.use_full_url = true;
    input.api_key = SecretOperation::Replace {
        value: "secret".into(),
    };
    input
}

pub(super) fn collision_plugin_override() -> PluginModelOverride {
    PluginModelOverride {
        display_name: Some("Requested".into()),
        ..Default::default()
    }
}

pub(super) fn disabled_set(id: &str) -> HashSet<String> {
    HashSet::from([id.to_owned()])
}

pub(super) fn assert_validation(error: Error) {
    assert!(
        matches!(error, Error::ModelValidation(_)),
        "expected validation error, got {error}"
    );
}

pub(super) fn assert_not_found(error: Error) {
    assert!(
        matches!(error, Error::ModelNotFound(_)),
        "expected not-found error, got {error}"
    );
}

pub(super) fn assert_conflict(error: Error) {
    assert!(
        matches!(error, Error::ModelConflict(_)),
        "expected conflict error, got {error}"
    );
}

#[test]
fn editor_defaults_are_flat_openai_only_constants() {
    let defaults = serde_json::to_value(crate::model_catalog::editor_defaults()).unwrap();
    assert_eq!(defaults["openai_endpoint"], "/v1/responses");
    assert_eq!(
        defaults["custom_headers"],
        json!({
            "User-Agent": "codex_cli_rs/0.172.0 (external, cli)",
            "originator": "codex_cli_rs"
        })
    );
    assert!(defaults.get("api_key").is_none());
    assert!(defaults.get("display_name").is_none());
    assert!(defaults.get("type").is_none());
    assert!(defaults.get("model_type").is_none());
}
