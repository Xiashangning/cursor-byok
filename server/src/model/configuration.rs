//! Defines model and provider configuration.
use std::{fmt, str::FromStr};

use reqwest::Url;
use serde::{Deserialize, Serialize};
#[cfg(test)]
use sha2::{Digest, Sha256};

use crate::{Error, Result};

pub const OPENAI_RESPONSES_ENDPOINT: &str = "/v1/responses";
pub const OPENAI_CHAT_ENDPOINT: &str = "/v1/chat/completions";

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub enum ProviderType {
    #[serde(rename = "openai-chat")]
    OpenAiChat,
    #[serde(rename = "openai-responses")]
    OpenAiResponses,
    #[serde(rename = "anthropic")]
    Anthropic,
    /// 插件执行的调用;协议细节在插件内部,核心只按统一事件流记录。
    #[serde(rename = "plugin")]
    Plugin,
}

impl ProviderType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenAiChat => "openai-chat",
            Self::OpenAiResponses => "openai-responses",
            Self::Anthropic => "anthropic",
            Self::Plugin => "plugin",
        }
    }
}

impl fmt::Display for ProviderType {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for ProviderType {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self> {
        match value {
            "openai-chat" => Ok(Self::OpenAiChat),
            "openai-responses" => Ok(Self::OpenAiResponses),
            "anthropic" => Ok(Self::Anthropic),
            "plugin" => Ok(Self::Plugin),
            _ => Err(Error::Config(format!("unsupported provider type: {value}"))),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ModelType {
    #[default]
    OpenAi,
    Anthropic,
}

impl ModelType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::Anthropic => "anthropic",
        }
    }
}

impl FromStr for ModelType {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self> {
        match value {
            "openai" => Ok(Self::OpenAi),
            "anthropic" => Ok(Self::Anthropic),
            _ => Err(Error::Config(format!("unsupported model type: {value}"))),
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct ModelGroupEdit {
    /// 批量编辑目标的现有模型哈希;不存在时整批失败。
    pub model_hash: String,
    /// 缺省保持现值;空字符串清除分组名。
    pub group_name: Option<String>,
    /// 用户编辑后的请求地址;None 表示未编辑(保持现有值)。
    pub base_url: Option<String>,
    /// 用户编辑后的密钥;None 或脱敏占位符表示未修改,由服务端从现有配置回填。
    pub api_key: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ModelConfigInput {
    #[serde(default)]
    pub sort_order: i64,
    pub display_name: String,
    /// 供应商分组的自定义显示名;同一 base_url 主机下的模型共享。
    #[serde(default)]
    pub group_name: Option<String>,
    #[serde(rename = "type")]
    pub model_type: ModelType,
    pub base_url: String,
    #[serde(default)]
    pub use_full_url: bool,
    pub api_key: String,
    pub tooltip_data: String,
    pub model_id: String,
    /// Upstream model id used when the request carries `fast=true`; empty
    /// declares that this configuration has no Fast variant.
    #[serde(default)]
    pub fast_model_id: String,
    #[serde(default)]
    pub default_context: Option<String>,
    #[serde(default)]
    pub default_effort: Option<String>,
    #[serde(default = "default_effort_options")]
    pub effort_options: Vec<String>,
    #[serde(default = "default_context_options")]
    pub context_options: Vec<String>,
    #[serde(default)]
    pub openai_endpoint: String,
    #[serde(default)]
    pub openai_extra_params_enabled: bool,
    #[serde(default = "empty_object")]
    pub openai_extra_params: serde_json::Value,
    #[serde(default)]
    pub custom_headers_enabled: bool,
    #[serde(default = "empty_object")]
    pub custom_headers: serde_json::Value,
    #[serde(default)]
    pub anthropic_extra_params_enabled: bool,
    #[serde(default = "empty_object")]
    pub anthropic_extra_params: serde_json::Value,
    pub context_window_tokens: Option<u64>,
    pub max_completion_tokens: Option<u64>,
    pub anthropic_max_tokens: Option<u64>,
    pub thinking_budget_tokens: Option<u64>,
    #[serde(default)]
    pub supports_images: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct ModelConfig {
    pub model_hash: String,
    pub sort_order: i64,
    pub display_name: String,
    pub group_name: Option<String>,
    #[serde(rename = "type")]
    pub model_type: ModelType,
    pub base_url: String,
    pub use_full_url: bool,
    pub api_key: String,
    pub tooltip_data: String,
    pub model_id: String,
    pub fast_model_id: String,
    pub default_context: Option<String>,
    pub default_effort: Option<String>,
    pub effort_options: Vec<String>,
    pub context_options: Vec<String>,
    pub openai_endpoint: String,
    pub openai_extra_params_enabled: bool,
    pub openai_extra_params: serde_json::Value,
    pub custom_headers_enabled: bool,
    pub custom_headers: serde_json::Value,
    pub anthropic_extra_params_enabled: bool,
    pub anthropic_extra_params: serde_json::Value,
    pub context_window_tokens: Option<u64>,
    pub max_completion_tokens: Option<u64>,
    pub anthropic_max_tokens: Option<u64>,
    pub thinking_budget_tokens: Option<u64>,
    pub supports_images: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

impl Default for ModelConfig {
    /// 测试夹具基线:JSON 字段必须是对象(Null 过不了 normalize 校验)。
    fn default() -> Self {
        Self {
            model_hash: String::new(),
            sort_order: 0,
            display_name: String::new(),
            group_name: None,
            model_type: ModelType::OpenAi,
            base_url: String::new(),
            use_full_url: false,
            api_key: String::new(),
            tooltip_data: String::new(),
            model_id: String::new(),
            fast_model_id: String::new(),
            default_context: None,
            default_effort: None,
            effort_options: Vec::new(),
            context_options: Vec::new(),
            openai_endpoint: String::new(),
            openai_extra_params_enabled: false,
            openai_extra_params: empty_object(),
            custom_headers_enabled: false,
            custom_headers: empty_object(),
            anthropic_extra_params_enabled: false,
            anthropic_extra_params: empty_object(),
            context_window_tokens: None,
            max_completion_tokens: None,
            anthropic_max_tokens: None,
            thinking_budget_tokens: None,
            supports_images: false,
            created_at_ms: 0,
            updated_at_ms: 0,
        }
    }
}

impl ModelConfig {
    /// Control API responses expose configuration shape without returning credentials.
    /// 已保存的密钥与敏感头值替换为 REDACTED_SECRET 占位符(保留头名),非敏感头原样
    /// 返回以支持编辑器往返;更新时占位符视为「未修改」由服务端回填,空串视为「清除」。
    pub fn redact_secrets(mut self) -> Self {
        if !self.api_key.is_empty() {
            self.api_key = REDACTED_SECRET.into();
        }
        if let Some(headers) = self.custom_headers.as_object_mut() {
            for (name, value) in headers.iter_mut() {
                if is_sensitive_header(name)
                    && value.as_str().is_some_and(|value| !value.is_empty())
                {
                    *value = serde_json::Value::String(REDACTED_SECRET.into());
                }
            }
        }
        self
    }

    /// 还原为可再次提交的输入;哈希与时间戳不属于输入。
    pub fn into_input(self) -> ModelConfigInput {
        ModelConfigInput {
            sort_order: self.sort_order,
            display_name: self.display_name,
            group_name: self.group_name,
            model_type: self.model_type,
            base_url: self.base_url,
            use_full_url: self.use_full_url,
            api_key: self.api_key,
            tooltip_data: self.tooltip_data,
            model_id: self.model_id,
            fast_model_id: self.fast_model_id,
            default_context: self.default_context,
            default_effort: self.default_effort,
            effort_options: self.effort_options,
            context_options: self.context_options,
            openai_endpoint: self.openai_endpoint,
            openai_extra_params_enabled: self.openai_extra_params_enabled,
            openai_extra_params: self.openai_extra_params,
            custom_headers_enabled: self.custom_headers_enabled,
            custom_headers: self.custom_headers,
            anthropic_extra_params_enabled: self.anthropic_extra_params_enabled,
            anthropic_extra_params: self.anthropic_extra_params,
            context_window_tokens: self.context_window_tokens,
            max_completion_tokens: self.max_completion_tokens,
            anthropic_max_tokens: self.anthropic_max_tokens,
            thinking_budget_tokens: self.thinking_budget_tokens,
            supports_images: self.supports_images,
        }
    }

    pub fn provider_type(&self) -> ProviderType {
        match self.model_type {
            ModelType::Anthropic => ProviderType::Anthropic,
            ModelType::OpenAi
                if self.openai_endpoint.trim().is_empty()
                    || self.openai_endpoint.trim() == OPENAI_RESPONSES_ENDPOINT =>
            {
                ProviderType::OpenAiResponses
            }
            ModelType::OpenAi => ProviderType::OpenAiChat,
        }
    }

    pub fn request_url(&self) -> Result<String> {
        resolve_request_url(
            self.model_type,
            &self.base_url,
            &self.openai_endpoint,
            self.use_full_url,
        )
    }

    pub fn max_output_tokens(&self) -> Option<u64> {
        match self.model_type {
            ModelType::OpenAi => self.max_completion_tokens,
            ModelType::Anthropic => self.anthropic_max_tokens.or(self.max_completion_tokens),
        }
    }

    /// 缺上游模型名的配置是可编辑草稿;执行与目录发布都拒绝草稿。
    pub fn is_draft(&self) -> bool {
        self.model_id.trim().is_empty()
    }

    /// Effective upstream model id for the requested latency. A Fast request
    /// must name a configured Fast variant; otherwise it is rejected instead
    /// of silently falling back to the standard upstream model.
    pub fn upstream_model_id(&self, fast: bool) -> Result<&str> {
        if !fast {
            return Ok(&self.model_id);
        }
        let fast_model_id = self.fast_model_id.trim();
        if fast_model_id.is_empty() {
            return Err(Error::Config(format!(
                "model '{}' ({}) has no Fast model ID configured; set one in model settings or disable Fast",
                self.display_name, self.model_hash
            )));
        }
        Ok(fast_model_id)
    }

    pub fn extra_params(&self) -> &serde_json::Value {
        match self.model_type {
            ModelType::OpenAi if self.openai_extra_params_enabled => &self.openai_extra_params,
            ModelType::Anthropic if self.anthropic_extra_params_enabled => {
                &self.anthropic_extra_params
            }
            _ => empty_object_ref(),
        }
    }

    pub fn configure(&self, model: &mut super::ModelSpec) {
        model.display_name = Some(self.display_name.clone());
        model.thinking_budget_tokens = self.thinking_budget_tokens;
        // A request-selected context is authoritative.  Use the saved model
        // value only when Cursor did not send a context parameter.
        if model.context_window_tokens.is_none() {
            model.context_window_tokens = self.context_window_tokens.or_else(|| {
                self.default_context
                    .as_deref()
                    .and_then(super::parse_token_count)
            });
        }
        if model.reasoning.explicitly_disabled {
            model.reasoning.enabled = false;
            model.reasoning.effort = None;
            return;
        }

        // The effort in the spec is the effective selection: a client
        // parameter, a variant, or a saved default. Do not infer its source; the
        // rules below are idempotent for every source.
        let normalize = |value: &str| value.trim().to_ascii_lowercase();
        let in_domain = |value: &str| match self.model_type {
            ModelType::Anthropic => ANTHROPIC_EFFORT_OPTIONS.contains(&value),
            ModelType::OpenAi => EFFORT_WHITELIST.contains(&value),
        };
        let saved_effort =
            normalized_effort_default(&self.effort_options, self.default_effort.as_deref());
        let mut effort = model
            .reasoning
            .effort
            .take()
            .map(|value| normalize(&value))
            .filter(|value| !value.is_empty())
            .or(saved_effort);

        // none/off are axis-level disables, not provider effort enums; they
        // must reach the request as "no reasoning" and also beat a saved budget.
        if matches!(effort.as_deref(), Some("none" | "off")) {
            model.reasoning.enabled = false;
            model.reasoning.effort = None;
            model.reasoning.explicitly_disabled = true;
            return;
        }

        // A value outside the provider domain is an explicit parameter error.
        // Keep it for the adapter's final request-body check and suppress the
        // budget branch so it cannot hide the invalid effort.
        if effort.as_deref().is_some_and(|value| !in_domain(value)) {
            model.reasoning.effort = effort;
            model.reasoning.enabled = true;
            model.reasoning.explicitly_disabled = false;
            model.thinking_budget_tokens = None;
            return;
        }

        // The saved axis declares reasoning when it has any non-disable entry.
        // Save rejects foreign values, while old rows are validated at the final
        // request body; the split lets a valid client effort survive a bad axis.
        let axis_supports_reasoning = self.effort_options.iter().any(|value| {
            let value = normalize(value);
            !value.is_empty() && !matches!(value.as_str(), "none" | "off")
        });
        let budget_supports_reasoning =
            self.model_type == ModelType::Anthropic && self.thinking_budget_tokens.is_some();
        let supports_reasoning = axis_supports_reasoning || budget_supports_reasoning;

        if !supports_reasoning {
            // A valid client effort cannot add a capability the saved model
            // does not declare.
            effort = None;
        }

        model.reasoning.effort = effort;
        model.reasoning.enabled = model.reasoning.effort.is_some()
            || budget_supports_reasoning
            || (supports_reasoning && model.reasoning.enabled);
    }

    /// 目录同款变体轴:配置窗口对应的命名项(或裸 token 数)在 context 轴最前,
    /// 其余保持配置顺序;effort 轴原样采用配置(可以为空,表示无推理轴)。
    /// An explicit saved window is the default for both a bare ID and its
    /// default variant; named Context defaults apply only without that window.
    pub fn variant_axis(&self) -> ModelVariantAxis {
        let mut context_options = Vec::with_capacity(
            self.context_options.len() + usize::from(self.context_window_tokens.is_some()),
        );
        if let Some(tokens) = self.context_window_tokens {
            match self
                .context_options
                .iter()
                .find(|value| super::parse_token_count(value) == Some(tokens))
            {
                Some(value) => context_options.push(value.clone()),
                None => context_options.push(tokens.to_string()),
            }
        }
        for value in &self.context_options {
            if self
                .context_window_tokens
                .is_some_and(|tokens| super::parse_token_count(value) == Some(tokens))
            {
                continue;
            }
            context_options.push(value.clone());
        }
        let default_context = if self.context_window_tokens.is_some() {
            context_options.first().cloned()
        } else {
            self.default_context.clone()
        };
        ModelVariantAxis {
            context_options,
            effort_options: self.effort_options.clone(),
            default_context,
            default_effort: self.default_effort.clone(),
        }
    }
}

/// 变体 slug 的分量:{hash}-{context}[-{effort}][-fast];
/// 无推理轴的模型 slug 不含 effort 段。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModelVariantParts {
    pub context: String,
    pub effort: Option<String>,
    pub fast: bool,
}

impl ModelVariantParts {
    pub(crate) fn parameter_values(
        &self,
        supports_fast: bool,
    ) -> impl Iterator<Item = (&'static str, &str)> {
        [
            ("context", Some(self.context.as_str())),
            ("reasoning", self.effort.as_deref()),
            (
                "fast",
                supports_fast.then_some(if self.fast { "true" } else { "false" }),
            ),
        ]
        .into_iter()
        .filter_map(|(id, value)| value.map(|value| (id, value)))
    }
}

/// 一个模型的变体轴。目录发布、slug 解析与 Task 工具默认值共用同一口径。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModelVariantAxis {
    pub context_options: Vec<String>,
    pub effort_options: Vec<String>,
    /// 显式默认 Context 档位;default_parts 优先原样采用。
    pub default_context: Option<String>,
    /// 显式默认 Effort 档位;default_parts 优先原样采用。
    pub default_effort: Option<String>,
}

impl ModelVariantAxis {
    /// 默认变体口径:context 取显式 default_context,否则取轴第一项;effort 轴非空时
    /// 取显式 default_effort,否则取轴第一项,轴空则为 None。显式 effort 默认必须是轴
    /// 可解析成员或 `none/off`,否则回退轴首项;轴空则清默认,不发布 effort。
    /// 无 context 轴且无显式默认时整体为 None(无法烘焙 slug)。
    pub fn default_parts(&self) -> Option<ModelVariantParts> {
        let context = self
            .default_context
            .clone()
            .filter(|value| self.accepts_context(value))
            .or_else(|| self.context_options.first().cloned())?;
        let effort =
            normalized_effort_default(&self.effort_options, self.default_effort.as_deref());
        Some(ModelVariantParts {
            context,
            effort,
            fast: false,
        })
    }

    /// 解析变体表示:连字符 slug {hash}-{context}[-{effort}][-fast] 与目录发布的
    /// 括号表示 {hash}[context=..,reasoning=..,fast=..] 都接受,校验口径一致。
    pub fn parse_slug(&self, hash: &str, key: &str) -> Option<ModelVariantParts> {
        if let Some(body) = key
            .strip_prefix(hash)
            .and_then(|rest| rest.strip_prefix('['))
            .and_then(|rest| rest.strip_suffix(']'))
        {
            return self.parse_variant_body(body);
        }
        let suffix = key.strip_prefix(hash)?.strip_prefix('-')?;
        let (suffix, fast) = match suffix.strip_suffix("-fast") {
            Some(suffix) => (suffix, true),
            None => (suffix, false),
        };
        let (context, effort) = if self.effort_options.is_empty() {
            (suffix, None)
        } else {
            let (context, effort) = suffix.rsplit_once('-')?;
            (context, Some(effort))
        };
        if !self.accepts_context(context) {
            return None;
        }
        if let Some(effort) = effort {
            if !self.accepts_effort(effort) {
                return None;
            }
        }
        Some(ModelVariantParts {
            context: context.into(),
            effort: effort.map(str::to_string),
            fast,
        })
    }

    /// 括号体内是逗号分隔的 id=value 对;context 必须存在,未知 id 忽略。
    fn parse_variant_body(&self, body: &str) -> Option<ModelVariantParts> {
        let mut context = None;
        let mut effort = None;
        let mut fast = false;
        for pair in body.split(',') {
            let (id, value) = pair.split_once('=')?;
            match id {
                "context" => context = Some(value),
                "reasoning" | "effort" => effort = Some(value),
                "fast" => fast = value == "true",
                _ => {}
            }
        }
        let context = context?;
        if !self.accepts_context(context) {
            return None;
        }
        if let Some(effort) = effort {
            if !self.accepts_effort(effort) {
                return None;
            }
        }
        Some(ModelVariantParts {
            context: context.into(),
            effort: effort.map(str::to_string),
            fast,
        })
    }

    fn accepts_context(&self, context: &str) -> bool {
        self.context_options.iter().any(|value| value == context)
            || (context.bytes().all(|byte| byte.is_ascii_digit())
                && context.parse::<u64>().is_ok_and(|tokens| tokens > 0))
    }

    fn accepts_effort(&self, effort: &str) -> bool {
        !self.effort_options.is_empty()
            && (self.effort_options.iter().any(|value| value == effort)
                || matches!(effort, "none" | "off"))
    }

    /// 烘焙变体 slug;无推理轴时不含 effort 段。
    pub fn bake_slug(&self, hash: &str, parts: &ModelVariantParts) -> String {
        let mut slug = format!("{hash}-{}", parts.context);
        if !self.effort_options.is_empty() {
            if let Some(effort) = &parts.effort {
                slug = format!("{slug}-{effort}");
            }
        }
        if parts.fast {
            slug = format!("{slug}-fast");
        }
        slug
    }

    /// Task 工具 context 参数校验:归一小写后必须落在轴上(允许等值 token 数写法)。
    pub fn validate_context(&self, value: &str) -> Result<String> {
        let value = value.trim().to_ascii_lowercase();
        if self.context_options.is_empty() {
            return Err(Error::Protocol(
                "Task model parameter context is not supported by this model".into(),
            ));
        }
        self.context_options
            .iter()
            .find(|option| option.as_str() == value)
            .or_else(|| {
                let tokens = super::parse_token_count(&value)?;
                self.context_options
                    .iter()
                    .find(|option| super::parse_token_count(option) == Some(tokens))
            })
            .cloned()
            .ok_or_else(|| {
                Error::Protocol(format!(
                    "Task model parameter context must be one of: {}",
                    self.context_options.join(", ")
                ))
            })
    }

    /// Task 工具 reasoning 参数校验:归一小写后必须落在轴上。
    pub fn validate_effort(&self, value: &str) -> Result<String> {
        let value = value.trim().to_ascii_lowercase();
        if self.effort_options.is_empty() {
            return Err(Error::Protocol(
                "Task model parameter reasoning is not supported by this model".into(),
            ));
        }
        if self.effort_options.iter().any(|option| option == &value) {
            Ok(value)
        } else {
            Err(Error::Protocol(format!(
                "Task model parameter reasoning must be one of: {}",
                self.effort_options.join(", ")
            )))
        }
    }
}

pub fn normalize_model_input(input: &ModelConfigInput) -> Result<ModelConfigInput> {
    let display_name = required(&input.display_name, "model display name")?;
    let group_name = input
        .group_name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(String::from);
    let base_url = normalize_request_url(&input.base_url)?;
    let api_key = required(&input.api_key, "model API key")?;
    let tooltip_data = required(&input.tooltip_data, "model tooltip")?;
    // Empty upstream IDs are editable drafts; execution rejects them.
    let model_id = input.model_id.trim().to_owned();
    let fast_model_id = input.fast_model_id.trim().to_owned();
    // An explicitly empty axis means this model has no reasoning parameter;
    // missing fields use the serde default. `none`/`off` stay in a non-empty axis
    // as axis-level disables, and an off-axis default falls back to the first option.
    let (effort_options, default_effort) = if input.effort_options.is_empty() {
        (Vec::new(), None)
    } else {
        if let Some(message) = effort_axis_domain_error(input.model_type, &input.effort_options) {
            return Err(Error::Config(message));
        }
        let accepted = accepted_effort_options(input.model_type);
        let (options, default) = normalize_effort_axis(
            &input.effort_options,
            input.default_effort.as_deref(),
            accepted,
            accepted,
        );
        (options, Some(default))
    };
    let mut context_options = Vec::new();
    for value in &input.context_options {
        let value = value.trim().to_ascii_lowercase();
        if !super::parse_token_count(&value).is_some_and(|tokens| tokens > 0) {
            return Err(Error::Config(format!(
                "invalid model context option: {value}"
            )));
        }
        if !context_options.contains(&value) {
            context_options.push(value);
        }
    }
    let requested_default = input
        .default_context
        .as_deref()
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| !value.is_empty());
    let default_tokens = requested_default
        .as_deref()
        .and_then(super::parse_token_count);
    // The explicit saved window is authoritative for both bare IDs and the
    // default wire variant. A named default is used only without that window.
    let window_context = input
        .context_window_tokens
        .filter(|tokens| *tokens > 0)
        .map(|tokens| {
            context_options
                .iter()
                .find(|value| super::parse_token_count(value) == Some(tokens))
                .cloned()
                .unwrap_or_else(|| tokens.to_string())
        });
    let default_context = window_context
        .or_else(|| {
            context_options
                .iter()
                .find(|value| Some(value.as_str()) == requested_default.as_deref())
                .or_else(|| {
                    context_options.iter().find(|value| {
                        default_tokens.is_some()
                            && super::parse_token_count(value) == default_tokens
                    })
                })
                .cloned()
        })
        .or_else(|| context_options.first().cloned());
    let openai_endpoint = match input.model_type {
        ModelType::OpenAi => normalize_openai_endpoint(&input.openai_endpoint)?,
        ModelType::Anthropic => String::new(),
    };
    validate_object(&input.openai_extra_params, "OpenAI extra params")?;
    validate_object(&input.anthropic_extra_params, "Anthropic extra params")?;
    validate_headers(&input.custom_headers)?;

    let normalized = ModelConfigInput {
        sort_order: input.sort_order.max(0),
        display_name,
        group_name,
        model_type: input.model_type,
        base_url,
        use_full_url: input.use_full_url,
        api_key,
        tooltip_data,
        model_id,
        fast_model_id,
        default_context,
        default_effort,
        effort_options,
        context_options,
        openai_endpoint,
        openai_extra_params_enabled: input.model_type == ModelType::OpenAi
            && input.openai_extra_params_enabled,
        openai_extra_params: if input.model_type == ModelType::OpenAi {
            input.openai_extra_params.clone()
        } else {
            empty_object()
        },
        custom_headers_enabled: input.custom_headers_enabled,
        custom_headers: input.custom_headers.clone(),
        anthropic_extra_params_enabled: input.model_type == ModelType::Anthropic
            && input.anthropic_extra_params_enabled,
        anthropic_extra_params: if input.model_type == ModelType::Anthropic {
            input.anthropic_extra_params.clone()
        } else {
            empty_object()
        },
        context_window_tokens: positive(input.context_window_tokens, "context window")?,
        max_completion_tokens: positive(input.max_completion_tokens, "max completion tokens")?,
        anthropic_max_tokens: positive(input.anthropic_max_tokens, "Anthropic max tokens")?,
        thinking_budget_tokens: positive(input.thinking_budget_tokens, "thinking budget")?,
        supports_images: input.supports_images,
    };
    resolve_request_url(
        normalized.model_type,
        &normalized.base_url,
        &normalized.openai_endpoint,
        normalized.use_full_url,
    )?;
    Ok(normalized)
}

/// Returns the log-safe request URL: userinfo is removed and credential query
/// values are replaced. The caller still uses the original URL.
pub fn redact_url_credentials(value: &str) -> String {
    let Ok(mut url) = Url::parse(value) else {
        return "[UNPARSEABLE URL]".into();
    };
    if !matches!(url.scheme(), "http" | "https") {
        return value.to_owned();
    }
    if !url.username().is_empty() || url.password().is_some() {
        let _ = url.set_username("");
        let _ = url.set_password(None);
    }
    if url.query_pairs().any(|(key, _)| is_sensitive_name(&key)) {
        let pairs = url
            .query_pairs()
            .map(|(key, value)| {
                let value = if is_sensitive_name(&key) {
                    "REDACTED".into()
                } else {
                    value.into_owned()
                };
                (key.into_owned(), value)
            })
            .collect::<Vec<_>>();
        url.query_pairs_mut().clear().extend_pairs(pairs);
    }
    url.into()
}

/// Provider identity for grouping: the request URL host, lowercased. Saved
/// URLs are validated HTTP(S) URLs; the raw trimmed value is only a fallback.
pub fn provider_host(base_url: &str) -> String {
    let value = base_url.trim();
    Url::parse(value)
        .ok()
        .and_then(|url| url.host_str().map(str::to_lowercase))
        .unwrap_or_else(|| value.into())
}

pub fn normalize_request_url(value: &str) -> Result<String> {
    let value = value.trim();
    let url = Url::parse(value)
        .map_err(|error| Error::Config(format!("invalid model request URL: {error}")))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(Error::Config(
            "model request URL must be an HTTP(S) URL with a host".into(),
        ));
    }
    if url.fragment().is_some() {
        return Err(Error::Config(
            "model request URL cannot contain a fragment".into(),
        ));
    }
    Ok(value.into())
}

pub fn resolve_request_url(
    model_type: ModelType,
    base_url: &str,
    openai_endpoint: &str,
    use_full_url: bool,
) -> Result<String> {
    let base_url = normalize_request_url(base_url)?;
    let endpoint = match model_type {
        ModelType::OpenAi => normalize_openai_endpoint(openai_endpoint)?,
        ModelType::Anthropic => "/v1/messages".into(),
    };
    if use_full_url {
        return Ok(base_url);
    }
    append_standard_endpoint(&base_url, &endpoint)
}

fn append_standard_endpoint(base_url: &str, endpoint: &str) -> Result<String> {
    let mut url = Url::parse(base_url)
        .map_err(|error| Error::Config(format!("invalid model server URL: {error}")))?;
    let base_path = url.path().trim_end_matches('/').to_string();
    let endpoint = if has_trailing_version(&base_path) {
        endpoint.strip_prefix("/v1").unwrap_or(endpoint)
    } else {
        endpoint
    };
    url.set_path(&format!("{base_path}{endpoint}"));
    normalize_request_url(url.as_str())
}

pub(crate) fn has_trailing_version(path: &str) -> bool {
    let Some(segment) = path.rsplit('/').next() else {
        return false;
    };
    segment.strip_prefix('v').is_some_and(|digits| {
        !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
    })
}

pub fn is_sensitive_header(name: &str) -> bool {
    is_sensitive_name(name)
}

/// One normalized-name rule for credentials in headers, body keys, and URL query
/// parameters, split at separators and camelCase. Plurals are a finite list
/// (`keys`, `secrets`, `passwords`, `signatures`, `cookies`), never a trailing-`s`
/// heuristic; token counters such as `max_tokens` stay visible.
pub fn is_sensitive_name(name: &str) -> bool {
    const SENSITIVE_WORDS: &[&str] = &[
        "auth",
        "authorization",
        "bearer",
        "cookie",
        "cookies",
        "credential",
        "credentials",
        "key",
        "keys",
        "password",
        "passwords",
        "passwd",
        "privatekey",
        "secret",
        "secrets",
        "sig",
        "signature",
        "signatures",
    ];
    let words = secret_name_words(name);
    if words
        .iter()
        .any(|word| SENSITIVE_WORDS.contains(&word.as_str()))
    {
        return true;
    }
    let normalized = normalized_secret_name(name);
    const SENSITIVE_SUFFIXES: &[&str] = &[
        "accesskey",
        "accesskeys",
        "apikey",
        "apikeys",
        "authkey",
        "authkeys",
        "authorization",
        "credential",
        "credentials",
        "cookie",
        "cookies",
        "password",
        "passwords",
        "privatekey",
        "privatekeys",
        "secret",
        "secrets",
        "signature",
        "signatures",
    ];
    if SENSITIVE_SUFFIXES
        .iter()
        .any(|suffix| normalized.ends_with(suffix))
    {
        return true;
    }
    // `*token`/`*tokens` are credentials, but token counters keep the same
    // finite count-prefix exclusion as the singular rule. Bare `tokens` is not
    // a credential word.
    const TOKEN_COUNT_PREFIXES: &[&str] = &[
        "audio",
        "budget",
        "cache",
        "cached",
        "completion",
        "context",
        "count",
        "input",
        "limit",
        "max",
        "min",
        "num",
        "output",
        "prediction",
        "prompt",
        "reasoning",
        "total",
    ];
    let counted = |prefix: &str| {
        TOKEN_COUNT_PREFIXES
            .iter()
            .any(|word| prefix.ends_with(word))
            || words
                .iter()
                .any(|word| TOKEN_COUNT_PREFIXES.contains(&word.as_str()))
    };
    normalized
        .strip_suffix("token")
        .is_some_and(|prefix| !counted(prefix))
        || normalized
            .strip_suffix("tokens")
            .is_some_and(|prefix| !prefix.is_empty() && !counted(prefix))
}

fn secret_name_words(name: &str) -> Vec<String> {
    let chars = name.chars().collect::<Vec<_>>();
    let mut words = Vec::new();
    let mut current = String::new();
    for (index, ch) in chars.iter().enumerate() {
        if !ch.is_ascii_alphanumeric() {
            push_secret_word(&mut words, &mut current);
            continue;
        }
        let boundary = current.chars().last().is_some_and(|previous| {
            (previous.is_ascii_lowercase() || previous.is_ascii_digit()) && ch.is_ascii_uppercase()
        }) || (current
            .chars()
            .last()
            .is_some_and(|previous| previous.is_ascii_uppercase())
            && ch.is_ascii_uppercase()
            && chars
                .get(index + 1)
                .is_some_and(|next| next.is_ascii_lowercase()));
        if boundary {
            push_secret_word(&mut words, &mut current);
        }
        current.push(*ch);
    }
    push_secret_word(&mut words, &mut current);
    words
}

fn push_secret_word(words: &mut Vec<String>, current: &mut String) {
    if !current.is_empty() {
        words.push(std::mem::take(current).to_ascii_lowercase());
    }
}

fn normalized_secret_name(name: &str) -> String {
    name.chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .map(|ch| ch.to_ascii_lowercase())
        .collect()
}

/// 脱敏占位符:控制 API 用它替换已保存的密钥与敏感头值。编辑器原样往返
/// 即「未修改」(服务端回填),传回空串即「清除」;它不代表任何真实密钥内容。
pub const REDACTED_SECRET: &str = "••••••••";

pub(super) fn normalize_openai_endpoint(value: &str) -> Result<String> {
    match value.trim() {
        "" | OPENAI_RESPONSES_ENDPOINT => Ok(OPENAI_RESPONSES_ENDPOINT.into()),
        OPENAI_CHAT_ENDPOINT => Ok(OPENAI_CHAT_ENDPOINT.into()),
        value => Err(Error::Config(format!(
            "unsupported OpenAI endpoint: {value}"
        ))),
    }
}

/// Effort 取值的全局白名单;标准拼写 `xhigh`。每个模型各自保存其中的一
/// 个子集,运行期按轴成员口径消费;这里只做保存入口的取值域过滤。
pub(crate) const EFFORT_WHITELIST: &[&str] =
    &["none", "minimal", "low", "medium", "high", "xhigh", "max"];

/// Anthropic `output_config.effort`: low/medium/high are universal; `xhigh` and
/// `max` are model-dependent. `minimal`/`none` are not effort values; axis-level
/// `none`/`off` means reasoning off and never enters `output_config`.
pub const ANTHROPIC_EFFORT_OPTIONS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

/// 模型类型对应的 provider effort 取值域。`none`/`off` 是轴级禁用标记，不在这里；
/// 保存入口另行接受。
fn accepted_effort_options(model_type: ModelType) -> &'static [&'static str] {
    match model_type {
        ModelType::OpenAi => EFFORT_WHITELIST,
        ModelType::Anthropic => ANTHROPIC_EFFORT_OPTIONS,
    }
}

fn effort_allowed_list(model_type: ModelType) -> String {
    let mut allowed = accepted_effort_options(model_type).to_vec();
    for axis_disable in ["none", "off"] {
        if !allowed.contains(&axis_disable) {
            allowed.push(axis_disable);
        }
    }
    allowed.join(", ")
}

/// 保存轴取值校验：每个非空项必须是 provider 域值或 `none/off`。全空白轴
/// （非空输入但没有任何值）显式拒绝；真正的空轴由调用方解释为“无推理”。
fn effort_axis_domain_error(model_type: ModelType, effort_options: &[String]) -> Option<String> {
    let accepted = accepted_effort_options(model_type);
    let mut saw_value = false;
    for value in effort_options {
        let value = value.trim().to_ascii_lowercase();
        if value.is_empty() {
            continue;
        }
        saw_value = true;
        if matches!(value.as_str(), "none" | "off") || accepted.contains(&value.as_str()) {
            continue;
        }
        return Some(format!(
            "unsupported {} effort option: {value}; use one of {}",
            model_type.as_str(),
            effort_allowed_list(model_type)
        ));
    }
    if !saw_value && !effort_options.is_empty() {
        return Some("model effort axis must contain a supported value".into());
    }
    None
}

/// 默认归一：空轴不携带 effort 默认；非空轴优先采用显式默认（必须是轴成员
/// 或 `none/off`），否则回退轴首项。只在模型轴层做归一，不判断 provider 域：
/// provider 非法值由保存轴校验或最终请求体校验处理。
pub(crate) fn normalized_effort_default(
    effort_options: &[String],
    default_effort: Option<&str>,
) -> Option<String> {
    if effort_options.is_empty() {
        return None;
    }
    let default = default_effort
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| !value.is_empty());
    if let Some(default) = default {
        if matches!(default.as_str(), "none" | "off")
            || effort_options
                .iter()
                .any(|value| value.trim().eq_ignore_ascii_case(&default))
        {
            return Some(default);
        }
    }
    effort_options.first().cloned()
}

/// 保存入口的 Effort 轴归一,内置模型与插件覆盖共用:去空白、转小写、过滤
/// `accepted` 外取值、去重保序,为空时回退 `fallback`。`none`/`off` 不受 provider
/// 域限制;默认档位只在最终轴上或为禁用值时保留,否则取轴首项。只产生有效配置。
pub(crate) fn normalize_effort_axis(
    effort_options: &[String],
    default_effort: Option<&str>,
    accepted: &[&str],
    fallback: &[&str],
) -> (Vec<String>, String) {
    let mut options = Vec::with_capacity(effort_options.len());
    for value in effort_options {
        let value = value.trim().to_ascii_lowercase();
        // `none`/`off` describe the axis being disabled; they are not provider
        // effort enums, so keep them even when `accepted` omits them (Anthropic).
        let axis_disable = matches!(value.as_str(), "none" | "off");
        if (axis_disable || accepted.contains(&value.as_str())) && !options.contains(&value) {
            options.push(value);
        }
    }
    if options.is_empty() {
        options = fallback.iter().map(|value| (*value).into()).collect();
    }
    let default = default_effort
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| options.contains(value) || matches!(value.as_str(), "none" | "off"))
        .unwrap_or_else(|| options[0].clone());
    (options, default)
}

