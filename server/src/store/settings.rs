//! Persists application settings.
use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::Result;

use super::Store;

const PORT_SETTINGS_KEY: &str = "network_ports";
const PROXY_SETTINGS_KEY: &str = "outbound_proxy";
const TAB_SETTINGS_KEY: &str = "cursor_tab";
const DESKTOP_SETTINGS_KEY: &str = "desktop_lifecycle";
const COMMIT_SETTINGS_KEY: &str = "commit_settings";
const CURSOR_TAKEOVER_ENABLED_KEY: &str = "cursor_takeover_enabled";
const DISABLED_PLUGIN_MODELS_KEY: &str = "disabled_plugin_models";
const DISABLED_PLUGIN_ACCOUNTS_KEY: &str = "disabled_plugin_accounts";
const ACCESS_TOKEN_KEY: &str = "access_token";
const PLUGIN_MODEL_OVERRIDES_KEY: &str = "plugin_model_overrides";
const APP_API_SETTINGS_KEY: &str = "app_api";
const IMAGE_GENERATION_SETTINGS_KEY: &str = "image_generation";

/// Embedded default system prompts for commit message generation.
pub const DEFAULT_COMMIT_PROMPT_ZH_CN: &str = include_str!("../../prompt/cursor/commit/zh-CN.md");
pub const DEFAULT_COMMIT_PROMPT_EN_US: &str = include_str!("../../prompt/cursor/commit/en-US.md");

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct PortSettings {
    pub proxy_port: u16,
    pub service_port: u16,
}

/// Only explicitly supplied fields are written; zero `proxy_port` requests a
/// random port, while `service_port=0` is rejected by the control API because
/// the service port must be a real bindable port.
#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortSettingsPatch {
    #[serde(default, deserialize_with = "deserialize_port")]
    pub proxy_port: Option<u16>,
    #[serde(default, deserialize_with = "deserialize_port")]
    pub service_port: Option<u16>,
}

fn deserialize_port<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<u16>, D::Error> {
    u16::deserialize(deserializer).map(Some)
}

