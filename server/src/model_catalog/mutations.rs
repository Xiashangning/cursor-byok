//! Gated built-in model saves: create, unified batch update, duplicate, delete, and reorder.
use std::collections::{HashMap, HashSet};

use sqlx::{Sqlite, Transaction};

use crate::{
    model::{
        provider_host, resolve_commit_model, resolve_discovery_credentials, resolve_model_target,
        HeaderTarget, HeaderTargetMap, ModelBatchUpdateItem, ModelConfig, ModelConfigInput,
        ModelDirectory, ModelTargetInput, PluginModelDescriptor, SecretOperation,
    },
    store::{
        delete_model_tx, insert_model_tx, load_model_tx, load_models_tx, now_ms, reorder_models_tx,
        update_model_tx, CommitMode, CommitSettings, Store,
    },
    Error, Result,
};

use super::ModelCatalog;

#[derive(Debug)]
pub(crate) struct DiscoveryCredentials {
    pub(crate) api_key: String,
    pub(crate) custom_headers: serde_json::Value,
}

impl ModelCatalog {
    /// Batch create: warm plugin entries, take the shared model gate and store
    /// write lock, then validate and insert the whole batch in one transaction.
    pub async fn create_models(&self, inputs: &[ModelTargetInput]) -> Result<Vec<ModelConfig>> {
        if inputs.is_empty() {
            return Err(Error::ModelValidation(
                "at least one model is required".into(),
            ));
        }
        let (_gate, plugin_inventory) = self.plugins.lock_model_inventory().await?;
        create_models_with_inventory(&self.store, &plugin_inventory, inputs).await
    }

    /// Unified single/group update: every item carries a complete target input.
    /// Any stale hash (404), validation error (400), or conflict (409) rejects
    /// the whole batch without partial writes.
    pub async fn update_models(&self, items: &[ModelBatchUpdateItem]) -> Result<Vec<ModelConfig>> {
        if items.is_empty() {
            return Err(Error::ModelValidation(
                "at least one model update is required".into(),
            ));
        }
        let (_gate, plugin_inventory) = self.plugins.lock_model_inventory().await?;
        update_models_with_inventory(&self.store, &plugin_inventory, items).await
    }

    /// Atomic duplicate save: reads the source and inserts the target under one
    /// gate and one transaction. The source is never mutated and no generated
    /// model ID is created.
    pub async fn duplicate_model(
        &self,
        source_hash: &str,
        input: &ModelTargetInput,
    ) -> Result<ModelConfig> {
        let (_gate, plugin_inventory) = self.plugins.lock_model_inventory().await?;
        duplicate_model_with_inventory(&self.store, &plugin_inventory, source_hash, input).await
    }

    /// Delete one built-in model under the shared model gate and store write
    /// lock. No plugin inventory warm is needed; the gate still serializes the
    /// delete with inventory-affecting plugin mutations and built-in saves.
    pub async fn delete_model(&self, hash: &str) -> Result<()> {
        let _gate = self.plugins.lock_model_writes().await;
        delete_model(&self.store, hash).await
    }

    /// Reorder the complete built-in set under the shared model gate and store
    /// write lock, returning the stored rows in requested order.
    pub async fn reorder_models(&self, model_hashes: &[String]) -> Result<Vec<ModelConfig>> {
        let _gate = self.plugins.lock_model_writes().await;
        reorder_models(&self.store, model_hashes).await
    }

    /// Commit destination save. Direct/prompt saves take the shared gate then
    /// `Store::writes`; Custom resolution uses the warmed cached configured and
    /// enabled plugin snapshot plus current built-in rows under the same gate
    /// and write lock, so snapshot, validation, and persistence are one
    /// serialized sequence with built-in identity/delete and plugin directory
    /// changes.
    pub async fn set_commit_settings(&self, settings: CommitSettings) -> Result<CommitSettings> {
        match settings.mode {
            CommitMode::Custom => {
                let (_gate, plugin_models) = self.plugins.lock_configured_models().await?;
                self.write_commit_settings(settings, &plugin_models).await
            }
            CommitMode::Direct => {
                let _gate = self.plugins.lock_model_writes().await;
                self.write_commit_settings(settings, &[]).await
            }
        }
    }

