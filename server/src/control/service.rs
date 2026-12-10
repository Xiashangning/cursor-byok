//! ControlService: shared control state for models, calls, storage, and settings.
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::{
    control::auth::{AccessToken, AccessTokenSource},
    local_app::CursorHarness,
    model::{
        LlmCallRequest, LlmCallResponseChunk, LlmCallSummary, ModelConfig, ModelConfigInput,
        Overview,
    },
    plugin::{PluginRegistry, PluginRuntime},
    provider::Provider,
    store::{
        AppApiSettings, CommitMode, CommitSettings, DesktopSettings, ImageGenerationSettings,
        ImageGenerationSettingsInput, PortSettingsPatch, ProxySettings, ProxySettingsInput, Store,
        TabSettings,
    },
    Error, Result,
};

#[derive(Clone)]
pub struct ControlService {
    pub(super) store: Store,
    pub(super) cursor_harness: CursorHarness,
    pub(super) provider: Arc<dyn Provider>,
    pub(super) plugin_runtime: PluginRuntime,
    pub(super) plugins: PluginRegistry,
    pub(super) clients: crate::network::NetworkClients,
    /// This instance's application data root. Maintenance cache paths are
    /// derived from here, never from the process-wide HOME/data-dir defaults.
    pub(super) data_root: PathBuf,
    access_token: AccessToken,
    /// Set when `CURSOR_LISTEN_ADDR` fixed the service port. The saved
    /// `service_port` cannot take effect in that process, so the API reports
    /// the fixed value and rejects writes instead of accepting a no-op.
    fixed_service_port: Option<u16>,
    pub(super) model_tests: Arc<Mutex<BTreeMap<String, CancellationToken>>>,
    /// Per-service rendezvous immediately before entering Commit's write boundary.
    #[cfg(test)]
    pub(super) commit_save_barrier: Option<Arc<tokio::sync::Barrier>>,
    #[cfg(test)]
    pub(super) commit_resolved_barrier: Option<Arc<tokio::sync::Barrier>>,
}

#[derive(Clone, Debug, Serialize)]
pub struct AccessTokenView {
    pub token: String,
    pub source: AccessTokenSource,
}

#[derive(Clone, Debug, Serialize)]
pub struct PortSettingsView {
    pub proxy_port: u16,
    pub service_port: u16,
    /// Only serialized when true so the default response stays the historical
    /// `{proxy_port, service_port}` shape.
    #[serde(skip_serializing_if = "is_false")]
    pub service_port_fixed: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Clone, Debug, Serialize)]
pub struct CallDetail {
    pub call: LlmCallSummary,
    pub request: Option<LlmCallRequest>,
    pub response_chunks: Vec<LlmCallResponseChunk>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub struct ObservabilitySettings {
    pub detailed: bool,
}

/// 本地存储占用：数据库文件、维护缓存与受控数据根占用。
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct StorageStatistics {
    /// 数据库文件占用（页数 × 页大小）。
    pub bytes: i64,
    /// 本地缓存占用：网页抓取结果。
    pub cache_bytes: i64,
    /// `StorageStatistics` 的第三项：与完整清空共用同一份受控 direct-child
    /// 清单的数据根占用，不含数据库、plugins 与 CA。
    pub total_bytes: i64,
}

/// 手动触发的存储清理结果。
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct StorageCleanup {
    /// 清理后的存储占用。
    pub storage: StorageStatistics,
    /// 本次释放的字节数：数据库文件减少量与已删除缓存之和。
    pub freed_bytes: i64,
}

impl ControlService {
    pub fn new(
        store: Store,
        provider: Arc<dyn Provider>,
        plugin_runtime: PluginRuntime,
        plugins: PluginRegistry,
        clients: crate::network::NetworkClients,
        access_token: AccessToken,
        fixed_service_port: Option<u16>,
    ) -> Result<Self> {
        let mut service = Self::assemble(
            store,
            provider,
            plugin_runtime,
            plugins,
            clients,
            access_token,
            crate::config::managed_data_dir()?,
        );
        service.fixed_service_port = fixed_service_port;
        Ok(service)
    }

