//! Orchestrates plugin capabilities: resources, model catalogs, and invocation.
use std::{
    collections::{HashMap, HashSet},
    io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex as StdMutex, OnceLock,
    },
    time::Duration,
};

use async_stream::try_stream;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex, RwLock};
use tokio_util::sync::CancellationToken;

use super::{
    catalog::{PluginCatalog, PluginEntry},
    data::PluginDataStore,
    descriptor::{
        ModelNote, PluginDescriptor, PluginProviderDescriptor, PluginResourceDescriptor,
        PluginResourceView, ProviderDefinition, ResourceActionResponse, ResourceActionResult,
        ResourceDefinition, ResourcePresentation, OAUTH2_AUTHORIZATION_CODE_ADD_METHOD,
        OAUTH2_BROWSER_ADD_METHOD,
    },
    oauth_callback::{self, CallbackHandle, CallbackOutcome, CallbackRequest},
    quota,
    runtime::PluginRuntime,
    selection,
    state::{now_ms, PluginStateStore, ResourceDraft, ResourcePatch, ResourceRecord, StoredModel},
    wire,
    worker::{PluginWorker, WorkerStreamItem},
};
use crate::{
    config,
    model::{ModelDirectory, ModelInvocation, PluginModelDescriptor},
    provider::ProviderStream,
    provider::{CallRecorder, ModelEvent},
    store::{PluginModelOverride, Store},
    Error, Result,
};

const OAUTH_SLOW_DOWN_STEP_MS: i64 = 5_000;
const MAX_IMPORT_DRAFTS: usize = 256;
/// 插件资源额度的后台刷新周期。
const QUOTA_REFRESH_INTERVAL: Duration = Duration::from_secs(60);

/// The single App registry owned by the process endpoint
/// (`app::shutdown_process`). `serve_on` may be aborted while it is stopping
/// workers; the endpoint resumes stop-all from this same table before it
/// awaits final reaps. The id identifies the instance that registered it, so
/// clearing a normal `serve_on` completion cannot remove a newer owner.
static PROCESS_OWNER: OnceLock<StdMutex<Option<ProcessOwner>>> = OnceLock::new();
static NEXT_PROCESS_OWNER: AtomicU64 = AtomicU64::new(1);

struct ProcessOwner {
    id: u64,
    registry: PluginRegistry,
}

fn process_owner_slot() -> &'static StdMutex<Option<ProcessOwner>> {
    PROCESS_OWNER.get_or_init(|| StdMutex::new(None))
}

#[cfg(test)]
static FAIL_NEXT_SHUTDOWN: AtomicBool = AtomicBool::new(false);

#[cfg(test)]
static PANIC_NEXT_SHUTDOWN: AtomicBool = AtomicBool::new(false);

#[derive(Clone)]
pub struct PluginRegistry {
    inner: Arc<RegistryInner>,
}

struct RegistryInner {
    store: Store,
    runtime: PluginRuntime,
    catalog: PluginCatalog,
    state: PluginStateStore,
    entries: RwLock<Option<Vec<PluginEntry>>>,
    workers: Mutex<HashMap<String, Arc<PluginWorker>>>,
    /// 进程级 stop-all 是否已开始。与 `workers` 在同一把锁内切换,只用于
    /// 关闭 Worker 准入;它不是第二份 Worker 表。
    stopped: AtomicBool,
    /// Stop failures already observed by a shutdown that has not returned
    /// them yet. Keeping them on the registry (not a local vector) means a
    /// cancelled stop-all leaves the error for the next complete owner.
    shutdown_errors: StdMutex<Vec<(String, Error)>>,
    oauth_sessions: Mutex<HashMap<String, OAuthSession>>,
    /// Cursor 模型目录消费的额度块,key 为 `{plugin_id}/{resource_type}`。
    quota_summaries: RwLock<HashMap<String, String>>,
    /// 插件模型的动态备注(限免、额度消耗倍率等),key 为 `{plugin_id}/{provider_id}`,
    /// 值为模型 ID → 备注文本;与额度摘要同一轮 60s 刷新。
    model_notes: RwLock<HashMap<String, HashMap<String, String>>>,
    lifecycles: Mutex<HashMap<String, Arc<RwLock<()>>>>,
    resource_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    model_writes: Mutex<()>,
    rr_counter: std::sync::atomic::AtomicUsize,
}

struct OAuthSession {
    plugin_id: String,
    resource_type: String,
    method_id: String,
    session: serde_json::Value,
    expires_at_ms: i64,
    poll_interval_ms: i64,
    next_poll_at_ms: i64,
    flow: OAuthFlow,
}

struct ConfiguredSettings {
    disabled_models: HashSet<String>,
    overrides: HashMap<String, PluginModelOverride>,
    disabled_accounts: HashSet<String>,
}

struct CachedOverrideModel {
    descriptor: PluginModelDescriptor,
    quota_key: Option<String>,
}

enum OAuthFlow {
    DeviceCode,
    AuthorizationCode {
        redirect_uri: String,
        code_verifier: Option<String>,
        callback: CallbackHandle,
    },
}