/// 显式空 Effort 轴与未提供轴都表示无 effort 覆盖:返回 `(None, None)`,
/// 不把宿主五档写成用户覆盖;默认值不能脱离轴单独存在。非空轴沿用宽松
/// 归一:过滤、去重,全无效时回填五档。
pub(crate) fn normalize_plugin_effort_override(
    effort_options: Option<Vec<String>>,
    default_effort: Option<String>,
) -> (Option<Vec<String>>, Option<String>) {
    if effort_options
        .as_deref()
        .is_none_or(|options| options.is_empty())
    {
        return (None, None);
    }
    let (options, default) = normalize_effort_axis(
        &effort_options.unwrap_or_default(),
        default_effort.as_deref(),
        EFFORT_WHITELIST,
        DEFAULT_EFFORT_OPTIONS,
    );
    (Some(options), Some(default))
}

fn positive(value: Option<u64>, label: &str) -> Result<Option<u64>> {
    match value {
        Some(0) => Err(Error::Config(format!("{label} must be greater than zero"))),
        value => Ok(value),
    }
}

fn required(value: &str, label: &str) -> Result<String> {
    let value = value.trim();
    if value.is_empty() {
        Err(Error::Config(format!("{label} cannot be empty")))
    } else {
        Ok(value.into())
    }
}