/// 本机 Agent 管理 API（/byok/app/v1）开关；鉴权复用控制 API 访问令牌。
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct AppApiSettings {
    pub enabled: bool,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxyMode {
    #[default]
    Default,
    Custom,
}

impl ProxyMode {
    pub fn is_custom(self) -> bool {
        self == Self::Custom
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TabMode {
    #[default]
    Direct,
    Custom,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct TabSettings {
    pub mode: TabMode,
    pub address: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct ImageGenerationSettingsInput {
    pub base_url: String,
    pub model: String,
    pub api_key: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct ImageGenerationSettings {
    pub base_url: String,
    pub model: String,
    pub api_key: String,
}

impl ImageGenerationSettings {
    pub fn enabled(&self) -> bool {
        !self.base_url.is_empty() && !self.model.is_empty() && !self.api_key.is_empty()
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(crate) struct ImageGenerationSettingsSecret {
    pub(crate) base_url: String,
    pub(crate) model: String,
    pub(crate) api_key: String,
}

impl ImageGenerationSettingsSecret {
    pub(crate) fn enabled(&self) -> bool {
        !self.base_url.is_empty() && !self.model.is_empty() && !self.api_key.is_empty()
    }
    fn from_input(input: ImageGenerationSettingsInput) -> Result<Self> {
        let base_url = input.base_url.trim().trim_end_matches('/').to_owned();
        let model = input.model.trim().to_owned();
        let api_key = input.api_key.trim().to_owned();
        if base_url.is_empty() && model.is_empty() && api_key.is_empty() {
            return Ok(Self::default());
        }
        let parsed = url::Url::parse(&base_url).map_err(|error| {
            crate::Error::Config(format!("invalid image generation server address: {error}"))
        })?;
        if !matches!(parsed.scheme(), "http" | "https")
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.host_str().is_none()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            return Err(crate::Error::Config("image generation server address must be an http(s) base URL without a query or fragment".into()));
        }
        if model.is_empty() || api_key.is_empty() {
            return Err(crate::Error::Config(
                "image generation model and API key are required".into(),
            ));
        }
        Ok(Self {
            base_url,
            model,
            api_key,
        })
    }

    fn view(&self) -> ImageGenerationSettings {
        ImageGenerationSettings {
            base_url: self.base_url.clone(),
            model: self.model.clone(),
            api_key: if self.api_key.is_empty() {
                String::new()
            } else {
                crate::model::REDACTED_SECRET.into()
            },
        }
    }
}
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct DesktopSettings {
    #[serde(default)]
    pub silent_start: bool,
    #[serde(default = "default_true")]
    pub show_dock_icon: bool,
    /// UI theme id. The frontend owns the valid ids; persisting the string
    /// keeps an unknown future value from breaking the desktop startup read.
    #[serde(default = "default_theme")]
    pub theme: String,
    /// UI locale preference: `system`, `zh-CN`, or `en-US`. The frontend owns
    /// validation; the server only injects the startup value into the page.
    #[serde(default = "default_locale")]
    pub locale: String,
}

impl Default for DesktopSettings {
    fn default() -> Self {
        Self {
            silent_start: false,
            show_dock_icon: true,
            theme: default_theme(),
            locale: default_locale(),
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_theme() -> String {
    "default-dark".into()
}

fn default_locale() -> String {
    "system".into()
}

impl TabSettings {
    pub fn service_url(&self) -> Option<&str> {
        match self.mode {
            TabMode::Direct => None,
            TabMode::Custom => Some(&self.address),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub enum CommitPromptLocale {
    #[default]
    #[serde(rename = "zh-CN")]
    ZhCn,
    #[serde(rename = "en-US")]
    EnUs,
}

impl CommitPromptLocale {
    pub fn default_prompt(self) -> &'static str {
        match self {
            Self::ZhCn => DEFAULT_COMMIT_PROMPT_ZH_CN.trim(),
            Self::EnUs => DEFAULT_COMMIT_PROMPT_EN_US.trim(),
        }
    }
}

/// Commit destination. The mode is the only source of truth: an empty or
/// non-empty `model_id` never selects a destination, and TAB settings are not
/// consulted. A stored `Public` or `ThirdParty` row is rejected, not migrated.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CommitMode {
    /// 直连: forward the original Cursor RPC to the Cursor upstream.
    #[default]
    Direct,
    /// 自定义: generate locally through an explicitly selected configured
    /// model. Built-in and plugin models are both eligible.
    Custom,
}

/// User preferences for Git commit message generation.
///
/// `mode` decides where the request goes. `model_id` and `parameters` are used
/// only by `custom`; `direct` persists them empty so a stale selection cannot
/// silently become a destination.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct CommitSettings {
    #[serde(default)]
    pub mode: CommitMode,
    #[serde(default)]
    pub parameters: crate::model::SelectionParameters,
    #[serde(default)]
    pub model_id: String,
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub prompt_locale: CommitPromptLocale,
}

impl CommitSettings {
    #[cfg(any(test, feature = "test-support"))]
    pub fn is_direct(&self) -> bool {
        self.mode == CommitMode::Direct
    }

    pub fn effective_prompt(&self) -> &str {
        let trimmed = self.prompt.trim();
        if trimmed.is_empty() {
            self.prompt_locale.default_prompt()
        } else {
            trimmed
        }
    }
}

/// Resolves the `custom` Commit destination against one model directory.
///
/// The directory already encodes "configured and enabled": built-ins come from
/// `model_configs`, plugins from `PluginRegistry::configured_models()`, which
/// drops unconfigured providers and explicitly disabled plugin models. Plugin
/// descriptors carry `enabled == true` unconditionally, so their presence in
/// this directory — never that flag — is the availability signal.
///
/// Both production entry points (saving settings and generating a message) use
/// this, so a persisted selection cannot become a destination the other side
/// would have refused.
pub(crate) fn resolve_commit_model(
    directory: &crate::model::ModelDirectory,
    key: &str,
) -> Result<crate::model::ModelSelection> {
    let key = key.trim();
    if key.is_empty() {
        return Err(crate::Error::Config(
            "custom commit mode requires an explicitly selected model".into(),
        ));
    }
    let (id, parts) = match directory.resolve(key) {
        crate::model::Resolution::Matched { id, parts } => (id, parts),
        crate::model::Resolution::Ambiguous { candidates } => {
            return Err(crate::Error::Config(format!(
                "commit model '{key}' is ambiguous; use one of the model IDs: {}",
                candidates.join(", ")
            )))
        }
        crate::model::Resolution::NotFound => {
            return Err(crate::Error::Config(format!(
                "commit model '{key}' is not configured or is disabled"
            )))
        }
    };
    directory.require_available(&id)?;
    Ok(crate::model::ModelSelection::matched(directory, id, parts))
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct ProxySettingsInput {
    pub mode: ProxyMode,
    pub address: String,
    pub auth_enabled: bool,
    pub username: String,
    pub password: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ProxySettings {
    pub mode: ProxyMode,
    pub address: String,
    pub auth_enabled: bool,
    pub username: String,
    pub has_password: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(crate) struct ProxySettingsSecret {
    pub mode: ProxyMode,
    pub address: String,
    pub auth_enabled: bool,
    pub username: String,
    pub password: String,
}

/// 用户对单个插件模型的手工覆盖;归一后空值/None 表示恢复插件默认。
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginModelOverride {
    pub display_name: Option<String>,
    pub tooltip: Option<String>,
    /// 归一后只有 None 或非空轴;显式 `[]` 不落库。
    pub effort_options: Option<Vec<String>>,
    pub context_options: Option<Vec<String>>,
    pub max_output_tokens: Option<u64>,
    pub default_effort: Option<String>,
    pub default_context: Option<String>,
    /// Upstream model id selected for Fast requests; None disables Fast support.
    pub fast_model_id: Option<String>,
    /// Explicit image-input capability; None keeps the plugin declaration.
    pub supports_images: Option<bool>,
    pub custom_headers_enabled: Option<bool>,
    pub custom_headers: Option<std::collections::HashMap<String, String>>,
    pub extra_params_enabled: Option<bool>,
    pub extra_params: Option<serde_json::Value>,
}

impl PluginModelOverride {
    /// 非 Effort 字段去空白,空值表示无覆盖;Effort 显式空轴重置轴与默认。
    /// 全部字段未指定时删除覆盖条目。
    pub fn normalized(self) -> Self {
        let text = |value: Option<String>| {
            value
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
        };
        let text_lower = |value: Option<String>| {
            value
                .map(|value| value.trim().to_ascii_lowercase())
                .filter(|value| !value.is_empty())
        };
        let options = |values: Option<Vec<String>>| {
            values
                .map(|values| {
                    values
                        .into_iter()
                        .map(|value| value.trim().to_ascii_lowercase())
                        .filter(|value| !value.is_empty())
                        .collect::<Vec<_>>()
                })
                .filter(|values| !values.is_empty())
        };
        // 显式 [] 是控制面的清空信号;即使带默认值也一并重置。
        let (effort_options, default_effort) = crate::model::normalize_plugin_effort_override(
            self.effort_options,
            self.default_effort,
        );
        Self {
            display_name: text(self.display_name),
            tooltip: text(self.tooltip),
            effort_options,
            context_options: options(self.context_options),
            max_output_tokens: self.max_output_tokens.filter(|tokens| *tokens > 0),
            default_effort,
            default_context: text_lower(self.default_context),
            fast_model_id: text(self.fast_model_id),
            supports_images: self.supports_images,
            custom_headers_enabled: self.custom_headers_enabled.filter(|enabled| *enabled),
            custom_headers: self.custom_headers.filter(|headers| !headers.is_empty()),
            extra_params_enabled: self.extra_params_enabled.filter(|enabled| *enabled),
            extra_params: self
                .extra_params
                .filter(|params| params.as_object().is_some_and(|params| !params.is_empty())),
        }
    }
}

impl ProxySettingsSecret {
    fn from_input(input: ProxySettingsInput) -> Result<Self> {
        let address = input.address.trim().to_owned();
        if input.mode.is_custom() {
            let parsed = url::Url::parse(&address)
                .map_err(|error| crate::Error::Config(format!("invalid proxy address: {error}")))?;
            if !matches!(parsed.scheme(), "http" | "https" | "socks5" | "socks5h") {
                return Err(crate::Error::Config(
                    "proxy address must use http, https, socks5, or socks5h".into(),
                ));
            }
            reqwest::Proxy::all(&address)?;
        }
        Ok(Self {
            mode: input.mode,
            address,
            auth_enabled: input.auth_enabled,
            username: input.username.trim().to_owned(),
            password: if input.auth_enabled {
                input.password.unwrap_or_default()
            } else {
                String::new()
            },
        })
    }
}

impl From<ProxySettingsSecret> for ProxySettings {
    fn from(settings: ProxySettingsSecret) -> Self {
        Self {
            mode: settings.mode,
            address: settings.address,
            auth_enabled: settings.auth_enabled,
            username: settings.username,
            has_password: !settings.password.is_empty(),
        }
    }
}

impl Store {
    /// Reads one `service_settings` row as JSON, or `None` when unset.
    async fn read_setting(&self, key: &str) -> Result<Option<String>> {
        Ok(sqlx::query_scalar::<_, String>(
            "SELECT value_json FROM service_settings WHERE setting_key = ?",
        )
        .bind(key)
        .fetch_optional(&self.pool)
        .await?)
    }

    /// Inserts or replaces one `service_settings` row inside the caller's
    /// transaction, on the executor the transaction (or pool) provides.
    async fn write_setting(
        executor: impl sqlx::Executor<'_, Database = sqlx::Sqlite>,
        key: &str,
        value_json: &str,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO service_settings(setting_key, value_json) VALUES (?, ?) ON CONFLICT(setting_key) DO UPDATE SET value_json = excluded.value_json",
        )
        .bind(key)
        .bind(value_json)
        .execute(executor)
        .await?;
        Ok(())
    }

    /// Writes one `service_settings` row under the store-wide write lock.
    pub(crate) async fn store_setting(&self, key: &str, value_json: &str) -> Result<()> {
        let _write = self.writes.lock().await;
        Self::write_setting(&self.pool, key, value_json).await
    }

    pub async fn detailed_logging(&self) -> Result<bool> {
        let value = self
            .read_setting("llm_detailed_logging")
            .await?
            .ok_or(sqlx::Error::RowNotFound)?;
        Ok(serde_json::from_str(&value)?)
    }

    pub async fn set_detailed_logging(&self, enabled: bool) -> Result<()> {
        self.store_setting("llm_detailed_logging", &serde_json::to_string(&enabled)?)
            .await
    }

    pub(crate) async fn cursor_takeover_enabled(&self) -> Result<bool> {
        let value = self.read_setting(CURSOR_TAKEOVER_ENABLED_KEY).await?;
        value
            .map(|value| serde_json::from_str(&value).map_err(Into::into))
            .unwrap_or(Ok(true))
    }

    pub(crate) async fn set_cursor_takeover_enabled(&self, enabled: bool) -> Result<()> {
        self.store_setting(
            CURSOR_TAKEOVER_ENABLED_KEY,
            &serde_json::to_string(&enabled)?,
        )
        .await
    }

    pub(crate) async fn proxy_settings_secret(&self) -> Result<ProxySettingsSecret> {
        let value = self.read_setting(PROXY_SETTINGS_KEY).await?;
        value
            .map(|value| {
                serde_json::from_str(&value).map_err(|error| {
                    crate::Error::Config(format!("invalid outbound_proxy settings: {error}"))
                })
            })
            .unwrap_or_else(|| Ok(ProxySettingsSecret::default()))
    }

    pub async fn proxy_settings(&self) -> Result<ProxySettings> {
        Ok(self.proxy_settings_secret().await?.into())
    }

    /// A partial save preserves the password only when authentication is enabled
    /// and no non-empty password was supplied. Only that path reads the old row.
    pub async fn set_proxy_settings(&self, input: ProxySettingsInput) -> Result<ProxySettings> {
        let preserve_password =
            input.auth_enabled && input.password.as_deref().is_none_or(str::is_empty);
        let mut settings = ProxySettingsSecret::from_input(input)?;
        let _write = self.writes.lock().await;
        if preserve_password {
            settings.password = self.proxy_settings_secret().await?.password;
        }
        let value_json = serde_json::to_string(&settings)?;
        Self::write_setting(&self.pool, PROXY_SETTINGS_KEY, &value_json).await?;
        Ok(settings.into())
    }

    /// Explicit complete replacement: validates only the new configuration and
    /// never reads the old row, so corrupt settings remain recoverable. Enabled
    /// authentication requires an explicit password (including an explicit empty
    /// string); it never preserves a password from the previous configuration.
    pub async fn replace_proxy_settings(&self, input: ProxySettingsInput) -> Result<ProxySettings> {
        if input.auth_enabled && input.password.is_none() {
            return Err(crate::Error::Config(
                "complete proxy replacement requires an explicit password when authentication is enabled".into(),
            ));
        }
        let settings = ProxySettingsSecret::from_input(input)?;
        self.store_setting(PROXY_SETTINGS_KEY, &serde_json::to_string(&settings)?)
            .await?;
        Ok(settings.into())
    }

    pub(crate) async fn image_generation_settings_secret(
        &self,
    ) -> Result<ImageGenerationSettingsSecret> {
        let value = self.read_setting(IMAGE_GENERATION_SETTINGS_KEY).await?;
        value
            .map(|value| serde_json::from_str(&value).map_err(Into::into))
            .unwrap_or_else(|| Ok(ImageGenerationSettingsSecret::default()))
    }

    pub async fn image_generation_settings(&self) -> Result<ImageGenerationSettings> {
        Ok(self.image_generation_settings_secret().await?.view())
    }

    pub async fn set_image_generation_settings(
        &self,
        mut input: ImageGenerationSettingsInput,
    ) -> Result<ImageGenerationSettings> {
        let _write = self.writes.lock().await;
        if input.api_key.trim() == crate::model::REDACTED_SECRET {
            let saved = self.image_generation_settings_secret().await?;
            if input.base_url.trim().trim_end_matches('/') != saved.base_url
                || saved.api_key.is_empty()
            {
                return Err(crate::Error::Config(
                    "re-enter the image generation API key for this server address".into(),
                ));
            }
            input.api_key = saved.api_key;
        }
        let secret = ImageGenerationSettingsSecret::from_input(input)?;
        Self::write_setting(
            &self.pool,
            IMAGE_GENERATION_SETTINGS_KEY,
            &serde_json::to_string(&secret)?,
        )
        .await?;
        Ok(secret.view())
    }
    pub async fn tab_settings(&self) -> Result<TabSettings> {
        let value = self.read_setting(TAB_SETTINGS_KEY).await?;
        value
            .map(|value| serde_json::from_str(&value).map_err(Into::into))
            .unwrap_or_else(|| Ok(TabSettings::default()))
    }

    pub async fn set_tab_settings(&self, mut settings: TabSettings) -> Result<TabSettings> {
        settings.address = settings.address.trim().trim_end_matches('/').to_owned();
        if settings.mode == TabMode::Custom {
            let parsed = url::Url::parse(&settings.address).map_err(|error| {
                crate::Error::Config(format!("invalid TAB service address: {error}"))
            })?;
            if !matches!(parsed.scheme(), "http" | "https") {
                return Err(crate::Error::Config(
                    "TAB service address must use http or https".into(),
                ));
            }
            if parsed.host_str().is_none()
                || parsed.query().is_some()
                || parsed.fragment().is_some()
            {
                return Err(crate::Error::Config(
                    "TAB service address must be a base URL without a query or fragment".into(),
                ));
            }
        }
        self.store_setting(TAB_SETTINGS_KEY, &serde_json::to_string(&settings)?)
            .await?;
        Ok(settings)
    }

    pub async fn port_settings(&self) -> Result<PortSettings> {
        let value = self.read_setting(PORT_SETTINGS_KEY).await?;
        value
            .map(|value| serde_json::from_str(&value).map_err(Into::into))
            .unwrap_or_else(|| Ok(PortSettings::default()))
    }

    /// Merge explicit fields under the same lock used by runtime port updates.
    /// For the same field, the last lock owner wins. Full explicit input can
    /// replace a corrupt row without silently defaulting a partial update.
    pub async fn patch_port_settings(&self, patch: PortSettingsPatch) -> Result<PortSettings> {
        if patch.proxy_port.is_none() && patch.service_port.is_none() {
            return Err(crate::Error::Config(
                "port patch must contain at least one field".into(),
            ));
        }
        let _write = self.writes.lock().await;
        let settings = match (patch.proxy_port, patch.service_port) {
            (Some(proxy_port), Some(service_port)) => PortSettings {
                proxy_port,
                service_port,
            },
            (proxy_port, service_port) => {
                let current = self.port_settings().await?;
                PortSettings {
                    proxy_port: proxy_port.unwrap_or(current.proxy_port),
                    service_port: service_port.unwrap_or(current.service_port),
                }
            }
        };
        self.write_port_settings(&settings).await?;
        Ok(settings)
    }

    pub async fn set_service_port(&self, port: u16) -> Result<()> {
        self.patch_port_settings(PortSettingsPatch {
            service_port: Some(port),
            ..Default::default()
        })
        .await?;
        Ok(())
    }

    pub async fn set_proxy_port(&self, port: u16) -> Result<()> {
        self.patch_port_settings(PortSettingsPatch {
            proxy_port: Some(port),
            ..Default::default()
        })
        .await?;
        Ok(())
    }

    /// Caller must hold the write lock.
    async fn write_port_settings(&self, settings: &PortSettings) -> Result<()> {
        Self::write_setting(
            &self.pool,
            PORT_SETTINGS_KEY,
            &serde_json::to_string(settings)?,
        )
        .await
    }

    pub async fn desktop_settings(&self) -> Result<DesktopSettings> {
        let value = self.read_setting(DESKTOP_SETTINGS_KEY).await?;
        value
            .map(|value| serde_json::from_str(&value).map_err(Into::into))
            .unwrap_or_else(|| Ok(DesktopSettings::default()))
    }

    pub async fn set_desktop_settings(&self, settings: DesktopSettings) -> Result<()> {
        self.store_setting(DESKTOP_SETTINGS_KEY, &serde_json::to_string(&settings)?)
            .await
    }

    pub async fn commit_settings(&self) -> Result<CommitSettings> {
        let value = self.read_setting(COMMIT_SETTINGS_KEY).await?;
        let mut settings: CommitSettings = value
            .map(|value| serde_json::from_str(&value))
            .transpose()?
            .unwrap_or_default();
        // `mode` is authoritative: only `custom` keeps model fields, so a stale
        // selection cannot silently become a destination.
        if settings.mode != CommitMode::Custom {
            settings.model_id.clear();
            settings.parameters = Default::default();
        }
        Ok(settings)
    }

    pub async fn set_commit_settings(&self, settings: CommitSettings) -> Result<CommitSettings> {
        let _write = self.writes.lock().await;
        self.write_commit_settings(settings).await
    }

    /// Caller holds `writes` throughout destination validation and persistence.
    /// The control service validates both built-ins and plugins under that lock;
    /// this shared writer also serves store fixtures that have no plugin registry.
    pub(crate) async fn write_commit_settings(
        &self,
        mut settings: CommitSettings,
    ) -> Result<CommitSettings> {
        match settings.mode {
            CommitMode::Custom => {
                if settings.model_id.trim().is_empty() {
                    return Err(crate::Error::Config(
                        "custom commit mode requires an explicitly selected model".into(),
                    ));
                }
            }
            CommitMode::Direct => {
                // Direct never uses a model: persist the mode alone.
                settings.model_id.clear();
                settings.parameters = Default::default();
            }
        }
        let settings = CommitSettings {
            mode: settings.mode,
            model_id: settings.model_id.trim().to_owned(),
            parameters: settings.parameters,
            prompt: settings.prompt.trim().to_owned(),
            prompt_locale: settings.prompt_locale,
        };
        Self::write_setting(
            &self.pool,
            COMMIT_SETTINGS_KEY,
            &serde_json::to_string(&settings)?,
        )
        .await?;
        Ok(settings)
    }

    /// Called inside the model mutation transaction while holding the write lock.
    /// Only an explicit custom selection tracks model identity. Direct never
    /// holds a model reference, so reference maintenance must not switch a
    /// destination.
    pub(super) async fn replace_commit_model_tx(
        transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        current_hash: &str,
        next_hash: Option<&str>,
    ) -> Result<()> {
        let value: Option<String> =
            sqlx::query_scalar("SELECT value_json FROM service_settings WHERE setting_key = ?")
                .bind(COMMIT_SETTINGS_KEY)
                .fetch_optional(&mut **transaction)
                .await?;
        let Some(value) = value else {
            return Ok(());
        };
        let mut settings: CommitSettings = serde_json::from_str(&value).map_err(|error| {
            crate::Error::Config(format!(
                "invalid commit_settings: {error}; replace commit settings before modifying model references"
            ))
        })?;
        if settings.mode != CommitMode::Custom || settings.model_id != current_hash {
            return Ok(());
        }
        let next_hash = next_hash.ok_or_else(|| crate::Error::Config(
            "model is selected for commit messages; explicitly select another commit model or direct forwarding before deleting it".into(),
        ))?;
        settings.model_id = next_hash.to_owned();
        Self::write_setting(
            &mut **transaction,
            COMMIT_SETTINGS_KEY,
            &serde_json::to_string(&settings)?,
        )
        .await
    }

    pub async fn disabled_plugin_models(&self) -> Result<HashSet<String>> {
        let value = self.read_setting(DISABLED_PLUGIN_MODELS_KEY).await?;
        value
            .map(|value| serde_json::from_str(&value).map_err(Into::into))
            .unwrap_or_else(|| Ok(HashSet::new()))
    }

    pub async fn set_disabled_plugin_models(&self, model_ids: &HashSet<String>) -> Result<()> {
        self.store_setting(
            DISABLED_PLUGIN_MODELS_KEY,
            &serde_json::to_string(model_ids)?,
        )
        .await
    }

    pub async fn disabled_plugin_accounts(&self) -> Result<HashSet<String>> {
        let value = self.read_setting(DISABLED_PLUGIN_ACCOUNTS_KEY).await?;
        value
            .map(|value| serde_json::from_str(&value).map_err(Into::into))
            .unwrap_or_else(|| Ok(HashSet::new()))
    }

    pub async fn set_disabled_plugin_accounts(&self, account_ids: &HashSet<String>) -> Result<()> {
        self.store_setting(
            DISABLED_PLUGIN_ACCOUNTS_KEY,
            &serde_json::to_string(account_ids)?,
        )
        .await
    }

    /// 控制 API 的访问令牌;未设置过则为 None,由控制层在启动时生成并写回。
    pub async fn access_token(&self) -> Result<Option<String>> {
        let value = self.read_setting(ACCESS_TOKEN_KEY).await?;
        value
            .map(|value| serde_json::from_str(&value).map_err(Into::into))
            .transpose()
    }

    pub async fn set_access_token(&self, token: &str) -> Result<()> {
        self.store_setting(ACCESS_TOKEN_KEY, &serde_json::to_string(token)?)
            .await
    }

    pub async fn app_api_settings(&self) -> Result<AppApiSettings> {
        let value = self.read_setting(APP_API_SETTINGS_KEY).await?;
        value
            .map(|value| serde_json::from_str(&value).map_err(Into::into))
            .unwrap_or_else(|| Ok(AppApiSettings::default()))
    }

    pub async fn set_app_api_settings(&self, settings: AppApiSettings) -> Result<AppApiSettings> {
        self.store_setting(APP_API_SETTINGS_KEY, &serde_json::to_string(&settings)?)
            .await?;
        Ok(settings)
    }

    pub async fn plugin_model_overrides(&self) -> Result<HashMap<String, PluginModelOverride>> {
        let value = self.read_setting(PLUGIN_MODEL_OVERRIDES_KEY).await?;
        value
            .map(|value| serde_json::from_str(&value).map_err(Into::into))
            .unwrap_or_else(|| Ok(HashMap::new()))
    }

    /// 覆盖先归一再写入;全空时删除该模型的条目(即恢复插件默认)。
    /// `id` 为模型的统一 6 位 ID。
    pub async fn set_plugin_model_override(
        &self,
        id: &str,
        over: PluginModelOverride,
    ) -> Result<()> {
        // 读-改-写整体串行化,避免并发保存互相覆盖。
        let _write = self.writes.lock().await;
        let mut overrides = self.plugin_model_overrides().await?;
        let over = over.normalized();
        if over == PluginModelOverride::default() {
            overrides.remove(id);
        } else {
            overrides.insert(id.to_owned(), over);
        }
        Self::write_setting(
            &self.pool,
            PLUGIN_MODEL_OVERRIDES_KEY,
            &serde_json::to_string(&overrides)?,
        )
        .await
    }

    /// 删除某插件在数据库中的全部模型设置:模型开关、模型覆盖,以及这些
    /// 账号记录的停用标记。`model_ids` 为该插件当前全部模型的统一 ID;
    /// 账号记录 ID 由调用方从插件资源读出。
    pub async fn clear_plugin_settings(
        &self,
        model_ids: &[String],
        account_ids: &[String],
    ) -> Result<()> {
        let model_ids: HashSet<_> = model_ids.iter().collect();
        let account_ids: HashSet<_> = account_ids.iter().collect();
        let _write = self.writes.lock().await;
        let disabled_models = self
            .disabled_plugin_models()
            .await?
            .into_iter()
            .filter(|id| !model_ids.contains(id))
            .collect::<HashSet<_>>();
        let overrides = self
            .plugin_model_overrides()
            .await?
            .into_iter()
            .filter(|(id, _)| !model_ids.contains(id))
            .collect::<HashMap<_, _>>();
        let disabled_accounts = self
            .disabled_plugin_accounts()
            .await?
            .into_iter()
            .filter(|id| !account_ids.contains(id))
            .collect::<HashSet<_>>();
        let rows = [
            (
                DISABLED_PLUGIN_MODELS_KEY,
                serde_json::to_string(&disabled_models)?,
            ),
            (
                PLUGIN_MODEL_OVERRIDES_KEY,
                serde_json::to_string(&overrides)?,
            ),
            (
                DISABLED_PLUGIN_ACCOUNTS_KEY,
                serde_json::to_string(&disabled_accounts)?,
            ),
        ];
        // 三个键整体替换,避免只清掉其中一部分。
        let mut transaction = self.pool.begin().await?;
        for (key, value_json) in &rows {
            Self::write_setting(&mut *transaction, key, value_json).await?;
        }
        transaction.commit().await?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "../tests/unit/store/settings.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/unit/store/commit_destination.rs"]
mod commit_destination;

#[cfg(test)]
#[path = "../tests/unit/store/ports.rs"]
mod ports;

#[cfg(test)]
#[path = "../tests/unit/store/commit_reference.rs"]
mod commit_reference;