enum OAuthPollWork {
    DeviceCode {
        plugin_id: String,
        resource_type: String,
        method_id: String,
        session: serde_json::Value,
        poll_interval_ms: i64,
    },
    AuthorizationCode {
        plugin_id: String,
        resource_type: String,
        method_id: String,
        session: serde_json::Value,
        redirect_uri: String,
        code_verifier: Option<String>,
        callback_request: CallbackRequest,
    },
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthBeginResponse {
    pub session_id: String,
    pub user_code: Option<String>,
    pub verification_url: String,
    pub verification_url_complete: Option<String>,
    pub expires_at_ms: i64,
    pub poll_interval_ms: i64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase", tag = "status")]
pub enum OAuthPollResponse {
    #[serde(rename_all = "camelCase")]
    Pending { poll_interval_ms: i64 },
    #[serde(rename_all = "camelCase")]
    Completed {
        added: usize,
        updated: usize,
        model_sync_error: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Denied { message: Option<String> },
    #[serde(rename_all = "camelCase")]
    Failed { message: String },
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum InstallPluginResponse {
    #[serde(rename_all = "camelCase")]
    Installed {
        id: String,
        name: String,
        replaced: bool,
        model_sync_error: Option<String>,
    },
    Exists {
        id: String,
        name: String,
    },
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportResponse {
    pub added: usize,
    pub updated: usize,
    pub warnings: Vec<String>,
    pub model_sync_error: Option<String>,
}

impl PluginRegistry {
    pub fn managed(store: Store, runtime: PluginRuntime, app_version: String) -> Result<Self> {
        Self::at(store, runtime, app_version, config::managed_data_dir()?)
    }

    pub fn at(
        store: Store,
        runtime: PluginRuntime,
        app_version: String,
        data_dir: PathBuf,
    ) -> Result<Self> {
        let data = PluginDataStore::at(data_dir.join("plugins/data"))?;
        Ok(Self {
            inner: Arc::new(RegistryInner {
                store,
                runtime,
                catalog: PluginCatalog::at(app_version, data_dir)?,
                state: PluginStateStore::new(data),
                entries: RwLock::new(None),
                workers: Mutex::new(HashMap::new()),
                stopped: AtomicBool::new(false),
                shutdown_errors: StdMutex::new(Vec::new()),
                oauth_sessions: Mutex::new(HashMap::new()),
                quota_summaries: RwLock::new(HashMap::new()),
                model_notes: RwLock::new(HashMap::new()),
                lifecycles: Mutex::new(HashMap::new()),
                resource_locks: Mutex::new(HashMap::new()),
                model_writes: Mutex::new(()),
                rr_counter: std::sync::atomic::AtomicUsize::new(0),
            }),
        })
    }

    #[cfg(test)]
    pub(crate) fn catalog_test_registry(store: Store, data_dir: PathBuf) -> Result<Self> {
        let runtime = PluginRuntime::for_test(
            data_dir.join("plugins/runtime"),
            PathBuf::from("unused-test-runtime"),
        )?;
        let registry = Self::at(store, runtime, "test".into(), data_dir)?;
        registry.mark_catalog_warmed_empty_for_test();
        Ok(registry)
    }

    /// Test-only helper for fixtures that need a known empty warmed inventory.
    #[cfg(test)]
    pub(crate) fn mark_catalog_warmed_empty_for_test(&self) {
        let mut entries = self
            .inner
            .entries
            .try_write()
            .expect("entries cache uncontended during test setup");
        entries.get_or_insert_with(Vec::new);
    }

    /// Test-only readiness toggle for deterministic transition regressions.
    #[cfg(test)]
    pub(crate) fn set_runtime_ready_for_test(&self, ready: bool) {
        self.inner
            .runtime
            .set_test_executable(ready.then(|| PathBuf::from("unused-test-runtime")));
    }

    #[cfg(test)]
    pub(crate) fn model_gate_held_for_test(&self) -> bool {
        self.inner.model_writes.try_lock().is_err()
    }

    /// Test-only registry with records in its warmed entries cache and a
    /// non-empty full inventory, without launching a Deno worker.
    #[cfg(test)]
    pub(crate) async fn seed_catalog_model_for_test(
        &self,
        plugin_id: &str,
        provider_id: &str,
        model_id: &str,
        display_name: &str,
    ) -> Result<PluginModelDescriptor> {
        self.seed_catalog_model_with_resource_for_test(
            plugin_id,
            provider_id,
            None,
            model_id,
            display_name,
        )
        .await
    }

    /// Test-only registry with records in its warmed entries cache and a
    /// non-empty inventory, optionally behind a resource membership gate.
    #[cfg(test)]
    pub(crate) async fn seed_catalog_model_with_resource_for_test(
        &self,
        plugin_id: &str,
        provider_id: &str,
        resource_type: Option<&str>,
        model_id: &str,
        display_name: &str,
    ) -> Result<PluginModelDescriptor> {
        let manifest = serde_json::from_value(serde_json::json!({
            "apiVersion": 1,
            "id": plugin_id,
            "name": "Test Plugin",
            "version": "1.0.0",
            "entry": "main.ts",
            "icon": "unused.svg"
        }))?;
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
        }))?;
        let entry = PluginEntry {
            directory: PathBuf::from("/unused"),
            entry: PathBuf::from("/unused/main.ts"),
            manifest,
            definition,
            icon: String::new(),
        };
        let stored = StoredModel::from_definition(&serde_json::json!({
            "id": model_id,
            "displayName": display_name
        }))?;
        self.inner
            .state
            .replace_models(plugin_id, provider_id, std::slice::from_ref(&stored))
            .await?;
        let mut entries = self.inner.entries.write().await;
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
        Ok(PluginModelDescriptor::new(
            plugin_id,
            &entry.manifest.name,
            &entry.icon,
            provider,
            &stored,
        ))
    }

    #[cfg(test)]
    pub(crate) async fn seed_resource_for_test(
        &self,
        plugin_id: &str,
        resource_type: &str,
        key: &str,
    ) -> Result<String> {
        self.inner
            .state
            .upsert_resources(
                plugin_id,
                resource_type,
                vec![ResourceDraft {
                    key: key.to_owned(),
                    private_data: serde_json::json!({}),
                    state: None,
                }],
            )
            .await?;
        Ok(self
            .inner
            .state
            .resources(plugin_id, resource_type)
            .await?
            .into_iter()
            .find(|record| record.key == key)
            .map(|record| record.id)
            .expect("seeded resource exists"))
    }

    /// Register this App as the single process endpoint owner. Returns the
    /// owner id only when it actually became the owner. A live owner is never
    /// silently replaced: the second App keeps its own `serve_on` lifecycle
    /// and must not use `shutdown_process` (it is refused here and logged).
    pub(crate) fn register_process_owner(&self) -> Option<u64> {
        let mut slot = process_owner_slot().lock().expect("plugin process owner");
        if let Some(current) = slot.as_ref() {
            // A started stop-all is not a completed one: only a stopped and
            // fully drained table may be replaced. Refuse conservatively if
            // the table is currently locked by another owner.
            let stopped = current.registry.inner.stopped.load(Ordering::Acquire);
            let drained = current
                .registry
                .inner
                .workers
                .try_lock()
                .map(|workers| workers.is_empty())
                .unwrap_or(false);
            if !(stopped && drained) {
                tracing::error!(
                    owner = current.id,
                    "another App still owns live plugin workers; refusing to replace it"
                );
                return None;
            }
        }
        let id = NEXT_PROCESS_OWNER.fetch_add(1, Ordering::Relaxed);
        let previous = slot.replace(ProcessOwner {
            id,
            registry: self.clone(),
        });
        drop(slot);
        drop(previous);
        Some(id)
    }

    /// The process endpoint borrows the registered App registry without
    /// removing it. The owner is cleared only after stop-all and final reap
    /// complete, so a cancelled or panicked shutdown can be retried.
    pub(crate) fn process_owner() -> Option<(u64, Self)> {
        process_owner_slot()
            .lock()
            .expect("plugin process owner")
            .as_ref()
            .map(|owner| (owner.id, owner.registry.clone()))
    }

    /// Clear the owner only if `id` still identifies it.
    pub(crate) fn clear_process_owner(id: u64) -> bool {
        let mut slot = process_owner_slot().lock().expect("plugin process owner");
        if slot.as_ref().is_some_and(|owner| owner.id == id) {
            let removed = slot.take();
            drop(slot);
            drop(removed);
            true
        } else {
            false
        }
    }

    #[cfg(test)]
    pub(crate) fn is_process_owner_for_test(registry: &PluginRegistry) -> bool {
        process_owner_slot()
            .lock()
            .expect("plugin process owner")
            .as_ref()
            .is_some_and(|owner| Arc::ptr_eq(&owner.registry.inner, &registry.inner))
    }

    #[cfg(test)]
    pub(crate) fn has_process_owner_for_test() -> bool {
        process_owner_slot()
            .lock()
            .expect("plugin process owner")
            .is_some()
    }

    #[cfg(test)]
    pub(crate) fn fail_next_shutdown_for_test() {
        FAIL_NEXT_SHUTDOWN.store(true, Ordering::Release);
    }

    #[cfg(test)]
    pub(crate) fn panic_next_shutdown_for_test() {
        PANIC_NEXT_SHUTDOWN.store(true, Ordering::Release);
    }

    #[cfg(test)]
    pub(crate) async fn gate_next_stop_for_test(
        &self,
        plugin_id: &str,
    ) -> Option<super::worker::StopGate> {
        self.inner
            .workers
            .lock()
            .await
            .get(plugin_id)
            .map(|worker| worker.gate_next_stop())
    }

    /// Covers validation and persistence across both model sources.
    pub(crate) async fn lock_model_writes(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.inner.model_writes.lock().await
    }

    /// Test fixture entry: normalizes and persists an override under the shared
    /// model gate through the plugin-owned policy.
    #[cfg(test)]
    pub(crate) async fn set_plugin_model_override_for_test(
        &self,
        id: &str,
        over: PluginModelOverride,
    ) -> Result<()> {
        let _gate = self.lock_model_writes().await;
        let value = super::override_policy::normalize_entry(over);
        self.inner.store.save_plugin_model_override(id, value).await
    }

    fn runtime_ready(&self) -> bool {
        self.inner.runtime.executable().is_some()
    }

    /// Warm the cached plugin entries outside the shared model gate when the
    /// runtime is available. An already-warmed cache stays authoritative even
    /// if the runtime later becomes unready.
    async fn warm_entries(&self) -> Result<()> {
        if let Some(executable) = self.inner.runtime.executable() {
            self.ensure_entries(&executable).await?;
        }
        Ok(())
    }

    fn cold_inventory_error() -> Error {
        Error::Config(
            "plugin model inventory must be warmed before taking the shared model gate".into(),
        )
    }

    async fn cached_entries(&self) -> Option<Vec<PluginEntry>> {
        self.inner.entries.read().await.clone()
    }

    /// Warm plugin entries outside the shared model gate, then acquire the gate
    /// and read the cached entries. A cold cache retries outside the gate when
    /// the runtime is observed ready; otherwise it returns `None` so callers can
    /// choose between failing closed and an empty runtime snapshot.
    async fn lock_cached_entries(
        &self,
    ) -> Result<(tokio::sync::MutexGuard<'_, ()>, Option<Vec<PluginEntry>>)> {
        loop {
            self.warm_entries().await?;
            let gate = self.lock_model_writes().await;
            let Some(entries) = self.cached_entries().await else {
                if self.runtime_ready() {
                    drop(gate);
                    continue;
                }
                return Ok((gate, None));
            };
            return Ok((gate, Some(entries)));
        }
    }

    /// Warm plugin entries outside the shared model gate, then acquire the gate
    /// and read the full cached inventory. A cold cache retries outside the gate
    /// when the runtime is observed ready. A cold cache with an unready runtime
    /// is empty only when no persisted plugin model data exists; otherwise it
    /// fails closed so collision checks never ignore known model state.
    pub(crate) async fn lock_model_inventory(
        &self,
    ) -> Result<(tokio::sync::MutexGuard<'_, ()>, Vec<PluginModelDescriptor>)> {
        let (gate, entries) = self.lock_cached_entries().await?;
        let Some(entries) = entries else {
            if self.inner.state.has_persisted_models().await? {
                return Err(Self::cold_inventory_error());
            }
            return Ok((gate, Vec::new()));
        };
        let inventory = self.models_from_entries(&entries).await?;
        Ok((gate, inventory))
    }

    /// Full identity inventory used only by tests for the cached snapshot path.
    #[cfg(test)]
    async fn cached_all_models(&self) -> Result<Vec<PluginModelDescriptor>> {
        let entries = self
            .cached_entries()
            .await
            .ok_or_else(Self::cold_inventory_error)?;
        self.models_from_entries(&entries).await
    }

    async fn models_from_entries(
        &self,
        entries: &[PluginEntry],
    ) -> Result<Vec<PluginModelDescriptor>> {
        let mut models = Vec::new();
        for entry in entries {
            for provider in &entry.definition.providers {
                for model in self
                    .inner
                    .state
                    .models(&entry.manifest.id, &provider.id)
                    .await?
                {
                    models.push(PluginModelDescriptor::new(
                        &entry.manifest.id,
                        &entry.manifest.name,
                        &entry.icon,
                        provider,
                        &model,
                    ));
                }
            }
        }
        Ok(models)
    }

    pub async fn install_plugin(
        &self,
        path: &std::path::Path,
        replace: bool,
    ) -> Result<InstallPluginResponse> {
        let executable = self.executable()?;
        self.warm_entries().await?;
        match self
            .inner
            .catalog
            .install_user_plugin(path, &executable, replace)
            .await?
        {
            super::user_install::PrepareOutcome::Exists { id, name } => {
                Ok(InstallPluginResponse::Exists { id, name })
            }
            super::user_install::PrepareOutcome::Pending(pending) => {
                let id = pending.id.clone();
                let name = pending.name.clone();
                let _lifecycle = self.lifecycle(&id).await.write_owned().await;
                self.invalidate_plugin(&id).await;
                let (entry, replaced) = pending.commit()?;
                let _write = self.lock_model_writes().await;
                let mut entries = self.inner.entries.write().await;
                if let Some(entries) = entries.as_mut() {
                    entries.retain(|entry| entry.manifest.id != id);
                    entries.push(entry.clone());
                    entries.sort_by(|a, b| a.manifest.id.cmp(&b.manifest.id));
                }
                drop(entries);
                drop(_write);
                let mut sync_errors = Vec::new();
                for provider in &entry.definition.providers {
                    if provider.has_models && provider.resource_type.is_none() {
                        if let Err(error) = self
                            .sync_provider_models(&entry, &executable, provider)
                            .await
                        {
                            tracing::warn!(plugin = %id, provider = %provider.id, %error, "installed plugin model sync failed");
                            sync_errors.push(format!("{}: {error}", provider.id));
                        }
                    }
                }
                Ok(InstallPluginResponse::Installed {
                    id,
                    name,
                    replaced,
                    model_sync_error: (!sync_errors.is_empty()).then(|| sync_errors.join("; ")),
                })
            }
        }
    }

    pub async fn plugins(&self) -> Result<Vec<PluginDescriptor>> {
        let Some(executable) = self.inner.runtime.executable() else {
            return Ok(self
                .inner
                .catalog
                .manifests()
                .into_iter()
                .map(|(manifest, icon)| PluginDescriptor {
                    id: manifest.id,
                    name: manifest.name,
                    version: manifest.version,
                    author: manifest.author,
                    icon,
                    providers: Vec::new(),
                    resources: Vec::new(),
                })
                .collect());
        };
        let mut plugins = Vec::new();
        for entry in self.entries(&executable).await? {
            let _lifecycle = self.lifecycle(&entry.manifest.id).await.read_owned().await;
            let entry = match self.find_entry(&executable, &entry.manifest.id).await {
                Ok(entry) => entry,
                Err(error) => {
                    tracing::warn!(%error, "plugin disappeared during listing");
                    continue;
                }
            };
            plugins.push(match self.descriptor(&entry, &executable).await {
                Ok(descriptor) => descriptor,
                Err(error) => {
                    tracing::warn!(plugin = %entry.manifest.id, %error, "plugin settings unavailable; hiding providers and resources");
                    PluginDescriptor { id: entry.manifest.id.clone(), name: entry.manifest.name.clone(), version: entry.manifest.version.clone(), author: entry.manifest.author.clone(), icon: entry.icon.clone(), providers: Vec::new(), resources: Vec::new() }
                }
            });
        }
        Ok(plugins)
    }

    /// 已满足调用条件的全部插件模型;每个模型独立进入 Cursor 目录。
    pub async fn configured_models(&self) -> Result<Vec<PluginModelDescriptor>> {
        let Some(executable) = self.inner.runtime.executable() else {
            return Ok(Vec::new());
        };
        let settings = self.configured_settings().await?;
        let mut models = Vec::new();
        for entry in self.entries(&executable).await? {
            let _lifecycle = self.lifecycle(&entry.manifest.id).await.read_owned().await;
            let entry = match self.find_entry(&executable, &entry.manifest.id).await {
                Ok(entry) => entry,
                Err(error) => {
                    tracing::warn!(%error, "plugin disappeared during model listing");
                    continue;
                }
            };
            self.extend_configured_models(&entry, &settings, &mut models)
                .await?;
        }
        Ok(models)
    }

    async fn configured_settings(&self) -> Result<ConfiguredSettings> {
        Ok(ConfiguredSettings {
            disabled_models: self.inner.store.disabled_plugin_models().await?,
            overrides: super::override_policy::normalize_overrides(
                self.inner.store.plugin_model_overrides().await?,
            ),
            disabled_accounts: self.inner.store.disabled_plugin_accounts().await?,
        })
    }

    fn provider_descriptors(
        entry: &PluginEntry,
        provider: &ProviderDefinition,
        stored: &[StoredModel],
        overrides: &HashMap<String, PluginModelOverride>,
    ) -> Vec<PluginModelDescriptor> {
        stored
            .iter()
            .map(|model| {
                let descriptor = PluginModelDescriptor::new(
                    &entry.manifest.id,
                    &entry.manifest.name,
                    &entry.icon,
                    provider,
                    model,
                );
                match overrides.get(&descriptor.id) {
                    Some(over) => descriptor.with_normalized_override(over),
                    None => descriptor,
                }
            })
            .collect()
    }

    async fn extend_configured_models(
        &self,
        entry: &PluginEntry,
        settings: &ConfiguredSettings,
        models: &mut Vec<PluginModelDescriptor>,
    ) -> Result<()> {
        for provider in &entry.definition.providers {
            let stored = self
                .inner
                .state
                .models(&entry.manifest.id, &provider.id)
                .await
                .map_err(|error| {
                    Error::Config(format!(
                        "cannot load plugin model catalog for '{}/{}': {error}",
                        entry.manifest.id, provider.id
                    ))
                })?;
            if !self
                .provider_configured(
                    &entry.manifest.id,
                    provider,
                    &stored,
                    &settings.disabled_accounts,
                )
                .await?
            {
                continue;
            }
            let descriptors =
                Self::provider_descriptors(entry, provider, &stored, &settings.overrides);
            // A configured Fast variant is an implementation detail of its
            // base model, never an independently selectable model.
            let fast_variants = Self::fast_variant_model_ids(&descriptors);
            models.extend(descriptors.into_iter().filter(|descriptor| {
                !settings.disabled_models.contains(&descriptor.id)
                    && !fast_variants.contains(&descriptor.model_id)
            }));
        }
        Ok(())
    }

    /// Warm plugin entries outside the shared gate, then return the cached
    /// configured/enabled snapshot built under that gate. A cold cache with an
    /// unready runtime returns the empty configured snapshot while still holding
    /// the gate. Reads only cached entries and plugin state leaf locks; never
    /// scans the catalog or takes a lifecycle lock.
    pub(crate) async fn lock_configured_models(
        &self,
    ) -> Result<(tokio::sync::MutexGuard<'_, ()>, Vec<PluginModelDescriptor>)> {
        let (gate, entries) = self.lock_cached_entries().await?;
        let Some(entries) = entries else {
            return Ok((gate, Vec::new()));
        };
        let settings = self.configured_settings().await?;
        let mut models = Vec::new();
        for entry in &entries {
            self.extend_configured_models(entry, &settings, &mut models)
                .await?;
        }
        Ok((gate, models))
    }

    /// Disabled plugin model ids persist under the shared model gate and the
    /// store write lock. Returns the persisted sorted list.
    pub(crate) async fn set_disabled_plugin_models(
        &self,
        model_ids: HashSet<String>,
    ) -> Result<Vec<String>> {
        let _gate = self.lock_model_writes().await;
        self.inner
            .store
            .set_disabled_plugin_models(&model_ids)
            .await?;
        let mut list: Vec<_> = model_ids.into_iter().collect();
        list.sort();
        Ok(list)
    }

    /// Disabled plugin account ids persist under the shared model gate and the
    /// store write lock. Returns the persisted sorted list.
    pub(crate) async fn set_disabled_plugin_accounts(
        &self,
        account_ids: HashSet<String>,
    ) -> Result<Vec<String>> {
        let _gate = self.lock_model_writes().await;
        self.inner
            .store
            .set_disabled_plugin_accounts(&account_ids)
            .await?;
        let mut list: Vec<_> = account_ids.into_iter().collect();
        list.sort();
        Ok(list)
    }

    /// Persists the user override of one cached plugin model under the shared
    /// model gate and returns its canonical redacted descriptor.
    pub(crate) async fn save_model_override(
        &self,
        input: &super::SetModelOverrideInput,
    ) -> Result<PluginModelDescriptor> {
        let (_gate, entries) = self.lock_cached_entries().await?;
        let entries = entries.ok_or_else(Self::cold_inventory_error)?;
        let mut overrides = self.inner.store.plugin_model_overrides().await?;
        let prior = overrides
            .remove(&input.id)
            .and_then(super::override_policy::normalize_entry);
        let disabled_models = self.inner.store.disabled_plugin_models().await?;
        let CachedOverrideModel {
            descriptor,
            quota_key,
        } = self.cached_override_model(&entries, &input.id).await?;
        let resolved = super::override_policy::resolve_override(input, prior.as_ref())?;
        let mut descriptor = match &resolved {
            Some(over) => descriptor.with_normalized_override(over),
            None => descriptor,
        };
        self.inner
            .store
            .save_plugin_model_override(&input.id, resolved)
            .await?;
        descriptor.enabled = !disabled_models.contains(&descriptor.id);
        descriptor.quota_summary = match &quota_key {
            Some(key) => self.inner.quota_summaries.read().await.get(key).cloned(),
            None => None,
        };
        descriptor.model_note = self
            .model_notes(&descriptor.plugin_id, &descriptor.provider_id)
            .await
            .and_then(|notes| notes.get(&descriptor.model_id).cloned());
        Ok(descriptor.redact_secrets())
    }

    async fn cached_override_model(
        &self,
        entries: &[PluginEntry],
        id: &str,
    ) -> Result<CachedOverrideModel> {
        for entry in entries {
            for provider in &entry.definition.providers {
                let stored = self
                    .inner
                    .state
                    .models(&entry.manifest.id, &provider.id)
                    .await
                    .map_err(|error| {
                        Error::Config(format!(
                            "cannot load plugin model catalog for '{}/{}': {error}",
                            entry.manifest.id, provider.id
                        ))
                    })?;
                for model in stored {
                    if ModelDirectory::plugin_model_id(&entry.manifest.id, &provider.id, &model.id)
                        != id
                    {
                        continue;
                    }
                    let descriptor = PluginModelDescriptor::new(
                        &entry.manifest.id,
                        &entry.manifest.name,
                        &entry.icon,
                        provider,
                        &model,
                    );
                    return Ok(CachedOverrideModel {
                        descriptor,
                        quota_key: provider
                            .resource_type
                            .as_deref()
                            .map(|resource_type| quota_key(&entry.manifest.id, resource_type)),
                    });
                }
            }
        }
        Err(Error::ModelNotFound(format!("plugin model {id}")))
    }

    /// Upstream ids that another descriptor in the same provider declares as
    /// its Fast variant. Those rows are hidden from every model list.
    fn fast_variant_model_ids(models: &[PluginModelDescriptor]) -> HashSet<String> {
        models
            .iter()
            .filter_map(|model| {
                model
                    .fast_model_id
                    .as_deref()
                    .filter(|fast| !fast.is_empty() && *fast != model.model_id)
                    .map(str::to_owned)
            })
            .collect()
    }

    /// 插件模型的统一 Provider 流:按亲和顺序选择候选账号,经 Worker 执行,
    /// 事件与内置 Provider 走同一管道。资源错误(额度/授权)在尚未发出任何
    /// 事件时按候选顺序换账号重试;已发出事件后不再切换,避免重复输出。
    /// 执行描述由路由方从目录解析后透传,此处不再重复解析。
    pub fn stream_model(
        &self,
        descriptor: PluginModelDescriptor,
        invocation: ModelInvocation,
        cancellation: CancellationToken,
        recorder: CallRecorder,
    ) -> ProviderStream {
        let registry = self.clone();
        Box::pin(try_stream! {
            let plugin_id = descriptor.plugin_id.clone();
            let gate = registry.lifecycle(&plugin_id).await;
            let lifecycle = tokio::select! {
                _ = cancellation.cancelled() => Err(Error::Cancelled),
                guard = gate.read_owned() => Ok(guard),
            };
            let _lifecycle = lifecycle?;
            let provider_id = descriptor.provider_id.clone();
            let executable = registry.executable()?;
            let entry = registry.find_entry(&executable, &plugin_id).await?;
            let provider = find_provider(&entry, &provider_id)?;
            let stored = registry.inner.state.models(&plugin_id, &provider_id).await?
                .into_iter()
                .find(|model| model.id == descriptor.model_id)
                .ok_or_else(|| Error::RunNotFound(format!("plugin model {}", descriptor.id)))?;
            // 无资源 Provider 只有一次尝试;有资源 Provider 以会话 ID 为
            // 亲和键得到有序候选,首选与故障转移顺序一致。
            let candidates: Vec<(String, ResourceRecord)> = match &provider.resource_type {
                Some(resource_type) => registry
                    .select_resources(&plugin_id, resource_type, Some(&invocation.conversation_id))
                    .await?
                    .into_iter()
                    .map(|record| (resource_type.clone(), record))
                    .collect(),
                None => Vec::new(),
            };
            let request = wire::llm_request(&invocation)?;
            let worker = registry.acquire_worker(&entry, &executable).await?;
            yield ModelEvent::Start { model_call_id: invocation.call_id.clone() };
            let attempts = candidates.len().max(1);
            let mut attempt = 0;
            loop {
                let resource = candidates.get(attempt);
                let _resource = match resource {
                    Some((_, record)) => {
                        let lock = registry.resource_lock(&record.id).await;
                        let guard = tokio::select! {
                            _ = cancellation.cancelled() => Err(Error::Cancelled),
                            guard = lock.lock_owned() => Ok(guard),
                        };
                        Some(guard?)
                    },
                    None => None,
                };
                let resource = match resource {
                    Some((resource_type, record)) => Some((resource_type.clone(), registry.find_record(&plugin_id, resource_type, &record.id).await?)),
                    None => None,
                };
                let resource = resource.as_ref();
                if resource.is_some_and(|(_, record)| !record.state.is_ready(now_ms())) {
                    attempt += 1;
                    if attempt >= attempts { Err(Error::Provider("plugin accounts became unavailable before invocation".into()))?; }
                    continue;
                }
                let request_headers = if descriptor.custom_headers_enabled {
                    crate::provider::headers::merge_headers(
                        descriptor.default_headers.clone(),
                        &descriptor.custom_headers,
                    )
                } else {
                    descriptor.default_headers.clone()
                };
                let params = serde_json::json!({
                    "providerId": provider_id,
                    "model": stored.snapshot(),
                    "resource": resource.map(|(resource_type, record)| record.snapshot(resource_type)),
                    "request": request,
                    "requestOverrides": {
                        "headers": request_headers,
                        "extraParams": descriptor.extra_params_enabled.then_some(&descriptor.extra_params),
                    },
                });
                let mut items = worker.invoke_streaming("provider.invoke", params, cancellation.clone(), Some(recorder.clone())).await?;
                let mut emitted = false;
                let mut result_value: Option<serde_json::Value> = None;
                while let Some(item) = items.recv().await {
                    match item {
                        WorkerStreamItem::Event(event) => {
                            emitted = true;
                            let event = wire::model_event(&event)?;
                            let done = matches!(event, ModelEvent::Done(_));
                            if done {
                                // The model terminal is immediate. Persist a successful
                                // token-rotation patch independently; auxiliary errors
                                // cannot change the model result. Keep ownership until
                                // this bounded cleanup finishes, so clear/refresh cannot race.
                                let registry = registry.clone();
                                let resource = resource.cloned();
                                let plugin_id = plugin_id.clone();
                                tokio::spawn(async move {
                                    let _lifecycle = _lifecycle;
                                    let _resource = _resource;
                                    let auxiliary = async {
                                        while let Some(item) = items.recv().await {
                                            if let WorkerStreamItem::Result(result) = item {
                                                let value = result?;
                                                if value.get("status").and_then(serde_json::Value::as_str) != Some("completed") {
                                                    return Err(Error::Provider("plugin returned an auxiliary failure after Done".into()));
                                                }
                                                if let (Some(patch), Some((resource_type, record))) = (value.get("patch").filter(|patch| !patch.is_null()), resource) {
                                                    let patch = serde_json::from_value::<ResourcePatch>(patch.clone())?;
                                                    registry.inner.state.apply_patch(&plugin_id, &resource_type, &record, patch).await?;
                                                }
                                                return Ok::<_, Error>(());
                                            }
                                        }
                                        Err(Error::Provider("plugin stopped during post-Done cleanup".into()))
                                    };
                                    match tokio::time::timeout(Duration::from_secs(10), auxiliary).await {
                                        Ok(Ok(())) => {}
                                        result => tracing::warn!(plugin = %plugin_id, ?result, "plugin post-Done cleanup failed"),
                                    }
                                    // Dropping the receiver cancels this invocation only.
                                });
                                yield event;
                                return;
                            }
                            yield event;
                        }
                        WorkerStreamItem::Result(result) => {
                            result_value = Some(result?);
                            break;
                        }
                    }
                }
                let Some(value) = result_value else {
                    Err(Error::Provider(format!("plugin '{plugin_id}' worker stopped mid-stream")))?
                };
                let status = value.get("status").and_then(serde_json::Value::as_str).unwrap_or_default();
                let patch = value.get("patch")
                    .filter(|patch| !patch.is_null())
                    .map(|patch| serde_json::from_value::<ResourcePatch>(patch.clone()))
                    .transpose()?;
                if let (Some(patch), Some((resource_type, record))) = (patch, resource) {
                    registry
                        .inner
                        .state
                        .apply_patch(&plugin_id, resource_type, record, patch)
                        .await?;
                }
                match status {
                    "completed" => return,
                    "resource-error" => {
                        let message = value.get("message")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("plugin provider call failed")
                            .to_owned();
                        if selection::can_failover(emitted, attempt, attempts) {
                            tracing::warn!(
                                plugin = %plugin_id,
                                account = %resource.map(|(_, record)| record.key.as_str()).unwrap_or_default(),
                                %message,
                                "plugin account failed before any event; failing over to the next candidate"
                            );
                            attempt += 1;
                            continue;
                        }
                        Err(Error::Provider(message))?;
                    }
                    "request-error" => {
                        let message = value.get("message")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("plugin provider call failed");
                        Err(Error::Provider(message.to_owned()))?;
                    }
                    status => {
                        Err(Error::Protocol(format!("unknown plugin provider result: {status}")))?;
                    }
                }
            }
        })
    }

    pub async fn oauth_begin(
        &self,
        plugin_id: &str,
        resource_type: &str,
        method_id: &str,
    ) -> Result<OAuthBeginResponse> {
        let _lifecycle = self.lifecycle(plugin_id).await.read_owned().await;
        let executable = self.executable()?;
        let entry = self.find_entry(&executable, plugin_id).await?;
        let resource = find_resource(&entry, resource_type)?;
        let method = resource
            .add
            .iter()
            .find(|method| method.id == method_id)
            .ok_or_else(|| {
                Error::Config(format!(
                    "plugin '{plugin_id}' does not define OAuth method '{method_id}'"
                ))
            })?;
        self.inner.oauth_sessions.lock().await.retain(|_, session| {
            session.plugin_id != plugin_id
                || session.resource_type != resource_type
                || session.method_id != method_id
        });
        let worker = self.acquire_worker(&entry, &executable).await?;
        let session_id = uuid::Uuid::new_v4().to_string();

        let browser_callback = matches!(
            method.method_type.as_str(),
            OAUTH2_AUTHORIZATION_CODE_ADD_METHOD | OAUTH2_BROWSER_ADD_METHOD
        );
        let (
            session,
            verification_url,
            verification_url_complete,
            expires_at_ms,
            poll_interval_ms,
            flow,
            user_code,
        ) = if browser_callback {
            let state = oauth_random_secret();
            let callback = method.callback.as_ref();
            let callback = oauth_callback::bind(
                callback.and_then(|value| value.port),
                callback
                    .and_then(|value| value.path.as_deref())
                    .unwrap_or("/oauth-callback"),
                state.clone(),
                method.method_type == OAUTH2_BROWSER_ADD_METHOD,
                entry.manifest.name.clone(),
                entry.icon.clone(),
                serde_json::to_value(&resource.display_name)?,
            )
            .await?;
            let redirect_uri = callback.redirect_uri.clone();
            let code_verifier =
                (method.method_type == OAUTH2_AUTHORIZATION_CODE_ADD_METHOD).then(|| {
                    let verifier = oauth_random_secret();
                    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
                    (verifier, challenge)
                });
            let value = worker
                .invoke(
                    "oauth.begin",
                    serde_json::json!({
                        "resourceType": resource_type,
                        "methodId": method.id,
                        "authorization": {
                            "redirectUri": redirect_uri,
                            "state": state,
                            "codeChallenge": code_verifier.as_ref().map(|(_, challenge)| challenge),
                        },
                    }),
                    CancellationToken::new(),
                )
                .await?;
            let begin: OAuth2AuthorizationCodeBegin = serde_json::from_value(value)?;
            let poll_interval_ms = begin.poll_interval_ms.unwrap_or(1_000).max(1_000);
            (
                begin.session,
                begin.authorization_url,
                None,
                begin.expires_at_ms,
                poll_interval_ms,
                OAuthFlow::AuthorizationCode {
                    redirect_uri,
                    code_verifier: code_verifier.map(|(verifier, _)| verifier),
                    callback,
                },
                None,
            )
        } else {
            let value = worker
                .invoke(
                    "oauth.begin",
                    serde_json::json!({
                        "resourceType": resource_type,
                        "methodId": method.id,
                    }),
                    CancellationToken::new(),
                )
                .await?;
            let begin: OAuth2Begin = serde_json::from_value(value)?;
            (
                begin.session,
                begin.verification_url,
                begin.verification_url_complete,
                begin.expires_at_ms,
                begin.poll_interval_ms.max(1_000),
                OAuthFlow::DeviceCode,
                Some(begin.user_code),
            )
        };

        if expires_at_ms <= now_ms() {
            return Err(Error::Protocol(format!(
                "plugin '{plugin_id}' OAuth method '{method_id}' returned an expired session"
            )));
        }
        self.inner.oauth_sessions.lock().await.insert(
            session_id.clone(),
            OAuthSession {
                plugin_id: plugin_id.to_owned(),
                resource_type: resource_type.to_owned(),
                method_id: method_id.to_owned(),
                session,
                expires_at_ms,
                poll_interval_ms,
                next_poll_at_ms: now_ms() + poll_interval_ms,
                flow,
            },
        );
        let cleanup = self.clone();
        let cleanup_session_id = session_id.clone();
        let cleanup_delay_ms = expires_at_ms.saturating_sub(now_ms()) as u64;
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(cleanup_delay_ms)).await;
            cleanup
                .inner
                .oauth_sessions
                .lock()
                .await
                .remove(&cleanup_session_id);
        });
        Ok(OAuthBeginResponse {
            session_id,
            user_code,
            verification_url,
            verification_url_complete,
            expires_at_ms,
            poll_interval_ms,
        })
    }

    pub async fn oauth_poll(&self, session_id: &str) -> Result<OAuthPollResponse> {
        let plugin_id = self
            .inner
            .oauth_sessions
            .lock()
            .await
            .get(session_id)
            .map(|session| session.plugin_id.clone());
        let Some(plugin_id) = plugin_id else {
            return Ok(OAuthPollResponse::Failed {
                message: "authorization session no longer exists".into(),
            });
        };
        let _lifecycle = self.lifecycle(&plugin_id).await.write_owned().await;
        let work = {
            let now = now_ms();
            let mut sessions = self.inner.oauth_sessions.lock().await;
            let Some(state) = sessions.get_mut(session_id) else {
                return Ok(OAuthPollResponse::Failed {
                    message: "authorization session no longer exists".into(),
                });
            };
            if now >= state.expires_at_ms {
                sessions.remove(session_id);
                return Ok(OAuthPollResponse::Failed {
                    message: "authorization expired".into(),
                });
            }
            if now < state.next_poll_at_ms {
                return Ok(OAuthPollResponse::Pending {
                    poll_interval_ms: state.poll_interval_ms,
                });
            }
            state.next_poll_at_ms = now + state.poll_interval_ms;

            let common = (
                state.plugin_id.clone(),
                state.resource_type.clone(),
                state.method_id.clone(),
                state.session.clone(),
            );
            match &mut state.flow {
                OAuthFlow::DeviceCode => OAuthPollWork::DeviceCode {
                    plugin_id: common.0,
                    resource_type: common.1,
                    method_id: common.2,
                    session: common.3,
                    poll_interval_ms: state.poll_interval_ms,
                },
                OAuthFlow::AuthorizationCode {
                    redirect_uri,
                    code_verifier,
                    callback,
                } => match callback.receiver.try_recv() {
                    Ok(callback_request) => OAuthPollWork::AuthorizationCode {
                        plugin_id: common.0,
                        resource_type: common.1,
                        method_id: common.2,
                        session: common.3,
                        redirect_uri: redirect_uri.clone(),
                        code_verifier: code_verifier.clone(),
                        callback_request,
                    },
                    Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {
                        return Ok(OAuthPollResponse::Pending {
                            poll_interval_ms: state.poll_interval_ms,
                        });
                    }
                    Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                        sessions.remove(session_id);
                        return Ok(OAuthPollResponse::Failed {
                            message: "authorization callback stopped before completion".into(),
                        });
                    }
                },
            }
        };

        match work {
            OAuthPollWork::DeviceCode {
                plugin_id,
                resource_type,
                method_id,
                session,
                poll_interval_ms,
            } => {
                self.poll_device_code(
                    session_id,
                    plugin_id,
                    resource_type,
                    method_id,
                    session,
                    poll_interval_ms,
                )
                .await
            }
            OAuthPollWork::AuthorizationCode {
                plugin_id,
                resource_type,
                method_id,
                session,
                redirect_uri,
                code_verifier,
                callback_request,
            } => {
                self.complete_authorization_code(
                    session_id,
                    plugin_id,
                    resource_type,
                    method_id,
                    session,
                    redirect_uri,
                    code_verifier,
                    callback_request,
                )
                .await
            }
        }
    }

    async fn poll_device_code(
        &self,
        session_id: &str,
        plugin_id: String,
        resource_type: String,
        method_id: String,
        session: serde_json::Value,
        poll_interval_ms: i64,
    ) -> Result<OAuthPollResponse> {
        let executable = self.executable()?;
        let entry = self.find_entry(&executable, &plugin_id).await?;
        let value = self
            .acquire_worker(&entry, &executable)
            .await?
            .invoke(
                "oauth.poll",
                serde_json::json!({
                    "resourceType": resource_type,
                    "methodId": method_id,
                    "session": session,
                }),
                CancellationToken::new(),
            )
            .await?;
        let poll: OAuth2Poll = serde_json::from_value(value)?;
        match poll {
            OAuth2Poll::Pending { session } => {
                self.update_session(session_id, session, None).await;
                Ok(OAuthPollResponse::Pending { poll_interval_ms })
            }
            OAuth2Poll::SlowDown { session } => {
                let interval = poll_interval_ms + OAUTH_SLOW_DOWN_STEP_MS;
                self.update_session(session_id, session, Some(interval))
                    .await;
                Ok(OAuthPollResponse::Pending {
                    poll_interval_ms: interval,
                })
            }
            OAuth2Poll::Completed { resources } => {
                // 持久化成功后才销毁设备码会话:写盘瞬时失败时下次轮询还能重试。
                let response = self
                    .persist_oauth_resources(
                        &entry,
                        &executable,
                        &plugin_id,
                        &resource_type,
                        resources,
                    )
                    .await?;
                self.inner.oauth_sessions.lock().await.remove(session_id);
                Ok(response)
            }
            OAuth2Poll::Denied { message } => {
                self.inner.oauth_sessions.lock().await.remove(session_id);
                Ok(OAuthPollResponse::Denied { message })
            }
            OAuth2Poll::Failed { message } => {
                self.inner.oauth_sessions.lock().await.remove(session_id);
                Ok(OAuthPollResponse::Failed { message })
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn complete_authorization_code(
        &self,
        session_id: &str,
        plugin_id: String,
        resource_type: String,
        method_id: String,
        session: serde_json::Value,
        redirect_uri: String,
        code_verifier: Option<String>,
        callback_request: CallbackRequest,
    ) -> Result<OAuthPollResponse> {
        let CallbackRequest { result, response } = callback_request;
        let code = match result {
            Ok(result) if result.code.is_some() => result.code,
            Ok(result) if result.code.is_none() => {
                let result = async {
                    let executable = self.executable()?;
                    let entry = self.find_entry(&executable, &plugin_id).await?;
                    let value = self
                        .acquire_worker(&entry, &executable)
                        .await?
                        .invoke(
                            "oauth.complete",
                            serde_json::json!({
                                "resourceType": resource_type,
                                "methodId": method_id,
                                "session": session,
                                "authorization": {
                                    "redirectUri": redirect_uri,
                                    "parameters": result.parameters,
                                },
                            }),
                            CancellationToken::new(),
                        )
                        .await?;
                    let resources: Vec<ResourceDraft> = serde_json::from_value(value)?;
                    self.persist_oauth_resources(
                        &entry,
                        &executable,
                        &plugin_id,
                        &resource_type,
                        resources,
                    )
                    .await
                }
                .await;
                self.inner.oauth_sessions.lock().await.remove(session_id);
                let outcome = match result {
                    Ok(completed) => {
                        let _ = response.send(CallbackOutcome {
                            success: true,
                            message: None,
                        });
                        return Ok(completed);
                    }
                    Err(error) => {
                        let message = error.to_string();
                        let _ = response.send(CallbackOutcome {
                            success: false,
                            message: Some(message.clone()),
                        });
                        OAuthPollResponse::Failed { message }
                    }
                };
                return Ok(outcome);
            }
            Ok(_) => None,
            Err(message) => {
                self.inner.oauth_sessions.lock().await.remove(session_id);
                let _ = response.send(CallbackOutcome {
                    success: false,
                    message: Some(message.clone()),
                });
                return Ok(OAuthPollResponse::Denied {
                    message: Some(message),
                });
            }
        };

        let result = async {
            let executable = self.executable()?;
            let entry = self.find_entry(&executable, &plugin_id).await?;
            let value = self
                .acquire_worker(&entry, &executable)
                .await?
                .invoke(
                    "oauth.complete",
                    serde_json::json!({
                        "resourceType": resource_type,
                        "methodId": method_id,
                        "session": session,
                        "authorization": {
                            "code": code,
                            "redirectUri": redirect_uri,
                            "codeVerifier": code_verifier,
                        },
                    }),
                    CancellationToken::new(),
                )
                .await?;
            let resources: Vec<ResourceDraft> = serde_json::from_value(value)?;
            self.persist_oauth_resources(&entry, &executable, &plugin_id, &resource_type, resources)
                .await
        }
        .await;

        self.inner.oauth_sessions.lock().await.remove(session_id);
        match result {
            Ok(completed) => {
                let _ = response.send(CallbackOutcome {
                    success: true,
                    message: None,
                });
                Ok(completed)
            }
            Err(error) => {
                let message = error.to_string();
                let _ = response.send(CallbackOutcome {
                    success: false,
                    message: Some(message.clone()),
                });
                Ok(OAuthPollResponse::Failed { message })
            }
        }
    }

    async fn persist_oauth_resources(
        &self,
        entry: &PluginEntry,
        executable: &Path,
        plugin_id: &str,
        resource_type: &str,
        resources: Vec<ResourceDraft>,
    ) -> Result<OAuthPollResponse> {
        let outcome = {
            let _gate = self.lock_model_writes().await;
            self.inner
                .state
                .upsert_resources(plugin_id, resource_type, resources)
                .await?
        };
        let model_sync_error = self
            .sync_provider_models_for_resource(entry, executable, resource_type)
            .await;
        Ok(OAuthPollResponse::Completed {
            added: outcome.added,
            updated: outcome.updated,
            model_sync_error,
        })
    }

    pub async fn import_resources(
        &self,
        plugin_id: &str,
        resource_type: &str,
        files: serde_json::Value,
    ) -> Result<ImportResponse> {
        let _lifecycle = self.lifecycle(plugin_id).await.write_owned().await;
        let executable = self.executable()?;
        let entry = self.find_entry(&executable, plugin_id).await?;
        let resource = find_resource(&entry, resource_type)?;
        if resource.import.is_none() {
            return Err(Error::Config(format!(
                "plugin '{plugin_id}' resource '{resource_type}' does not support import"
            )));
        }
        let value = self
            .acquire_worker(&entry, &executable)
            .await?
            .invoke(
                "import.parse",
                serde_json::json!({ "resourceType": resource_type, "files": files }),
                CancellationToken::new(),
            )
            .await?;
        let parsed: ImportParseResult = serde_json::from_value(value)?;
        if parsed.resources.is_empty() {
            return Err(Error::Config(
                parsed
                    .warnings
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "import produced no resources".into()),
            ));
        }
        if parsed.resources.len() > MAX_IMPORT_DRAFTS {
            return Err(Error::Config(format!(
                "import produced more than {MAX_IMPORT_DRAFTS} resources"
            )));
        }
        let outcome = {
            let _gate = self.lock_model_writes().await;
            self.inner
                .state
                .upsert_resources(plugin_id, resource_type, parsed.resources)
                .await?
        };
        let model_sync_error = self
            .sync_provider_models_for_resource(&entry, &executable, resource_type)
            .await;
        Ok(ImportResponse {
            added: outcome.added,
            updated: outcome.updated,
            warnings: parsed.warnings,
            model_sync_error,
        })
    }

    /// 导出某资源类型的全部私有数据,供备份或迁移;格式与批量导入兼容。
    pub async fn export_resources(
        &self,
        plugin_id: &str,
        resource_type: &str,
    ) -> Result<serde_json::Value> {
        let _lifecycle = self.lifecycle(plugin_id).await.read_owned().await;
        let executable = self.executable()?;
        let entry = self.find_entry(&executable, plugin_id).await?;
        find_resource(&entry, resource_type)?;
        let records = self.inner.state.resources(plugin_id, resource_type).await?;
        Ok(serde_json::json!({
            "accounts": records
                .iter()
                .map(|record| record.private_data.clone())
                .collect::<Vec<_>>(),
        }))
    }

    pub async fn refresh_resource(
        &self,
        plugin_id: &str,
        resource_type: &str,
        resource_id: &str,
    ) -> Result<()> {
        let _lifecycle = self.lifecycle(plugin_id).await.read_owned().await;
        let executable = self.executable()?;
        let entry = self.find_entry(&executable, plugin_id).await?;
        let resource = find_resource(&entry, resource_type)?;
        if !resource.can_refresh {
            return Err(Error::Config(format!(
                "plugin '{plugin_id}' resource '{resource_type}' does not support refresh"
            )));
        }
        let record = self
            .find_record(plugin_id, resource_type, resource_id)
            .await?;
        self.refresh_record(&entry, &executable, resource_type, &record)
            .await
    }

    /// Synchronously hands every still-registered process to the existing
    /// kill/reap owner when an App owner is dropped without serving.
    pub(crate) fn kill_workers_for_drop(&self) {
        let Ok(workers) = self.inner.workers.try_lock() else {
            tracing::warn!("plugin worker table is locked during owner drop; deferred cleanup remains responsible");
            return;
        };
        for worker in workers.values() {
            worker.kill_for_drop();
        }
    }

    /// 关闭本进程的插件 Worker 准入并停掉全部存活 Worker。关闭标志先于
    /// 排空生效,因此不会在停止中途插入新 Worker。每个 Worker 在锁外逐个
    /// await `stop()`,并且只有 stop 完成后才从表中移除:若本调用被取消
    /// (App 的 30s abort),后续进程终点仍能从同一张表继续 stop-all,而
    /// 不会丢掉尚未停止的 Worker。每个 stop 让 in-flight 调用先结算。
    pub async fn shutdown(&self) -> Result<()> {
        // Close admission and mark the table stopped under the same lock that
        // `acquire_worker` checks: an admission that already passed its check
        // cannot insert a worker after the final empty scan.
        {
            let _workers = self.inner.workers.lock().await;
            self.inner.stopped.store(true, Ordering::Release);
        }
        let mut stopped = 0;
        loop {
            let (plugin_id, worker) = {
                let workers = self.inner.workers.lock().await;
                let Some((plugin_id, worker)) = workers.iter().next() else {
                    break;
                };
                (plugin_id.clone(), worker.clone())
            };
            tracing::debug!(plugin = %plugin_id, "stopping plugin worker");
            if let Err(error) = worker.stop().await {
                tracing::error!(plugin = %plugin_id, %error, "plugin worker stop failed");
                // Publish before the next await. A cancelled shutdown leaves
                // the error in this registry-owned slot for the next complete
                // stop-all instead of losing the local vector.
                self.inner
                    .shutdown_errors
                    .lock()
                    .expect("plugin shutdown errors")
                    .push((plugin_id.clone(), error));
            }
            // Remove only after stop completed. Cancellation here leaves the
            // entry for the next stop-all owner rather than orphaning it.
            let mut workers = self.inner.workers.lock().await;
            if workers
                .get(&plugin_id)
                .is_some_and(|current| Arc::ptr_eq(current, &worker))
            {
                workers.remove(&plugin_id);
                stopped += 1;
            }
        }
        // A stop can own the process after taking it out of the table
        // (`terminate_generation`, dead-process replacement). Shutdown is not
        // complete until every such stop has reaped or deferred its child.
        super::worker::settle_stops().await;
        if stopped > 0 {
            tracing::info!(workers = stopped, "plugin workers stopped");
        }
        #[cfg(test)]
        if PANIC_NEXT_SHUTDOWN.swap(false, Ordering::AcqRel) {
            panic!("injected plugin shutdown panic");
        }
        #[cfg(test)]
        if FAIL_NEXT_SHUTDOWN.swap(false, Ordering::AcqRel) {
            return Err(Error::Config(
                "injected plugin shutdown failure".to_string(),
            ));
        }
        // No await after taking the settled errors: a cancelled owner leaves
        // them published; the owner that returns reports each one once.
        let mut errors = std::mem::take(
            &mut *self
                .inner
                .shutdown_errors
                .lock()
                .expect("plugin shutdown errors"),
        );
        match errors.len() {
            0 => Ok(()),
            1 => Err(errors.pop().expect("one plugin stop error").1),
            // No production caller branches on the variant for multiple stop
            // failures (abort_startup logs, serve_on/process endpoint merge);
            // keep every plugin id and error text without a new error type.
            _ => Err(Error::Io(io::Error::other(
                errors
                    .into_iter()
                    .map(|(plugin_id, error)| format!("{plugin_id}: {error}"))
                    .collect::<Vec<_>>()
                    .join("; "),
            ))),
        }
    }

    /// 启动后台额度刷新循环:每分钟刷新一次全部可刷新资源并把聚合额度块
    /// 写入缓存,供 Cursor 模型目录追加到插件模型的 hover 备注末尾。
    /// interval 首 tick 立即执行;运行时未就绪的 tick 直接跳过。
    /// 任务只持 `Weak`,不延长 registry/Store/worker 的生命周期;App 未 serve
    /// 即 Drop 时,下一次 tick 无法 upgrade 并退出。
    pub fn start_quota_refresh(&self) -> tokio::task::JoinHandle<()> {
        let weak = Arc::downgrade(&self.inner);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(QUOTA_REFRESH_INTERVAL);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                interval.tick().await;
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                if inner.stopped.load(Ordering::Acquire) {
                    return;
                }
                let registry = PluginRegistry { inner };
                registry.refresh_quota_summaries().await;
                // Drop the only strong reference before the next tick so an
                // unserved App Drop is not retained between refreshes.
            }
        })
    }

    /// Cursor 模型目录消费的额度块;provider 无资源类型或无额度数据时为 None。
    pub async fn quota_summary(&self, plugin_id: &str, provider_id: &str) -> Option<String> {
        let executable = self.inner.runtime.executable()?;
        let entry = self.find_entry(&executable, plugin_id).await.ok()?;
        let resource_type = find_provider(&entry, provider_id)
            .ok()?
            .resource_type
            .as_deref()?;
        let key = quota_key(plugin_id, resource_type);
        self.inner.quota_summaries.read().await.get(&key).cloned()
    }

    /// 某 Provider 全部模型的动态备注(随额度同轮刷新);无备注能力的 provider 返回 None。
    /// 按键 `{plugin_id}/{provider_id}` 一次取整张表,避免逐模型重复取锁。
    pub async fn model_notes(
        &self,
        plugin_id: &str,
        provider_id: &str,
    ) -> Option<HashMap<String, String>> {
        let key = notes_key(plugin_id, provider_id);
        self.inner.model_notes.read().await.get(&key).cloned()
    }

    /// 一轮额度刷新:对每个可刷新资源类型,先逐账号调用插件 refresh 落盘,
    /// 再用 present 投影聚合成额度块;整轮结果整体替换缓存。
    async fn refresh_quota_summaries(&self) {
        let Some(executable) = self.inner.runtime.executable() else {
            return;
        };
        let disabled = match self.inner.store.disabled_plugin_accounts().await {
            Ok(disabled) => disabled,
            Err(error) => {
                tracing::warn!(%error, "cannot load disabled accounts; skipping quota refresh");
                return;
            }
        };
        let entries = match self.entries(&executable).await {
            Ok(entries) => entries,
            Err(error) => {
                tracing::warn!(%error, "cannot scan plugins; skipping quota refresh");
                return;
            }
        };
        for entry in &entries {
            let plugin_id = entry.manifest.id.clone();
            let _lifecycle = self.lifecycle(&plugin_id).await.read_owned().await;
            let entry = match self.find_entry(&executable, &plugin_id).await {
                Ok(entry) => entry,
                Err(error) => {
                    tracing::warn!(%error, "plugin disappeared during quota refresh");
                    continue;
                }
            };
            let entry = &entry;
            let mut summaries = HashMap::new();
            for definition in &entry.definition.resources {
                if !definition.can_refresh {
                    continue;
                }
                let resource_type = definition.resource_type.as_str();
                let records = match self.inner.state.resources(&plugin_id, resource_type).await {
                    Ok(records) => records,
                    Err(error) => {
                        tracing::warn!(plugin = %plugin_id, %error, "cannot load plugin resources for quota refresh");
                        continue;
                    }
                };
                let enabled: Vec<ResourceRecord> = records
                    .into_iter()
                    .filter(|record| !disabled.contains(&record.id))
                    .collect();
                if enabled.is_empty() {
                    continue;
                }
                for record in &enabled {
                    if let Err(error) = self
                        .refresh_record(entry, &executable, resource_type, record)
                        .await
                    {
                        tracing::warn!(plugin = %plugin_id, account = %record.key, %error, "plugin quota refresh failed");
                    }
                }
                // 重新读取以拿到 refresh 写入的最新 private_data。
                let records = match self.inner.state.resources(&plugin_id, resource_type).await {
                    Ok(records) => records,
                    Err(error) => {
                        tracing::warn!(%plugin_id, %error, "cannot reload refreshed resources");
                        continue;
                    }
                };
                let enabled: Vec<ResourceRecord> = records
                    .into_iter()
                    .filter(|record| !disabled.contains(&record.id))
                    .collect();
                let views = self
                    .present_resources(entry, &executable, definition, &enabled)
                    .await;
                if let Some(block) = quota::quota_block(&views) {
                    summaries.insert(quota_key(&plugin_id, resource_type), block);
                }
            }
            let prefix = format!("{plugin_id}/");
            let mut cache = self.inner.quota_summaries.write().await;
            cache.retain(|key, _| !key.starts_with(&prefix));
            cache.extend(summaries);
            drop(cache);
            self.refresh_model_notes(std::slice::from_ref(entry)).await;
        }
    }

    /// 与额度摘要同一轮刷新模型备注:对每个声明了 notes 能力的 provider,
    /// 用已持久化的模型快照调用插件 notes,结果按模型 ID 缓存;整轮整体替换。
    async fn refresh_model_notes(&self, entries: &[PluginEntry]) {
        let Some(executable) = self.inner.runtime.executable() else {
            return;
        };
        let mut all_notes = HashMap::new();
        for entry in entries {
            let plugin_id = entry.manifest.id.clone();
            for provider in &entry.definition.providers {
                if !provider.has_notes {
                    continue;
                }
                // 把已持久化的模型快照一并传给插件,插件据此派生备注,无需再拉上游目录。
                let models = match self.inner.state.models(&plugin_id, &provider.id).await {
                    Ok(models) => models.iter().map(StoredModel::snapshot).collect::<Vec<_>>(),
                    Err(error) => {
                        tracing::warn!(%plugin_id, provider = %provider.id, %error, "cannot load plugin models for notes");
                        continue;
                    }
                };
                let value = match self.acquire_worker(entry, &executable).await {
                    Ok(worker) => {
                        worker
                            .invoke(
                                "models.notes",
                                serde_json::json!({
                                    "providerId": provider.id,
                                    "models": models,
                                }),
                                CancellationToken::new(),
                            )
                            .await
                    }
                    Err(error) => Err(error),
                };
                let notes = match value {
                    Ok(value) => match serde_json::from_value::<Vec<ModelNote>>(value) {
                        Ok(notes) => notes,
                        Err(error) => {
                            tracing::warn!(plugin = %plugin_id, provider = %provider.id, %error, "plugin model notes parse failed");
                            Vec::new()
                        }
                    },
                    Err(error) => {
                        tracing::warn!(plugin = %plugin_id, provider = %provider.id, %error, "plugin model notes refresh failed");
                        Vec::new()
                    }
                };
                if notes.is_empty() {
                    continue;
                }
                let by_model: HashMap<String, String> = notes
                    .into_iter()
                    .map(|note| (note.model_id, quota::zh_text(&note.text)))
                    .collect();
                all_notes.insert(notes_key(&plugin_id, &provider.id), by_model);
            }
        }
        let mut cache = self.inner.model_notes.write().await;
        let prefixes = entries
            .iter()
            .map(|entry| format!("{}/", entry.manifest.id))
            .collect::<Vec<_>>();
        cache.retain(|key, _| !prefixes.iter().any(|prefix| key.starts_with(prefix)));
        cache.extend(all_notes);
    }

    /// 调用插件刷新单条资源并把返回的 patch 落盘。
    async fn lifecycle(&self, plugin_id: &str) -> Arc<RwLock<()>> {
        let mut gates = self.inner.lifecycles.lock().await;
        gates.retain(|_, gate| Arc::strong_count(gate) > 1);
        gates
            .entry(plugin_id.to_owned())
            .or_insert_with(|| Arc::new(RwLock::new(())))
            .clone()
    }

    async fn resource_lock(&self, resource_id: &str) -> Arc<Mutex<()>> {
        let mut locks = self.inner.resource_locks.lock().await;
        locks.retain(|_, lock| Arc::strong_count(lock) > 1);
        locks
            .entry(resource_id.to_owned())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    async fn refresh_record(
        &self,
        entry: &PluginEntry,
        executable: &Path,
        resource_type: &str,
        record: &ResourceRecord,
    ) -> Result<()> {
        let lock = self.resource_lock(&record.id).await;
        let _resource = lock.lock().await;
        let record = self
            .find_record(&entry.manifest.id, resource_type, &record.id)
            .await?;
        let value = self
            .acquire_worker(entry, executable)
            .await?
            .invoke(
                "resource.refresh",
                serde_json::json!({
                    "resourceType": resource_type,
                    "resource": record.snapshot(resource_type),
                }),
                CancellationToken::new(),
            )
            .await?;
        let patch: ResourcePatch = serde_json::from_value(value)?;
        self.inner
            .state
            .apply_patch(&entry.manifest.id, resource_type, &record, patch)
            .await
    }

    pub async fn resource_action(
        &self,
        plugin_id: &str,
        resource_type: &str,
        resource_id: &str,
        action_id: &str,
        input: serde_json::Value,
    ) -> Result<serde_json::Value> {
        let _lifecycle = self.lifecycle(plugin_id).await.read_owned().await;
        let executable = self.executable()?;
        let entry = self.find_entry(&executable, plugin_id).await?;
        let resource = find_resource(&entry, resource_type)?;
        let action = resource
            .actions
            .iter()
            .find(|action| action.id == action_id)
            .ok_or_else(|| {
                Error::Config(format!(
                    "plugin '{plugin_id}' resource '{resource_type}' does not define action '{action_id}'"
                ))
            })?;
        if !matches!(action.target.as_str(), "resource" | "card") {
            return Err(Error::Config(format!(
                "plugin '{plugin_id}' resource action '{action_id}' has an invalid target"
            )));
        }
        let resource_lock = self.resource_lock(resource_id).await;
        let _resource = resource_lock.lock().await;
        let record = self
            .find_record(plugin_id, resource_type, resource_id)
            .await?;
        let value = self
            .acquire_worker(&entry, &executable)
            .await?
            .invoke(
                "resource.action",
                serde_json::json!({
                    "resourceType": resource_type,
                    "actionId": action_id,
                    "resource": record.snapshot(resource_type),
                    "input": input,
                }),
                CancellationToken::new(),
            )
            .await?;
        let result: ResourceActionResult = serde_json::from_value(value)?;
        if let Some(patch) = result.patch.clone() {
            self.inner
                .state
                .apply_patch(plugin_id, resource_type, &record, patch)
                .await?;
        }
        Ok(serde_json::to_value(ResourceActionResponse::from(result))?)
    }

    pub async fn delete_resource(
        &self,
        plugin_id: &str,
        resource_type: &str,
        resource_id: &str,
    ) -> Result<()> {
        let _lifecycle = self.lifecycle(plugin_id).await.read_owned().await;
        let executable = self.executable()?;
        let entry = self.find_entry(&executable, plugin_id).await?;
        let resource = find_resource(&entry, resource_type)?;
        let resource_lock = self.resource_lock(resource_id).await;
        let _resource = resource_lock.lock().await;
        let record = self
            .find_record(plugin_id, resource_type, resource_id)
            .await?;
        if resource.can_remove {
            // 上游撤销失败不阻塞本地删除:用户必须能移除已失效的资源。
            if let Err(error) = self
                .acquire_worker(&entry, &executable)
                .await?
                .invoke(
                    "resource.remove",
                    serde_json::json!({
                        "resourceType": resource_type,
                        "resource": record.snapshot(resource_type),
                    }),
                    CancellationToken::new(),
                )
                .await
            {
                tracing::warn!(plugin = %plugin_id, %error, "plugin resource remove hook failed");
            }
        }
        {
            let _gate = self.lock_model_writes().await;
            self.inner
                .state
                .remove_resource(plugin_id, resource_type, resource_id)
                .await?;
        }
        Ok(())
    }

    pub async fn sync_models(&self, plugin_id: &str, provider_id: &str) -> Result<usize> {
        let _lifecycle = self.lifecycle(plugin_id).await.read_owned().await;
        let executable = self.executable()?;
        let entry = self.find_entry(&executable, plugin_id).await?;
        let provider = find_provider(&entry, provider_id)?.clone();
        self.sync_provider_models(&entry, &executable, &provider)
            .await
    }

    /// 清空插件在本机持久化的全部数据:账号资源、模型目录,以及数据库中的
    /// 模型开关、模型覆盖与账号停用标记。插件保持安装,等同于刚安装、
    /// 尚未添加账号的状态;重新添加账号后会重新同步模型。
    pub async fn clear_data(&self, plugin_id: &str) -> Result<()> {
        let _lifecycle = self.lifecycle(plugin_id).await.write_owned().await;
        // Cleanup is the repair path: unreadable or damaged identity files must
        // not prevent deleting the plugin's data and known settings.
        let (model_ids, account_ids) = match self.inner.state.cleanup_ids(plugin_id).await {
            Ok(ids) => ids,
            Err(error) => {
                tracing::warn!(plugin = plugin_id, %error, "cannot inventory plugin settings before clear; deleting data anyway");
                (Vec::new(), Vec::new())
            }
        };
        self.invalidate_plugin(plugin_id).await;
        let _write = self.lock_model_writes().await;
        self.inner
            .store
            .clear_plugin_settings(&model_ids, &account_ids)
            .await?;
        self.inner.state.clear(plugin_id).await
    }

    async fn invalidate_plugin(&self, plugin_id: &str) {
        let worker = self.inner.workers.lock().await.remove(plugin_id);
        if let Some(worker) = worker {
            if let Err(error) = worker.stop().await {
                tracing::error!(plugin = %plugin_id, %error, "plugin worker stop failed during invalidation");
            }
        }
        self.inner
            .oauth_sessions
            .lock()
            .await
            .retain(|_, session| session.plugin_id != plugin_id);
        let prefix = format!("{plugin_id}/");
        self.inner
            .quota_summaries
            .write()
            .await
            .retain(|key, _| !key.starts_with(&prefix));
        self.inner
            .model_notes
            .write()
            .await
            .retain(|key, _| !key.starts_with(&prefix));
        self.inner
            .resource_locks
            .lock()
            .await
            .retain(|_, lock| Arc::strong_count(lock) > 1);
    }

    async fn descriptor(&self, entry: &PluginEntry, executable: &Path) -> Result<PluginDescriptor> {
        let plugin_id = &entry.manifest.id;
        let settings = self.configured_settings().await?;
        let mut providers = Vec::new();
        for provider in &entry.definition.providers {
            let stored = self.inner.state.models(plugin_id, &provider.id).await?;
            let configured = self
                .provider_configured(plugin_id, provider, &stored, &settings.disabled_accounts)
                .await?;
            let quota_summary = self.quota_summary(plugin_id, &provider.id).await;
            let model_notes = self.model_notes(plugin_id, &provider.id).await;
            let descriptors =
                Self::provider_descriptors(entry, provider, &stored, &settings.overrides)
                    .into_iter()
                    .map(|mut descriptor| {
                        descriptor.enabled = !settings.disabled_models.contains(&descriptor.id);
                        descriptor.quota_summary = quota_summary.clone();
                        descriptor.model_note = model_notes
                            .as_ref()
                            .and_then(|notes| notes.get(&descriptor.model_id))
                            .cloned();
                        descriptor.redact_secrets()
                    })
                    .collect::<Vec<_>>();
            let fast_variants = Self::fast_variant_model_ids(&descriptors);
            providers.push(PluginProviderDescriptor {
                id: provider.id.clone(),
                plugin_id: plugin_id.clone(),
                display_name: provider.display_name.clone(),
                description: provider.description.clone(),
                provider_type: provider.provider_type.clone(),
                resource_type: provider.resource_type.clone(),
                has_models: provider.has_models,
                configured,
                models: descriptors
                    .into_iter()
                    .filter(|descriptor| !fast_variants.contains(&descriptor.model_id))
                    .collect(),
            });
        }
        let mut resources = Vec::new();
        for definition in &entry.definition.resources {
            let records = self
                .inner
                .state
                .resources(plugin_id, &definition.resource_type)
                .await?;
            let views = self
                .present_resources(entry, executable, definition, &records)
                .await;
            resources.push(PluginResourceDescriptor {
                resource_type: definition.resource_type.clone(),
                display_name: definition.display_name.clone(),
                add: definition.add.clone(),
                import: definition.import.clone(),
                actions: definition.actions.clone(),
                can_refresh: definition.can_refresh,
                can_remove: definition.can_remove,
                resources: views,
            });
        }
        Ok(PluginDescriptor {
            id: plugin_id.clone(),
            name: entry.manifest.name.clone(),
            version: entry.manifest.version.clone(),
            author: entry.manifest.author.clone(),
            icon: entry.icon.clone(),
            providers,
            resources,
        })
    }

    async fn present_resources(
        &self,
        entry: &PluginEntry,
        executable: &Path,
        definition: &ResourceDefinition,
        records: &[ResourceRecord],
    ) -> Vec<PluginResourceView> {
        if records.is_empty() {
            return Vec::new();
        }
        let snapshots = records
            .iter()
            .map(|record| record.snapshot(&definition.resource_type))
            .collect::<Vec<_>>();
        let presented = match self.acquire_worker(entry, executable).await {
            Ok(worker) => worker
                .invoke(
                    "resource.present",
                    serde_json::json!({
                        "resourceType": definition.resource_type,
                        "resources": snapshots,
                    }),
                    CancellationToken::new(),
                )
                .await
                .and_then(|value| {
                    serde_json::from_value::<Vec<ResourcePresentation>>(value).map_err(Error::from)
                }),
            Err(error) => Err(error),
        };
        match presented {
            Ok(views) if views.len() == records.len() => records
                .iter()
                .zip(views)
                .map(|(record, view)| PluginResourceView::from_record(record, view))
                .collect(),
            Ok(_) | Err(_) => records
                .iter()
                .map(|record| {
                    PluginResourceView::from_record(
                        record,
                        ResourcePresentation {
                            display_name: record.key.clone(),
                            tier: None,
                            metrics: Vec::new(),
                        },
                    )
                })
                .collect(),
        }
    }

    async fn provider_configured(
        &self,
        plugin_id: &str,
        provider: &ProviderDefinition,
        stored_models: &[StoredModel],
        disabled_accounts: &std::collections::HashSet<String>,
    ) -> Result<bool> {
        if provider.has_models && stored_models.is_empty() {
            return Ok(false);
        }
        match &provider.resource_type {
            Some(resource_type) => Ok(self
                .inner
                .state
                .resources(plugin_id, resource_type)
                .await?
                .iter()
                .any(|record| !disabled_accounts.contains(&record.id))),
            None => Ok(true),
        }
    }

    /// 资源到位后刷新使用该资源类型的 Provider 模型目录;失败只报告不中断。
    async fn sync_provider_models_for_resource(
        &self,
        entry: &PluginEntry,
        executable: &Path,
        resource_type: &str,
    ) -> Option<String> {
        let mut errors = Vec::new();
        for provider in entry.definition.providers.clone() {
            if provider.resource_type.as_deref() != Some(resource_type) || !provider.has_models {
                continue;
            }
            if let Err(error) = self
                .sync_provider_models(entry, executable, &provider)
                .await
            {
                errors.push(format!("{}: {error}", provider.id));
            }
        }
        (!errors.is_empty()).then(|| errors.join("; "))
    }

    async fn sync_provider_models(
        &self,
        entry: &PluginEntry,
        executable: &Path,
        provider: &ProviderDefinition,
    ) -> Result<usize> {
        if !provider.has_models {
            return Err(Error::Config(format!(
                "plugin provider '{}' does not enumerate models",
                provider.id
            )));
        }
        let plugin_id = &entry.manifest.id;
        let selected = match &provider.resource_type {
            Some(resource_type) => Some((
                resource_type,
                self.select_resource(plugin_id, resource_type).await?,
            )),
            None => None,
        };
        let _resource = match &selected {
            Some((_, record)) => Some(self.resource_lock(&record.id).await.lock_owned().await),
            None => None,
        };
        let resource = match selected {
            Some((resource_type, record)) => Some(
                self.find_record(plugin_id, resource_type, &record.id)
                    .await?
                    .snapshot(resource_type),
            ),
            None => None,
        };
        let value = self
            .acquire_worker(entry, executable)
            .await?
            .invoke(
                "models.list",
                serde_json::json!({ "providerId": provider.id, "resource": resource }),
                CancellationToken::new(),
            )
            .await?;
        let definitions = value
            .as_array()
            .ok_or_else(|| Error::Protocol("plugin models.list must return an array".into()))?;
        let mut models = Vec::with_capacity(definitions.len());
        let mut seen = std::collections::HashSet::new();
        for definition in definitions {
            let model = StoredModel::from_definition(definition)?;
            if !seen.insert(model.id.clone()) {
                return Err(Error::Config(format!(
                    "duplicate plugin upstream model ID: '{}'",
                    model.id
                )));
            }
            models.push(model);
        }
        let (_write, mut inventory) = self.lock_model_inventory().await?;
        // Replacement, not first-match lookup: provider ID remains routing metadata.
        inventory.retain(|model| model.plugin_id != *plugin_id || model.provider_id != provider.id);
        inventory.extend(models.iter().map(|model| {
            PluginModelDescriptor::new(
                plugin_id,
                &entry.manifest.name,
                &entry.icon,
                provider,
                model,
            )
        }));
        crate::model::ModelDirectory::new(&self.inner.store.models().await?, &inventory)?;
        self.inner
            .state
            .replace_models(plugin_id, &provider.id, &models)
            .await?;
        Ok(models.len())
    }

    /// 候选账号按稳定 ID 排列;带亲和键(会话 ID)时以哈希
    /// 决定首选,同一会话在候选集不变期间稳定落在同一账号,冷却或停用
    /// 的账号被排除后自然漂移。返回顺序即同一次请求故障转移的尝试顺序。
    async fn select_resources(
        &self,
        plugin_id: &str,
        resource_type: &str,
        affinity: Option<&str>,
    ) -> Result<Vec<ResourceRecord>> {
        let disabled_accounts = self.inner.store.disabled_plugin_accounts().await?;
        let records = self.inner.state.resources(plugin_id, resource_type).await?;
        let active_records: Vec<_> = records
            .into_iter()
            .filter(|record| !disabled_accounts.contains(&record.id))
            .collect();
        if active_records.is_empty() {
            return Err(Error::Provider(format!(
                "plugin '{plugin_id}' has no enabled '{resource_type}' resource; enable or add one first"
            )));
        }
        let mut ready_records =
            selection::order_candidates(&active_records, super::state::now_ms());
        if ready_records.is_empty() {
            return Err(Error::Provider(format!(
                "all enabled accounts for plugin '{plugin_id}' are currently cooling or rate-limited"
            )));
        }
        let turn = if affinity.is_none() {
            self.inner
                .rr_counter
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        } else {
            0
        };
        selection::rotate_candidates(&mut ready_records, affinity, turn);
        Ok(ready_records)
    }

    async fn select_resource(
        &self,
        plugin_id: &str,
        resource_type: &str,
    ) -> Result<ResourceRecord> {
        let mut candidates = self
            .select_resources(plugin_id, resource_type, None)
            .await?;
        Ok(candidates.remove(0))
    }

    async fn find_record(
        &self,
        plugin_id: &str,
        resource_type: &str,
        resource_id: &str,
    ) -> Result<ResourceRecord> {
        self.inner
            .state
            .resources(plugin_id, resource_type)
            .await?
            .into_iter()
            .find(|record| record.id == resource_id)
            .ok_or_else(|| Error::RunNotFound(format!("plugin resource {resource_id}")))
    }

    /// 仅测试用:直接写入资源记录,绕过插件工作进程;返回 key → id 映射。
    #[cfg(test)]
    async fn seed_resources(
        &self,
        plugin_id: &str,
        resource_type: &str,
        drafts: Vec<ResourceDraft>,
    ) -> HashMap<String, String> {
        self.inner
            .state
            .upsert_resources(plugin_id, resource_type, drafts)
            .await
            .unwrap();
        self.inner
            .state
            .resources(plugin_id, resource_type)
            .await
            .unwrap()
            .into_iter()
            .map(|record| (record.key, record.id))
            .collect()
    }

    /// 仅测试用:把账号置入指定时长的冷却。
    #[cfg(test)]
    async fn cool_account(
        &self,
        plugin_id: &str,
        resource_type: &str,
        resource_id: &str,
        retry_in_ms: i64,
    ) {
        let patch = ResourcePatch {
            private_data: None,
            state: Some(crate::plugin::state::ResourceStateInput::Cooling {
                retry_at_ms: Some(now_ms() + retry_in_ms),
                message: None,
            }),
        };
        let record = self
            .find_record(plugin_id, resource_type, resource_id)
            .await
            .unwrap();
        self.inner
            .state
            .apply_patch(plugin_id, resource_type, &record, patch)
            .await
            .unwrap();
    }

    async fn update_session(
        &self,
        session_id: &str,
        session: Option<serde_json::Value>,
        poll_interval_ms: Option<i64>,
    ) {
        let mut sessions = self.inner.oauth_sessions.lock().await;
        if let Some(state) = sessions.get_mut(session_id) {
            if let Some(session) = session {
                state.session = session;
            }
            if let Some(interval) = poll_interval_ms {
                state.poll_interval_ms = interval;
            }
        }
    }

    fn executable(&self) -> Result<std::path::PathBuf> {
        self.inner
            .runtime
            .executable()
            .ok_or_else(|| Error::Config("plugin runtime is not ready".into()))
    }

    async fn ensure_entries(&self, executable: &Path) -> Result<()> {
        if self.inner.entries.read().await.is_some() {
            return Ok(());
        }
        let loaded = self.inner.catalog.entries(executable).await?;
        let mut entries = self.inner.entries.write().await;
        if entries.is_none() {
            *entries = Some(loaded);
        }
        Ok(())
    }

    async fn entries(&self, executable: &Path) -> Result<Vec<PluginEntry>> {
        self.ensure_entries(executable).await?;
        Ok(self
            .inner
            .entries
            .read()
            .await
            .as_ref()
            .expect("entries ensured")
            .clone())
    }

    async fn find_entry(&self, executable: &Path, plugin_id: &str) -> Result<PluginEntry> {
        self.ensure_entries(executable).await?;
        let entries = self.inner.entries.read().await;
        entries
            .as_ref()
            .and_then(|entries| entries.iter().find(|entry| entry.manifest.id == plugin_id))
            .cloned()
            .ok_or_else(|| Error::RunNotFound(format!("plugin {plugin_id}")))
    }

    /// Worker 准入与创建在同一把锁内完成。`shutdown` 已排空 Worker 表后,
    /// 任何新调用在这里被拒绝,不会重新创建 Worker。
    async fn acquire_worker(
        &self,
        entry: &PluginEntry,
        executable: &Path,
    ) -> Result<Arc<PluginWorker>> {
        let mut workers = self.inner.workers.lock().await;
        if self.inner.stopped.load(Ordering::Acquire) {
            return Err(Error::Cancelled);
        }
        Ok(workers
            .entry(entry.manifest.id.clone())
            .or_insert_with(|| {
                Arc::new(PluginWorker::new(
                    entry,
                    executable.to_path_buf(),
                    self.inner.catalog.loader().clone(),
                    self.inner.store.clone(),
                ))
            })
            .clone())
    }
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OAuth2Begin {
    session: serde_json::Value,
    user_code: String,
    verification_url: String,
    #[serde(default)]
    verification_url_complete: Option<String>,
    expires_at_ms: i64,
    poll_interval_ms: i64,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OAuth2AuthorizationCodeBegin {
    session: serde_json::Value,
    authorization_url: String,
    expires_at_ms: i64,
    #[serde(default)]
    poll_interval_ms: Option<i64>,
}

fn oauth_random_secret() -> String {
    let first = uuid::Uuid::new_v4();
    let second = uuid::Uuid::new_v4();
    let mut bytes = [0_u8; 32];
    bytes[..16].copy_from_slice(first.as_bytes());
    bytes[16..].copy_from_slice(second.as_bytes());
    URL_SAFE_NO_PAD.encode(bytes)
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "kebab-case", tag = "status")]
enum OAuth2Poll {
    #[serde(rename_all = "camelCase")]
    Pending {
        #[serde(default)]
        session: Option<serde_json::Value>,
    },
    #[serde(rename_all = "camelCase")]
    SlowDown {
        #[serde(default)]
        session: Option<serde_json::Value>,
    },
    #[serde(rename_all = "camelCase")]
    Completed { resources: Vec<ResourceDraft> },
    #[serde(rename_all = "camelCase")]
    Denied {
        #[serde(default)]
        message: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Failed { message: String },
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ImportParseResult {
    resources: Vec<ResourceDraft>,
    #[serde(default)]
    warnings: Vec<String>,
}

fn quota_key(plugin_id: &str, resource_type: &str) -> String {
    format!("{plugin_id}/{resource_type}")
}

fn notes_key(plugin_id: &str, provider_id: &str) -> String {
    format!("{plugin_id}/{provider_id}")
}

fn find_provider<'a>(entry: &'a PluginEntry, provider_id: &str) -> Result<&'a ProviderDefinition> {
    entry
        .definition
        .providers
        .iter()
        .find(|provider| provider.id == provider_id)
        .ok_or_else(|| {
            Error::RunNotFound(format!(
                "plugin '{}' provider {provider_id}",
                entry.manifest.id
            ))
        })
}

fn find_resource<'a>(
    entry: &'a PluginEntry,
    resource_type: &str,
) -> Result<&'a ResourceDefinition> {
    entry
        .definition
        .resources
        .iter()
        .find(|resource| resource.resource_type == resource_type)
        .ok_or_else(|| {
            Error::RunNotFound(format!(
                "plugin '{}' resource type {resource_type}",
                entry.manifest.id
            ))
        })
}

