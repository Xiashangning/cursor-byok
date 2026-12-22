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
    model::{LlmCallRequest, LlmCallResponseChunk, LlmCallSummary, ModelConfig, Overview},
    plugin::{PluginRegistry, PluginRuntime},
    provider::Provider,
    store::{
        AppApiSettings, CommitSettings, DesktopSettings, ImageGenerationSettings,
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

    /// Concrete model catalog owner for gated built-in saves and read composition.
    pub(crate) fn catalog(&self) -> crate::model_catalog::ModelCatalog {
        crate::model_catalog::ModelCatalog::new(self.store.clone(), self.plugins.clone())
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
}

#[cfg(test)]
#[path = "../tests/unit/control/service.rs"]
mod tests;