    pub fn at(
        store: Store,
        provider: Arc<dyn Provider>,
        plugin_runtime: PluginRuntime,
        plugins: PluginRegistry,
        clients: crate::network::NetworkClients,
        access_token: AccessToken,
        data_root: std::path::PathBuf,
    ) -> Self {
        Self::assemble(
            store,
            provider,
            plugin_runtime,
            plugins,
            clients,
            access_token,
            data_root,
        )
    }

    fn assemble(
        store: Store,
        provider: Arc<dyn Provider>,
        plugin_runtime: PluginRuntime,
        plugins: PluginRegistry,
        clients: crate::network::NetworkClients,
        access_token: AccessToken,
        data_root: std::path::PathBuf,
    ) -> Self {
        let cursor_harness = CursorHarness::at(store.clone(), data_root.clone());
        Self {
            cursor_harness,
            store,
            provider,
            plugin_runtime,
            plugins,
            clients,
            access_token,
            data_root,
            fixed_service_port: None,
            model_tests: super::connectivity::new_model_tests_registry(),
            #[cfg(test)]
            commit_save_barrier: None,
            #[cfg(test)]
            commit_resolved_barrier: None,
        }
    }

    #[cfg(test)]
    pub(super) fn set_fixed_service_port(&mut self, port: u16) {
        self.fixed_service_port = Some(port);
    }

    pub fn access_token(&self) -> &AccessToken {
        &self.access_token
    }

    pub async fn regenerate_access_token(&self) -> Result<AccessTokenView> {
        let token = self.access_token.regenerate(&self.store).await?;
        Ok(AccessTokenView {
            token,
            source: self.access_token.source(),
        })
    }

    pub fn access_token_view(&self) -> AccessTokenView {
        AccessTokenView {
            token: self.access_token.current(),
            source: self.access_token.source(),
        }
    }

    pub fn cursor_harness(&self) -> &CursorHarness {
        &self.cursor_harness
    }

    pub async fn models(&self) -> Result<Vec<ModelConfig>> {
        self.store.models().await
    }

    pub async fn overview(
        &self,
        start_ms: Option<i64>,
        end_ms: Option<i64>,
        model_hashes: Option<&str>,
        bucket_ms: Option<i64>,
        timezone_offset_minutes: Option<i32>,
    ) -> Result<Overview> {
        self.store
            .overview(
                start_ms,
                end_ms,
                model_hashes,
                bucket_ms,
                timezone_offset_minutes,
            )
            .await
    }

    pub async fn create_models(&self, models: &[ModelConfigInput]) -> Result<Vec<ModelConfig>> {
        let _write = self.plugins.lock_model_writes().await;
        self.store
            .create_models_checked(models, &self.plugins.all_models().await?)
            .await
    }

    pub async fn reorder_models(&self, model_hashes: &[String]) -> Result<Vec<ModelConfig>> {
        self.store.reorder_models(model_hashes).await
    }

    pub async fn delete_model(&self, model_hash: &str) -> Result<()> {
        self.store.delete_model(model_hash).await
    }

    pub async fn update_model(
        &self,
        model_hash: &str,
        input: &ModelConfigInput,
    ) -> Result<ModelConfig> {
        let mut input = input.clone();
        let existing = self
            .store
            .model(model_hash)
            .await?
            .ok_or_else(|| Error::RunNotFound(format!("model {model_hash}")))?;
        if input.api_key == crate::model::REDACTED_SECRET {
            input.api_key = existing.api_key;
        }
        restore_redacted_headers(&mut input.custom_headers, &existing.custom_headers);
        let _write = self.plugins.lock_model_writes().await;
        self.store
            .update_model_checked(model_hash, &input, &self.plugins.all_models().await?)
            .await
    }

    /// 分组设置整批保存:读现有配置 → 只合并用户编辑字段 → 占位符密钥回填 →
    /// 统一归一校验 → 单事务全部生效或整体回滚。响应保持脱敏。
    pub async fn update_model_group(
        &self,
        edits: &[crate::model::ModelGroupEdit],
    ) -> Result<Vec<ModelConfig>> {
        let _write = self.plugins.lock_model_writes().await;
        let models = self
            .store
            .update_models_group(edits, &self.plugins.all_models().await?)
            .await?;
        Ok(models)
    }