    async fn write_commit_settings(
        &self,
        settings: CommitSettings,
        plugin_models: &[PluginModelDescriptor],
    ) -> Result<CommitSettings> {
        let _store_write = self.store.lock_writes().await;
        let settings = match settings.mode {
            CommitMode::Direct => settings,
            CommitMode::Custom => {
                let models = self.store.models().await?;
                let directory = ModelDirectory::new(&models, plugin_models)?;
                let selection = resolve_commit_model(&directory, &settings.model_id)?;
                CommitSettings {
                    mode: settings.mode,
                    model_id: selection.id().to_owned(),
                    parameters: selection.parameters().clone(),
                    prompt: settings.prompt,
                    prompt_locale: settings.prompt_locale,
                }
            }
        };
        self.store.write_commit_settings(settings).await
    }

    /// Resolves discovery's explicit credential operations. The source model is
    /// read under the shared gate; resolution and any network request happen
    /// after the gate is released.
    pub(crate) async fn resolve_discovery_credentials(
        &self,
        model_hash: Option<&str>,
        base_url: &str,
        api_key: &SecretOperation,
        custom_headers_enabled: bool,
        custom_headers: &HeaderTargetMap,
    ) -> Result<DiscoveryCredentials> {
        if matches!(api_key, SecretOperation::Clear) {
            return Err(Error::ModelValidation(
                "model discovery cannot clear the API key".into(),
            ));
        }
        let needs_source = matches!(api_key, SecretOperation::Preserve)
            || (custom_headers_enabled
                && custom_headers
                    .values()
                    .any(|target| matches!(target, HeaderTarget::Preserve(_))));
        let source = if needs_source {
            let model_hash = model_hash
                .map(str::trim)
                .filter(|hash| !hash.is_empty())
                .ok_or_else(|| {
                    Error::ModelValidation(
                        "preserving model discovery credentials requires the source model hash"
                            .into(),
                    )
                })?;
            let _gate = self.plugins.lock_model_writes().await;
            Some(
                self.store
                    .model(model_hash)
                    .await?
                    .ok_or_else(|| Error::ModelNotFound(format!("model {model_hash}")))?,
            )
        } else {
            None
        };
        let (api_key, custom_headers) = resolve_discovery_credentials(
            base_url,
            api_key,
            custom_headers_enabled,
            custom_headers,
            source.as_ref(),
        )?;
        Ok(DiscoveryCredentials {
            api_key,
            custom_headers,
        })
    }
}

async fn delete_model(store: &Store, hash: &str) -> Result<()> {
    let _store_write = store.lock_writes().await;
    let mut transaction = store.pool().begin().await?;
    delete_model_tx(&mut transaction, hash).await?;
    transaction.commit().await?;
    Ok(())
}

async fn reorder_models(store: &Store, model_hashes: &[String]) -> Result<Vec<ModelConfig>> {
    let _store_write = store.lock_writes().await;
    let mut transaction = store.pool().begin().await?;
    let current = load_models_tx(&mut transaction).await?;
    let current_hashes = current
        .iter()
        .map(|model| model.model_hash.as_str())
        .collect::<HashSet<_>>();
    let requested_hashes = model_hashes
        .iter()
        .map(String::as_str)
        .collect::<HashSet<_>>();
    if model_hashes.len() != current.len()
        || requested_hashes.len() != current.len()
        || requested_hashes != current_hashes
    {
        return Err(Error::ModelConflict(
            "model configuration changed; refresh and try sorting again".into(),
        ));
    }
    reorder_models_tx(&mut transaction, model_hashes, now_ms()).await?;
    let saved = load_models_tx(&mut transaction).await?;
    transaction.commit().await?;
    Ok(saved)
}