// 测试辅助函数,置于 tests 模块之前以避免 items-after-test-module 告警。
#[cfg(test)]
fn ids(records: &[ResourceRecord]) -> Vec<&str> {
    records.iter().map(|record| record.id.as_str()).collect()
}

#[cfg(test)]
fn pro_draft(id: &str) -> ResourceDraft {
    ResourceDraft {
        key: id.to_owned(),
        private_data: serde_json::json!({"quota": {"planLabel": "Pro"}}),
        state: None,
    }
}

#[cfg(test)]
fn free_draft(id: &str) -> ResourceDraft {
    ResourceDraft {
        key: id.to_owned(),
        private_data: serde_json::json!({}),
        state: None,
    }
}

#[cfg(all(test, unix))]
impl PluginRegistry {
    /// Test-only: put a real long-lived child into the production worker map.
    /// Returns the unique sleep image path so an App test can find that exact
    /// OS process without reading worker-internal fields.
    #[cfg(test)]
    pub(crate) async fn attach_fake_worker_for_test(
        &self,
        root: &Path,
        plugin_id: &str,
    ) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let marker = root.join(format!("{plugin_id}-tail"));
        std::fs::write(&marker, "").unwrap();
        let executable = root.join(format!("{plugin_id}.sh"));
        std::fs::write(
            &executable,
            format!("#!/bin/sh\nexec /usr/bin/tail -f '{}'\n", marker.display()),
        )
        .unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(root.join("unused.ts"), "// unused\n").unwrap();
        let loader = super::definition::PluginDefinitionLoader::for_test(root).unwrap();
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
        let worker = Arc::new(PluginWorker::new(
            &entry,
            executable,
            loader,
            self.inner.store.clone(),
        ));
        // Spawn the child and settle the probe invocation immediately; the
        // child outlives the receiver because it never reads stdin.
        let _probe = worker
            .invoke_streaming(
                "test",
                serde_json::Value::Null,
                CancellationToken::new(),
                None,
            )
            .await
            .expect("fake plugin worker invocation");
        self.inner
            .workers
            .lock()
            .await
            .insert(plugin_id.to_owned(), worker);
        marker
    }
}

#[cfg(test)]
#[path = "../tests/unit/plugin/registry.rs"]
mod tests;
