//! Pure plugin model descriptor data shared by directories and the plugin layer.
use serde::Serialize;

use super::{is_sensitive_header, ModelVariantAxis, REDACTED_SECRET};

/// One plugin model as seen by the directory and control API.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginModelDescriptor {
    /// Stable 6-hex plugin/provider/upstream identity, encoded by plugin_model_id.
    pub id: String,
    pub plugin_id: String,
    pub plugin_name: String,
    pub provider_id: String,
    pub model_id: String,
    pub display_name: String,
    pub description: Option<String>,
    /// 目录 hover 的实时额度摘要;控制面预览使用,不参与持久化。
    pub quota_summary: Option<String>,
    /// 该模型的实时动态备注(限免、额度消耗倍率等);控制面预览使用,不持久化。
    pub model_note: Option<String>,
    pub icon: String,
    pub provider_type: String,
    pub max_output_tokens: Option<u64>,
    pub images: bool,
    pub enabled: bool,
    /// Upstream model id used when the request selects Fast; configured by the
    /// user. `None` disables Fast support for this model.
    pub fast_model_id: Option<String>,
    /// 生效的 Effort 轴:宿主默认值,可被用户覆盖整体替换。
    pub effort_options: Vec<String>,
    /// 生效的 Context 档位轴:宿主默认值,可被用户覆盖整体替换。
    pub context_options: Vec<String>,
    /// 显式默认 Effort 档位(None 表示回退到 Effort 轴第一项)。
    pub default_effort: Option<String>,
    /// 显式默认 Context 档位(None 表示回退到 Context 轴第一项)。
    pub default_context: Option<String>,
    pub custom_headers_enabled: bool,
    pub custom_headers: std::collections::HashMap<String, String>,
    pub default_headers: std::collections::HashMap<String, String>,
    pub extra_params_enabled: bool,
    pub extra_params: serde_json::Value,
}

impl PluginModelDescriptor {
    /// 目录同款变体轴:描述符的生效档位(已并入用户覆盖)。
    pub fn variant_axis(&self) -> ModelVariantAxis {
        ModelVariantAxis {
            context_options: self.context_options.clone(),
            effort_options: self.effort_options.clone(),
            default_context: self.default_context.clone(),
            default_effort: self.default_effort.clone(),
        }
    }

    pub fn redact_secrets(mut self) -> Self {
        for (name, value) in &mut self.custom_headers {
            if is_sensitive_header(name) && !value.is_empty() {
                *value = REDACTED_SECRET.into();
            }
        }
        self
    }
}