pub(crate) async fn create_models_with_inventory(
    store: &Store,
    plugin_inventory: &[PluginModelDescriptor],
    inputs: &[ModelTargetInput],
) -> Result<Vec<ModelConfig>> {
    if inputs.is_empty() {
        return Err(Error::ModelValidation(
            "at least one model is required".into(),
        ));
    }
    let _store_write = store.lock_writes().await;
    let mut transaction = store.pool().begin().await?;
    let existing = load_models_tx(&mut transaction).await?;
    let directory = ModelDirectory::new(&existing, plugin_inventory)
        .map_err(|error| Error::ModelConflict(error.to_string()))?;
    let mut planned = Vec::with_capacity(inputs.len());
    let mut targets = HashSet::with_capacity(inputs.len());
    for input in inputs {
        let normalized = resolve_model_target(input, None)?;
        let normalized = inherit_group_name(normalized, &existing);
        let hash = ModelDirectory::builtin_model_id(&normalized)?;
        if !targets.insert(hash.clone()) || directory.contains(&hash) {
            return Err(conflict(&hash));
        }
        planned.push((hash, normalized));
    }
    let now = now_ms();
    for (hash, normalized) in &planned {
        insert_model_tx(&mut transaction, hash, normalized, now).await?;
    }
    let saved = saved_models(&mut transaction, planned.iter().map(|(hash, _)| hash)).await?;
    transaction.commit().await?;
    Ok(saved)
}

pub(crate) async fn update_models_with_inventory(
    store: &Store,
    plugin_inventory: &[PluginModelDescriptor],
    items: &[ModelBatchUpdateItem],
) -> Result<Vec<ModelConfig>> {
    if items.is_empty() {
        return Err(Error::ModelValidation(
            "at least one model update is required".into(),
        ));
    }
    let _store_write = store.lock_writes().await;
    let mut transaction = store.pool().begin().await?;
    let existing = load_models_tx(&mut transaction).await?;
    let directory = ModelDirectory::new(&existing, plugin_inventory)
        .map_err(|error| Error::ModelConflict(error.to_string()))?;

    let mut current_hashes = HashSet::with_capacity(items.len());
    let mut next_hashes = HashSet::with_capacity(items.len());
    let mut planned = Vec::with_capacity(items.len());
    for item in items {
        if !current_hashes.insert(item.current_hash.as_str()) {
            return Err(Error::ModelConflict(format!(
                "model '{}' appears more than once in the update batch",
                item.current_hash
            )));
        }
        let current = existing
            .iter()
            .find(|model| model.model_hash == item.current_hash)
            .ok_or_else(|| Error::ModelNotFound(format!("model {}", item.current_hash)))?;
        let normalized = resolve_model_target(&item.input, Some(current))?;
        let next_hash = ModelDirectory::builtin_model_id(&normalized)?;
        if next_hash != current.model_hash && directory.contains(&next_hash) {
            return Err(conflict(&next_hash));
        }
        if !next_hashes.insert(next_hash.clone()) {
            return Err(conflict(&next_hash));
        }
        planned.push((current.model_hash.clone(), next_hash, normalized));
    }

    let now = now_ms();
    for (current_hash, next_hash, normalized) in &planned {
        update_model_tx(&mut transaction, current_hash, next_hash, normalized, now).await?;
    }
    let saved = saved_models(
        &mut transaction,
        planned.iter().map(|(_, next_hash, _)| next_hash),
    )
    .await?;
    transaction.commit().await?;
    Ok(saved)
}

async fn duplicate_model_with_inventory(
    store: &Store,
    plugin_inventory: &[PluginModelDescriptor],
    source_hash: &str,
    input: &ModelTargetInput,
) -> Result<ModelConfig> {
    let _store_write = store.lock_writes().await;
    let mut transaction = store.pool().begin().await?;
    let existing = load_models_tx(&mut transaction).await?;
    let source = existing
        .iter()
        .find(|model| model.model_hash == source_hash)
        .ok_or_else(|| Error::ModelNotFound(format!("model {source_hash}")))?;
    let directory = ModelDirectory::new(&existing, plugin_inventory)
        .map_err(|error| Error::ModelConflict(error.to_string()))?;
    let normalized = resolve_model_target(input, Some(source))?;
    let normalized = inherit_group_name(normalized, &existing);
    let hash = ModelDirectory::builtin_model_id(&normalized)?;
    if directory.contains(&hash) {
        return Err(conflict(&hash));
    }
    let now = now_ms();
    insert_model_tx(&mut transaction, &hash, &normalized, now).await?;
    let saved = load_model_tx(&mut transaction, &hash)
        .await?
        .ok_or_else(|| Error::Store("inserted duplicate target is missing".into()))?;
    transaction.commit().await?;
    Ok(saved)
}