pub(crate) fn validate_object(value: &serde_json::Value, label: &str) -> Result<()> {
    if value.is_object() {
        Ok(())
    } else {
        Err(Error::Config(format!("{label} must be a JSON object")))
    }
}

pub(crate) fn validate_headers(value: &serde_json::Value) -> Result<()> {
    validate_object(value, "custom headers")?;
    for (name, value) in value.as_object().expect("validated object") {
        let header = reqwest::header::HeaderName::from_bytes(name.as_bytes())
            .map_err(|error| Error::Config(format!("invalid custom header name: {error}")))?;
        let _ = header;
        let value = value
            .as_str()
            .ok_or_else(|| Error::Config("custom header values must be strings".into()))?;
        reqwest::header::HeaderValue::from_str(value)
            .map_err(|error| Error::Config(format!("invalid custom header value: {error}")))?;
    }
    Ok(())
}

fn empty_object() -> serde_json::Value {
    serde_json::json!({})
}

pub const DEFAULT_EFFORT_OPTIONS: &[&str] = &["low", "medium", "high", "xhigh", "max"];
pub const DEFAULT_CONTEXT_OPTIONS: &[&str] = &["200k", "356k", "800k", "1m"];

fn default_effort_options() -> Vec<String> {
    DEFAULT_EFFORT_OPTIONS
        .iter()
        .map(|value| (*value).into())
        .collect()
}

