//! Serializable plugin capability summaries and desktop descriptors.
use serde::{Deserialize, Serialize};

use super::state::{ResourceRecord, ResourceState, StoredModel};
use crate::model::PluginModelDescriptor;
use crate::store::PluginModelOverride;

/// 由 collect.ts 输出的能力摘要;不含任何可执行内容。
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginModuleDefinition {
    pub providers: Vec<ProviderDefinition>,
    #[serde(default)]
    pub resources: Vec<ResourceDefinition>,
}

/// 插件提供的显示文本:纯字符串或 locale → 文本映射;核心原样透传,由前端解析。
pub type LocalizedText = serde_json::Value;

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProviderDefinition {
    pub id: String,
    pub display_name: LocalizedText,
    #[serde(default)]
    pub description: LocalizedText,
    pub provider_type: String,
    #[serde(default)]
    pub resource_type: Option<String>,
    pub has_models: bool,
    pub has_notes: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResourceDefinition {
    #[serde(rename = "type")]
    pub resource_type: String,
    pub display_name: LocalizedText,
    #[serde(default)]
    pub add: Vec<AddMethodDefinition>,
    #[serde(default)]
    pub import: Option<ImportDefinition>,
    #[serde(default)]
    pub actions: Vec<ResourceActionDefinition>,
    pub can_refresh: bool,
    pub can_remove: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResourceActionDefinition {
    pub id: String,
    pub display_name: LocalizedText,
    #[serde(default)]
    pub description: LocalizedText,
    #[serde(default = "resource_action_target")]
    pub target: String,
    #[serde(default)]
    pub destructive: bool,
}

fn resource_action_target() -> String {
    "resource".into()
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AddMethodDefinition {
    #[serde(rename = "type")]
    pub method_type: String,
    pub id: String,
    pub display_name: LocalizedText,
    #[serde(default)]
    pub description: LocalizedText,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub callback: Option<OAuthCallbackDefinition>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub authorization_hosts: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OAuthCallbackDefinition {
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub path: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImportDefinition {
    pub display_name: LocalizedText,
    #[serde(default)]
    pub description: LocalizedText,
    pub accept: Vec<String>,
    pub multiple: bool,
}

pub const OAUTH2_ADD_METHOD: &str = "oauth2.0";
pub const OAUTH2_AUTHORIZATION_CODE_ADD_METHOD: &str = "oauth2.authorization-code";
pub const OAUTH2_BROWSER_ADD_METHOD: &str = "oauth2.browser";

/// 桌面端看到的插件全貌。
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginDescriptor {
    pub id: String,
    pub name: String,
    pub version: String,
    pub author: Option<String>,
    pub icon: String,
    pub providers: Vec<PluginProviderDescriptor>,
    pub resources: Vec<PluginResourceDescriptor>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginProviderDescriptor {
    pub id: String,
    pub plugin_id: String,
    pub display_name: LocalizedText,
    pub description: LocalizedText,
    pub provider_type: String,
    pub resource_type: Option<String>,
    pub has_models: bool,
    /// 已满足调用条件:模型目录非空,且需要资源时至少有一条资源。
    pub configured: bool,
    pub models: Vec<PluginModelDescriptor>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginResourceDescriptor {
    #[serde(rename = "type")]
    pub resource_type: String,
    pub display_name: LocalizedText,
    pub add: Vec<AddMethodDefinition>,
    pub import: Option<ImportDefinition>,
    pub actions: Vec<ResourceActionDefinition>,
    pub can_refresh: bool,
    pub can_remove: bool,
    pub resources: Vec<PluginResourceView>,
}

/// 单条资源的对外投影;凭证保留在核心存储,不进入该结构。
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginResourceView {
    pub id: String,
    pub state: ResourceState,
    pub display_name: String,
    pub tier: Option<String>,
    pub metrics: Vec<ResourceMetric>,
    pub created_at_ms: i64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResourceMetric {
    pub id: String,
    pub label: LocalizedText,
    pub unit: String,
    pub value: f64,
    #[serde(default)]
    pub total: Option<f64>,
    #[serde(default)]
    pub reset_at_ms: Option<i64>,
}

/// 一条随额度 60s 刷新的模型备注(如限免、额度消耗倍率)。
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelNote {
    pub model_id: String,
    pub text: LocalizedText,
}

/// 插件对一条资源的展示投影(resource.present 的返回值)。
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResourcePresentation {
    pub display_name: String,
    #[serde(default)]
    pub tier: Option<String>,
    #[serde(default)]
    pub metrics: Vec<ResourceMetric>,
}

/// 插件资源操作返回的安全详情;patch 只在核心内部应用,不会回传给桌面端。
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResourceActionResult {
    pub title: LocalizedText,
    #[serde(default)]
    pub description: Option<LocalizedText>,
    #[serde(default)]
    pub cards: Vec<ResourceActionCard>,
    #[serde(default, skip_serializing)]
    pub patch: Option<super::state::ResourcePatch>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResourceActionCard {
    pub id: String,
    pub title: LocalizedText,
    #[serde(default)]
    pub status: Option<LocalizedText>,
    #[serde(default)]
    pub granted_at_ms: Option<i64>,
    #[serde(default)]
    pub expires_at_ms: Option<i64>,
    #[serde(default)]
    pub fields: Vec<ResourceActionField>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResourceActionField {
    pub id: String,
    pub label: LocalizedText,
    pub value: String,
}

/// 返回给桌面端的资源操作结果,明确排除插件私有 patch。
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceActionResponse {
    pub title: LocalizedText,
    pub description: Option<LocalizedText>,
    pub cards: Vec<ResourceActionCard>,
}

impl From<ResourceActionResult> for ResourceActionResponse {
    fn from(result: ResourceActionResult) -> Self {
        Self {
            title: result.title,
            description: result.description,
            cards: result.cards,
        }
    }
}

impl PluginResourceView {
    pub fn from_record(record: &ResourceRecord, presentation: ResourcePresentation) -> Self {
        Self {
            id: record.id.clone(),
            state: record.state.effective(super::state::now_ms()),
            display_name: presentation.display_name,
            tier: presentation.tier,
            metrics: presentation.metrics,
            created_at_ms: record.created_at_ms,
        }
    }
}

/// 插件模型的默认 Effort 与 Context 档位轴;插件描述符不声明这两项,
/// 由宿主统一提供,用户覆盖可整体替换。
use crate::model::{default_context_options, default_effort_options};

impl PluginModelDescriptor {
    pub fn new(
        plugin_id: &str,
        plugin_name: &str,
        icon: &str,
        provider: &ProviderDefinition,
        model: &StoredModel,
    ) -> Self {
        Self {
            id: crate::model::ModelDirectory::plugin_model_id(plugin_id, &provider.id, &model.id),
            plugin_id: plugin_id.to_owned(),
            plugin_name: plugin_name.to_owned(),
            provider_id: provider.id.clone(),
            model_id: model.id.clone(),
            display_name: model.display_name.clone(),
            description: model.description.clone(),
            quota_summary: None,
            model_note: None,
            icon: icon.to_owned(),
            provider_type: provider.provider_type.clone(),
            max_output_tokens: model.max_output_tokens,
            images: model.images,
            enabled: true,
            fast_model_id: None,
            effort_options: if model.effort_options.is_empty() {
                default_effort_options()
            } else {
                model.effort_options.clone()
            },
            context_options: if model.context_options.is_empty() {
                default_context_options()
            } else {
                model.context_options.clone()
            },
            default_effort: None,
            default_context: None,
            custom_headers_enabled: false,
            custom_headers: std::collections::HashMap::new(),
            default_headers: crate::provider::headers::plugin_headers(&provider.provider_type),
            extra_params_enabled: false,
            extra_params: serde_json::json!({}),
        }
    }

    /// 把已归一的用户覆盖合并进描述符;None/空文本表示该项保持默认。
    pub(crate) fn with_normalized_override(self, over: &PluginModelOverride) -> Self {
        let mut descriptor = self;
        if let Some(name) = over.display_name.as_deref().filter(|name| !name.is_empty()) {
            descriptor.display_name = name.to_owned();
        }
        if let Some(tooltip) = &over.tooltip {
            // tooltip 只作为 Cursor 的模型提示 markdown 消费,直接替换 description。
            descriptor.description = Some(tooltip.clone());
        }
        if let Some(options) = over
            .effort_options
            .as_deref()
            .filter(|options| !options.is_empty())
        {
            // 归一后的 effort 覆盖只有 None 或非空轴;可解析但空轴的行来自
            // 外部损坏/手写数据,按“无覆盖”忽略,保留插件声明轴。
            descriptor.effort_options = options.to_vec();
        }
        if let Some(options) = over
            .context_options
            .as_deref()
            .filter(|options| !options.is_empty())
        {
            descriptor.context_options = options.to_vec();
        }
        if over.max_output_tokens.is_some_and(|tokens| tokens > 0) {
            descriptor.max_output_tokens = over.max_output_tokens;
        }
        if let Some(effort) = &over.default_effort {
            descriptor.default_effort = Some(effort.clone());
        }
        if let Some(context) = &over.default_context {
            descriptor.default_context = Some(context.clone());
        }
        if let Some(fast_model_id) = &over.fast_model_id {
            descriptor.fast_model_id = Some(fast_model_id.clone());
        }
        if let Some(images) = over.supports_images {
            descriptor.images = images;
        }
        if let Some(enabled) = over.custom_headers_enabled {
            descriptor.custom_headers_enabled = enabled;
        }
        if let Some(headers) = &over.custom_headers {
            descriptor.custom_headers = headers.clone();
        }
        if let Some(enabled) = over.extra_params_enabled {
            descriptor.extra_params_enabled = enabled;
        }
        if let Some(params) = &over.extra_params {
            descriptor.extra_params = params.clone();
        }
        descriptor
    }

    /// Normalizes a possibly damaged or external override before merging it.
    pub fn with_override(self, over: &PluginModelOverride) -> Self {
        let over = super::override_policy::normalize_stored(over.clone());
        self.with_normalized_override(&over)
    }
}

#[cfg(test)]
#[path = "../tests/unit/plugin/descriptor.rs"]
mod tests;