    pub async fn duplicate_model(
        &self,
        model_hash: &str,
        display_name: String,
        sort_order: i64,
    ) -> Result<ModelConfig> {
        let existing = self
            .store
            .model(model_hash)
            .await?
            .ok_or_else(|| Error::RunNotFound(format!("model {model_hash}")))?;
        let mut input = existing.into_input();
        input.display_name = display_name;
        input.sort_order = sort_order;
        input.model_id.clear();
        Ok(self.create_models(&[input]).await?.remove(0))
    }

    /// Calls 列表只返回真实 provider 调用;没有独立 trace 行需要合并。
    pub async fn calls(&self, limit: i64) -> Result<Vec<LlmCallSummary>> {
        self.store.llm_calls(limit).await
    }

    /// 详情只有 provider 调用、请求快照与响应分片;不存在 Cursor trace 分支。
    pub async fn call(&self, call_id: &str) -> Result<CallDetail> {
        let call = self
            .store
            .llm_call(call_id)
            .await?
            .ok_or_else(|| Error::RunNotFound(format!("call {call_id}")))?;
        Ok(CallDetail {
            request: self.store.llm_call_request(call_id).await?,
            response_chunks: self.store.llm_call_chunks(call_id).await?,
            call,
        })
    }

    pub async fn observability(&self) -> Result<ObservabilitySettings> {
        Ok(ObservabilitySettings {
            detailed: self.store.detailed_logging().await?,
        })
    }

    pub async fn set_observability(
        &self,
        settings: ObservabilitySettings,
    ) -> Result<ObservabilitySettings> {
        self.store.set_detailed_logging(settings.detailed).await?;
        Ok(settings)
    }

    pub async fn ports(&self) -> Result<PortSettingsView> {
        let settings = self.store.port_settings().await?;
        Ok(PortSettingsView {
            proxy_port: settings.proxy_port,
            service_port: self.fixed_service_port.unwrap_or(settings.service_port),
            service_port_fixed: self.fixed_service_port.is_some(),
        })
    }

    pub async fn patch_ports(&self, patch: PortSettingsPatch) -> Result<PortSettingsView> {
        if self.fixed_service_port.is_some() && patch.service_port.is_some() {
            return Err(Error::Config(
                "service_port is fixed by CURSOR_LISTEN_ADDR in this process; change the environment variable to use a different port".into(),
            ));
        }
        if patch.service_port == Some(0) {
            return Err(Error::Config(
                "service_port must be between 1 and 65535".into(),
            ));
        }
        self.store.patch_port_settings(patch).await?;
        self.ports().await
    }

    pub async fn statistics_storage(&self) -> Result<StorageStatistics> {
        Ok(StorageStatistics {
            bytes: self.store.database_bytes().await?,
            cache_bytes: crate::search::cache_bytes(&self.data_root)? as i64,
            total_bytes: crate::maintenance::reset_scope_bytes(&self.data_root)? as i64,
        })
    }

    /// 在线 cleanup 只清可再生成的详细 payload 与当前实例数据根下的本地缓存;
    /// `llm_calls` 汇总、路由投影、worktree ownership、模型与应用设置全部保留。
    pub async fn clean_storage(&self) -> Result<StorageCleanup> {
        let database = self.store.clean_database().await?;
        let freed_cache = crate::search::clear_caches(&self.data_root)? as i64;
        Ok(StorageCleanup {
            storage: StorageStatistics {
                bytes: database.bytes,
                cache_bytes: crate::search::cache_bytes(&self.data_root)? as i64,
                total_bytes: crate::maintenance::reset_scope_bytes(&self.data_root)? as i64,
            },
            freed_bytes: database.freed_bytes + freed_cache,
        })
    }

    pub async fn proxy_settings(&self) -> Result<ProxySettings> {
        self.store.proxy_settings().await
    }

    pub async fn set_proxy_settings(&self, settings: ProxySettingsInput) -> Result<ProxySettings> {
        let settings = self.cursor_harness.set_proxy_settings(settings).await?;
        self.clients.invalidate().await;
        Ok(settings)
    }