fn default_context_options() -> Vec<String> {
    DEFAULT_CONTEXT_OPTIONS
        .iter()
        .map(|value| (*value).into())
        .collect()
}

fn empty_object_ref() -> &'static serde_json::Value {
    static EMPTY: std::sync::OnceLock<serde_json::Value> = std::sync::OnceLock::new();
    EMPTY.get_or_init(empty_object)
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReasoningSpec {
    pub enabled: bool,
    pub effort: Option<String>,
    #[serde(default)]
    pub explicitly_disabled: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ModelLatency {
    #[default]
    Standard,
    Fast,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ModelSpec {
    pub model_id: String,
    pub display_name: Option<String>,
    pub reasoning: ReasoningSpec,
    pub latency: ModelLatency,
    pub max_output_tokens: Option<u64>,
    pub context_window_tokens: Option<u64>,
    #[serde(default)]
    pub thinking_budget_tokens: Option<u64>,
    #[serde(default)]
    pub extra_params: serde_json::Value,
}

impl ModelSpec {
    pub fn new(model_id: impl Into<String>) -> Self {
        Self {
            model_id: model_id.into(),
            display_name: None,
            reasoning: ReasoningSpec::default(),
            latency: ModelLatency::Standard,
            max_output_tokens: None,
            context_window_tokens: None,
            thinking_budget_tokens: None,
            extra_params: serde_json::json!({}),
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/model/configuration.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/unit/model/configuration_save.rs"]
mod save_tests;

#[cfg(test)]
#[path = "../tests/unit/model/effort_defaults.rs"]
mod effort_default_tests;