fn conflict(hash: &str) -> Error {
    Error::ModelConflict(format!("model ID conflict: '{hash}' is already configured"))
}

async fn saved_models<'a>(
    transaction: &mut Transaction<'_, Sqlite>,
    hashes: impl Iterator<Item = &'a String>,
) -> Result<Vec<ModelConfig>> {
    let saved = load_models_tx(transaction).await?;
    let mut by_hash = saved
        .into_iter()
        .map(|model| (model.model_hash.clone(), model))
        .collect::<HashMap<_, _>>();
    hashes
        .map(|hash| {
            by_hash
                .remove(hash.as_str())
                .ok_or_else(|| Error::Store(format!("saved model '{hash}' is missing")))
        })
        .collect()
}

/// New models join their provider group by request host: an omitted group name
/// defaults to the name already configured on that host. Explicit names win.
fn inherit_group_name(input: ModelConfigInput, existing: &[ModelConfig]) -> ModelConfigInput {
    if input.group_name.is_some() {
        return input;
    }
    let host = provider_host(&input.base_url);
    let group_name = existing
        .iter()
        .filter(|model| provider_host(&model.base_url) == host)
        .find_map(|model| model.group_name.clone());
    ModelConfigInput {
        group_name,
        ..input
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    use super::*;
    use crate::model::{HeaderTarget, HeaderTargetMap, SecretOperation};

    pub fn target_input(input: &ModelConfigInput) -> ModelTargetInput {
        let custom_headers = input
            .custom_headers
            .as_object()
            .map(|headers| {
                headers
                    .iter()
                    .filter_map(|(name, value)| {
                        value
                            .as_str()
                            .map(|value| (name.clone(), HeaderTarget::Literal(value.to_owned())))
                    })
                    .collect::<HeaderTargetMap>()
            })
            .unwrap_or_default();
        ModelTargetInput {
            sort_order: input.sort_order,
            display_name: input.display_name.clone(),
            group_name: input.group_name.clone(),
            base_url: input.base_url.clone(),
            use_full_url: input.use_full_url,
            api_key: SecretOperation::Replace {
                value: input.api_key.clone(),
            },
            tooltip_data: input.tooltip_data.clone(),
            model_id: input.model_id.clone(),
            fast_model_id: input.fast_model_id.clone(),
            default_context: input.default_context.clone(),
            default_effort: input.default_effort.clone(),
            effort_options: input.effort_options.clone(),
            context_options: input.context_options.clone(),
            openai_endpoint: input.openai_endpoint.clone(),
            openai_extra_params_enabled: input.openai_extra_params_enabled,
            openai_extra_params: input.openai_extra_params.clone(),
            custom_headers_enabled: input.custom_headers_enabled,
            custom_headers,
            context_window_tokens: input.context_window_tokens,
            max_completion_tokens: input.max_completion_tokens,
            supports_images: input.supports_images,
        }
    }

    pub async fn create_models(
        store: &Store,
        inputs: &[ModelConfigInput],
    ) -> Result<Vec<ModelConfig>> {
        let targets = inputs.iter().map(target_input).collect::<Vec<_>>();
        create_models_with_inventory(store, &[], &targets).await
    }

    pub async fn create_model(store: &Store, input: &ModelConfigInput) -> Result<ModelConfig> {
        let mut created = create_models(store, std::slice::from_ref(input)).await?;
        Ok(created.remove(0))
    }

    pub async fn update_model(
        store: &Store,
        current_hash: &str,
        input: &ModelConfigInput,
    ) -> Result<ModelConfig> {
        let item = ModelBatchUpdateItem {
            current_hash: current_hash.to_owned(),
            input: target_input(input),
        };
        let mut saved = update_models_with_inventory(store, &[], &[item]).await?;
        Ok(saved.remove(0))
    }

    pub async fn delete_model(store: &Store, hash: &str) -> Result<()> {
        super::delete_model(store, hash).await
    }

    /// Fixture-only caller-locked persistence helper for tests that seed or
    /// assert isolated Commit rows without a plugin registry.
    pub async fn write_commit_settings(
        store: &Store,
        settings: crate::store::CommitSettings,
    ) -> Result<crate::store::CommitSettings> {
        let _write = store.lock_writes().await;
        store.write_commit_settings(settings).await
    }
}