    pub async fn replace_proxy_settings(
        &self,
        settings: ProxySettingsInput,
    ) -> Result<ProxySettings> {
        let settings = self.cursor_harness.replace_proxy_settings(settings).await?;
        self.clients.invalidate().await;
        Ok(settings)
    }

    pub async fn tab_settings(&self) -> Result<TabSettings> {
        self.store.tab_settings().await
    }

    pub async fn set_tab_settings(&self, settings: TabSettings) -> Result<TabSettings> {
        self.cursor_harness.set_tab_settings(settings).await
    }

    pub async fn image_generation_settings(&self) -> Result<ImageGenerationSettings> {
        self.store.image_generation_settings().await
    }

    pub async fn set_image_generation_settings(
        &self,
        settings: ImageGenerationSettingsInput,
    ) -> Result<ImageGenerationSettings> {
        self.store.set_image_generation_settings(settings).await
    }
    pub async fn desktop_settings(&self) -> Result<DesktopSettings> {
        self.store.desktop_settings().await
    }

    pub async fn app_api_settings(&self) -> Result<AppApiSettings> {
        self.store.app_api_settings().await
    }

    pub async fn set_app_api_settings(&self, settings: AppApiSettings) -> Result<AppApiSettings> {
        self.store.set_app_api_settings(settings).await
    }

    pub async fn set_desktop_settings(&self, settings: DesktopSettings) -> Result<()> {
        self.store.set_desktop_settings(settings).await
    }

    pub async fn commit_settings(&self) -> Result<CommitSettings> {
        self.store.commit_settings().await
    }

    /// Single save entry. Snapshot the plugin catalog before the store lock:
    /// plugin cleanup takes lifecycle locks before store writes. Built-in
    /// resolution and persistence share the model mutation write boundary.
    pub async fn set_commit_settings(&self, settings: CommitSettings) -> Result<CommitSettings> {
        #[cfg(test)]
        if let Some(barrier) = &self.commit_save_barrier {
            barrier.wait().await;
            barrier.wait().await;
        }
        let plugin_models = if settings.mode == CommitMode::Custom {
            self.plugins.configured_models().await?
        } else {
            Vec::new()
        };
        let _write = self.store.writes.lock().await;
        let settings = match settings.mode {
            CommitMode::Direct => settings,
            CommitMode::Custom => {
                let models = self.store.models().await?;
                let directory = crate::model::ModelDirectory::new(&models, &plugin_models)?;
                let selection = crate::store::resolve_commit_model(&directory, &settings.model_id)?;
                CommitSettings {
                    mode: settings.mode,
                    model_id: selection.id().to_owned(),
                    parameters: selection.parameters().clone(),
                    prompt: settings.prompt,
                    prompt_locale: settings.prompt_locale,
                }
            }
        };
        #[cfg(test)]
        if let Some(barrier) = &self.commit_resolved_barrier {
            barrier.wait().await;
            barrier.wait().await;
        }
        self.store.write_commit_settings(settings).await
    }
}

/// 控制 API 会把已保存的敏感头值替换为 REDACTED_SECRET 占位符;更新时占位符
/// 视为「未修改」,从现有配置回填(头名按 HTTP 语义大小写不敏感),空串视为
/// 「清除」。非敏感头原样往返,用户在编辑器里的增删直接生效。返回回填的头数量。
pub(super) fn restore_redacted_headers(
    next: &mut serde_json::Value,
    previous: &serde_json::Value,
) -> usize {
    let (Some(next), Some(previous)) = (next.as_object_mut(), previous.as_object()) else {
        return 0;
    };
    let mut restored = 0;
    for (name, value) in next.iter_mut() {
        if !crate::model::is_sensitive_header(name)
            || value.as_str() != Some(crate::model::REDACTED_SECRET)
        {
            continue;
        }
        if let Some(previous_value) = previous
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value)
        {
            *value = previous_value.clone();
            restored += 1;
        }
    }
    restored
}

pub(super) fn empty_json_object_ref() -> &'static serde_json::Value {
    static EMPTY: std::sync::OnceLock<serde_json::Value> = std::sync::OnceLock::new();
    EMPTY.get_or_init(|| serde_json::json!({}))
}

#[cfg(test)]
#[path = "../tests/unit/control/service.rs"]
mod tests;
