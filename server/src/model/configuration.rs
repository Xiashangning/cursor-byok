//! Defines model and provider configuration.
use std::{collections::BTreeMap, fmt, str::FromStr};

use reqwest::Url;
use serde::{Deserialize, Serialize};
#[cfg(test)]
use sha2::{Digest, Sha256};

use crate::{Error, Result};

pub const OPENAI_RESPONSES_ENDPOINT: &str = "/v1/responses";
pub const OPENAI_CHAT_ENDPOINT: &str = "/v1/chat/completions";
pub const CODEX_USER_AGENT: &str = "codex_cli_rs/0.172.0 (external, cli)";
pub const CODEX_ORIGINATOR: &str = "codex_cli_rs";
pub const DEFAULT_OPENAI_HEADERS: &[(&str, &str)] = &[
    ("User-Agent", CODEX_USER_AGENT),
    ("originator", CODEX_ORIGINATOR),
];

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub enum ProviderType {
    #[serde(rename = "openai-chat")]
    OpenAiChat,
    #[serde(rename = "openai-responses")]
    OpenAiResponses,
    /// 插件执行的调用;协议细节在插件内部,核心只按统一事件流记录。
    #[serde(rename = "plugin")]
    Plugin,
}

impl ProviderType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenAiChat => "openai-chat",
            Self::OpenAiResponses => "openai-responses",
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
            "plugin" => Ok(Self::Plugin),
            _ => Err(Error::Config(format!("unsupported provider type: {value}"))),
        }
    }
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum SecretOperation {
    Preserve,
    Replace { value: String },
    Clear,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SecretOperationInput {
    op: String,
    #[serde(default)]
    value: Option<String>,
}

impl<'de> Deserialize<'de> for SecretOperation {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let input = SecretOperationInput::deserialize(deserializer)?;
        match (input.op.as_str(), input.value) {
            ("preserve", None) => Ok(Self::Preserve),
            ("clear", None) => Ok(Self::Clear),
            ("replace", Some(value)) => Ok(Self::Replace { value }),
            ("preserve" | "clear", Some(_)) => Err(serde::de::Error::custom(
                "secret operation does not accept a value",
            )),
            ("replace", None) => Err(serde::de::Error::missing_field("value")),
            _ => Err(serde::de::Error::unknown_variant(
                &input.op,
                &["preserve", "replace", "clear"],
            )),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PreserveHeaderOp {
    Preserve,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PreserveHeaderOperation {
    pub op: PreserveHeaderOp,
}

/// A complete target header entry: a literal replacement string or an explicit
/// preserve command. Omitting a header from the target map clears it.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum HeaderTarget {
    Literal(String),
    Preserve(PreserveHeaderOperation),
}

pub type HeaderTargetMap = BTreeMap<String, HeaderTarget>;

/// Complete OpenAI-only save target. Every non-secret field is replaced from
/// this input; secrets are explicit operations and never merged by omission.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ModelTargetInput {
    #[serde(default)]
    pub sort_order: i64,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub group_name: Option<String>,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub use_full_url: bool,
    pub api_key: SecretOperation,
    #[serde(default)]
    pub tooltip_data: String,
    #[serde(default)]
    pub model_id: String,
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
    #[serde(default)]
    pub custom_headers: HeaderTargetMap,
    #[serde(default)]
    pub context_window_tokens: Option<u64>,
    #[serde(default)]
    pub max_completion_tokens: Option<u64>,
    #[serde(default)]
    pub supports_images: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ModelBatchUpdateItem {
    pub current_hash: String,
    pub input: ModelTargetInput,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ModelConfigInput {
    #[serde(default)]
    pub sort_order: i64,
    pub display_name: String,
    /// 供应商分组的自定义显示名;同一 base_url 主机下的模型共享。
    #[serde(default)]
    pub group_name: Option<String>,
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
    pub context_window_tokens: Option<u64>,
    pub max_completion_tokens: Option<u64>,
    #[serde(default)]
    pub supports_images: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct ModelConfig {
    pub model_hash: String,
    pub sort_order: i64,
    pub display_name: String,
    pub group_name: Option<String>,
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
    pub context_window_tokens: Option<u64>,
    pub max_completion_tokens: Option<u64>,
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
            context_window_tokens: None,
            max_completion_tokens: None,
            supports_images: false,
            created_at_ms: 0,
            updated_at_ms: 0,
        }
    }
}

impl ModelConfig {
    /// Control API responses expose configuration shape without returning
    /// credentials. Output-only redaction replaces nonempty API keys and
    /// sensitive header values with `REDACTED_SECRET`; inputs use explicit
    /// preserve/replace/clear operations and never infer semantics from the marker.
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
            context_window_tokens: self.context_window_tokens,
            max_completion_tokens: self.max_completion_tokens,
            supports_images: self.supports_images,
        }
    }

    pub fn provider_type(&self) -> ProviderType {
        if self.openai_endpoint.trim().is_empty()
            || self.openai_endpoint.trim() == OPENAI_RESPONSES_ENDPOINT
        {
            ProviderType::OpenAiResponses
        } else {
            ProviderType::OpenAiChat
        }
    }

    pub fn request_url(&self) -> Result<String> {
        resolve_request_url(&self.base_url, &self.openai_endpoint, self.use_full_url)
    }

    pub fn max_output_tokens(&self) -> Option<u64> {
        self.max_completion_tokens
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
        if self.openai_extra_params_enabled {
            &self.openai_extra_params
        } else {
            empty_object_ref()
        }
    }

    pub fn configure(&self, model: &mut super::ModelSpec) {
        model.display_name = Some(self.display_name.clone());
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
        let in_domain = |value: &str| EFFORT_WHITELIST.contains(&value);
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
        // must reach the request as "no reasoning" and also beat a saved default.
        if matches!(effort.as_deref(), Some("none" | "off")) {
            model.reasoning.enabled = false;
            model.reasoning.effort = None;
            model.reasoning.explicitly_disabled = true;
            return;
        }

        // A value outside the provider domain is an explicit parameter error.
        // Keep it for the adapter's final request-body check.
        if effort.as_deref().is_some_and(|value| !in_domain(value)) {
            model.reasoning.effort = effort;
            model.reasoning.enabled = true;
            model.reasoning.explicitly_disabled = false;
            return;
        }

        // The saved axis declares reasoning when it has any non-disable entry.
        // Save rejects foreign values, while old rows are validated at the final
        // request body; the split lets a valid client effort survive a bad axis.
        let axis_supports_reasoning = self
            .effort_options
            .iter()
            .any(|value| effort_enables_reasoning(value));

        if !axis_supports_reasoning {
            // A valid client effort cannot add a capability the saved model
            // does not declare.
            effort = None;
        }

        model.reasoning.effort = effort;
        model.reasoning.enabled = model.reasoning.effort.is_some()
            || (axis_supports_reasoning && model.reasoning.enabled);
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
        find_context_option(&self.context_options, &value)
            .map(str::to_owned)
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

pub(crate) fn as_model_validation(error: Error) -> Error {
    match error {
        Error::Config(message) => Error::ModelValidation(message),
        other => other,
    }
}

fn secret_target_requires_base_url_binding(
    api_key: &SecretOperation,
    custom_headers: &HeaderTargetMap,
) -> bool {
    matches!(api_key, SecretOperation::Preserve)
        || custom_headers.iter().any(|(name, target)| {
            is_sensitive_header(name) && matches!(target, HeaderTarget::Preserve(_))
        })
}

fn canonical_base_url_matches(
    requested: &str,
    requested_use_full_url: bool,
    source: &ModelConfig,
) -> Result<bool> {
    Ok(
        normalize_base_url(requested, requested_use_full_url).map_err(as_model_validation)?
            == normalize_base_url(&source.base_url, source.use_full_url)
                .map_err(as_model_validation)?,
    )
}

fn resolve_api_key_target(
    input: &SecretOperation,
    source: Option<&ModelConfig>,
    base_url_unchanged: bool,
) -> Result<String> {
    match input {
        SecretOperation::Replace { value } => {
            let value = value.trim();
            if value.is_empty() {
                return Err(Error::ModelValidation(
                    "model API key cannot be empty".into(),
                ));
            }
            Ok(value.to_owned())
        }
        SecretOperation::Preserve => {
            let source = source.ok_or_else(|| {
                Error::ModelValidation("cannot preserve API key for a new model".into())
            })?;
            if !base_url_unchanged {
                return Err(Error::ModelValidation(
                    "preserving the API key requires an unchanged canonical base URL".into(),
                ));
            }
            let stored = source.api_key.trim();
            if stored.is_empty() {
                return Err(Error::ModelValidation(
                    "cannot preserve an API key that is not stored on the model".into(),
                ));
            }
            Ok(source.api_key.clone())
        }
        SecretOperation::Clear => Err(Error::ModelValidation(
            "saved built-in models cannot clear the API key".into(),
        )),
    }
}

fn resolve_header_targets(
    targets: &HeaderTargetMap,
    source: Option<&ModelConfig>,
    base_url_unchanged: bool,
) -> Result<serde_json::Map<String, serde_json::Value>> {
    let mut headers = serde_json::Map::with_capacity(targets.len());
    for (name, target) in targets {
        match target {
            HeaderTarget::Literal(value) => {
                headers.insert(name.clone(), serde_json::Value::String(value.clone()));
            }
            HeaderTarget::Preserve(PreserveHeaderOperation {
                op: PreserveHeaderOp::Preserve,
            }) => {
                let source = source.ok_or_else(|| {
                    Error::ModelValidation(format!(
                        "cannot preserve custom header '{name}' for a new model"
                    ))
                })?;
                if is_sensitive_header(name) && !base_url_unchanged {
                    return Err(Error::ModelValidation(format!(
                        "preserving custom header '{name}' requires an unchanged canonical base URL"
                    )));
                }
                let stored = source
                    .custom_headers
                    .as_object()
                    .and_then(|stored| {
                        stored
                            .iter()
                            .find(|(key, _)| key.eq_ignore_ascii_case(name))
                            .and_then(|(_, value)| value.as_str())
                    })
                    .ok_or_else(|| {
                        Error::ModelValidation(format!(
                            "custom header '{name}' is not stored on the source model"
                        ))
                    })?;
                headers.insert(name.clone(), serde_json::Value::String(stored.to_owned()));
            }
        }
    }
    Ok(headers)
}

/// Resolves discovery's explicit API-key and header operations against an
/// optional source model. Disabled custom headers are ignored before any URL
/// binding or validation check. Preserved credentials bind only to the
/// canonically normalized `base_url`.
pub(crate) fn resolve_discovery_credentials(
    base_url: &str,
    api_key: &SecretOperation,
    custom_headers_enabled: bool,
    custom_headers: &HeaderTargetMap,
    source: Option<&ModelConfig>,
) -> Result<(String, serde_json::Value)> {
    if matches!(api_key, SecretOperation::Clear) {
        return Err(Error::ModelValidation(
            "model discovery cannot clear the API key".into(),
        ));
    }
    let empty_headers = HeaderTargetMap::new();
    let effective_headers = if custom_headers_enabled {
        custom_headers
    } else {
        &empty_headers
    };
    let requests_preserve = secret_target_requires_base_url_binding(api_key, effective_headers);
    let base_url_unchanged = if requests_preserve {
        let source = source.ok_or_else(|| {
            Error::ModelValidation(
                "preserving model discovery credentials requires the source model".into(),
            )
        })?;
        canonical_base_url_matches(base_url, source.use_full_url, source)?
    } else {
        false
    };
    let api_key = resolve_api_key_target(api_key, source, base_url_unchanged)?;
    let headers = if custom_headers_enabled {
        let headers = resolve_header_targets(effective_headers, source, base_url_unchanged)?;
        let value = serde_json::Value::Object(headers);
        validate_headers(&value).map_err(as_model_validation)?;
        value
    } else {
        empty_object()
    };
    Ok((api_key, headers))
}

/// Resolves a complete target input against an optional stored/source model.
/// Built-in secrets are explicit operations; preserving the API key or a
/// sensitive header requires an unchanged canonical `base_url` and an existing
/// stored value. Non-sensitive headers are ordinary editable values and never
/// trigger the base-URL guard; literal values, including `REDACTED_SECRET`, are
/// ordinary input and never trigger preserve behavior.
pub fn resolve_model_target(
    input: &ModelTargetInput,
    source: Option<&ModelConfig>,
) -> Result<ModelConfigInput> {
    let target_base_url =
        normalize_base_url(&input.base_url, input.use_full_url).map_err(as_model_validation)?;
    let base_url_unchanged =
        if secret_target_requires_base_url_binding(&input.api_key, &input.custom_headers) {
            match source {
                Some(model) => {
                    canonical_base_url_matches(&input.base_url, input.use_full_url, model)?
                }
                None => false,
            }
        } else {
            false
        };

    let api_key = resolve_api_key_target(&input.api_key, source, base_url_unchanged)?;
    let headers = resolve_header_targets(&input.custom_headers, source, base_url_unchanged)?;
    let headers = serde_json::Value::Object(headers);

    let raw = ModelConfigInput {
        sort_order: input.sort_order,
        display_name: input.display_name.clone(),
        group_name: input.group_name.clone(),
        base_url: target_base_url,
        use_full_url: input.use_full_url,
        api_key,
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
        custom_headers: headers,
        context_window_tokens: input.context_window_tokens,
        max_completion_tokens: input.max_completion_tokens,
        supports_images: input.supports_images,
    };
    normalize_model_input(&raw)
}

pub fn normalize_model_input(input: &ModelConfigInput) -> Result<ModelConfigInput> {
    normalize_model_input_inner(input).map_err(as_model_validation)
}

fn normalize_model_input_inner(input: &ModelConfigInput) -> Result<ModelConfigInput> {
    let display_name = required(&input.display_name, "model display name")?;
    let group_name = input
        .group_name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(String::from);
    let base_url = normalize_base_url(&input.base_url, input.use_full_url)?;
    let api_key = required(&input.api_key, "model API key")?;
    let tooltip_data = input.tooltip_data.trim().to_owned();
    let model_id = required(&input.model_id, "model ID")?;
    let fast_model_id = input.fast_model_id.trim().to_owned();
    // An explicitly empty axis means this model has no reasoning parameter;
    // missing fields use the serde default. `none`/`off` stay in a non-empty axis
    // as axis-level disables, and an off-axis default falls back to the first option.
    let (effort_options, default_effort) = if input.effort_options.is_empty() {
        (Vec::new(), None)
    } else {
        if let Some(message) = effort_axis_domain_error(&input.effort_options) {
            return Err(Error::Config(message));
        }
        let (options, default) = normalize_effort_axis(
            &input.effort_options,
            input.default_effort.as_deref(),
            EFFORT_WHITELIST,
            EFFORT_WHITELIST,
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
            requested_default
                .as_deref()
                .and_then(|requested| find_context_option(&context_options, requested))
                .map(str::to_owned)
        })
        .or_else(|| context_options.first().cloned());
    let openai_endpoint = normalize_openai_endpoint(&input.openai_endpoint)?;
    validate_object(&input.openai_extra_params, "OpenAI extra params")?;
    validate_headers(&input.custom_headers)?;

    let normalized = ModelConfigInput {
        sort_order: input.sort_order.max(0),
        display_name,
        group_name,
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
        openai_extra_params_enabled: input.openai_extra_params_enabled,
        openai_extra_params: input.openai_extra_params.clone(),
        custom_headers_enabled: input.custom_headers_enabled,
        custom_headers: input.custom_headers.clone(),
        context_window_tokens: positive(input.context_window_tokens, "context window")?,
        max_completion_tokens: positive(input.max_completion_tokens, "max completion tokens")?,
        supports_images: input.supports_images,
    };
    resolve_request_url(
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

fn parse_request_url(value: &str) -> Result<Url> {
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
    Ok(url)
}

pub fn normalize_request_url(value: &str) -> Result<String> {
    let url = parse_request_url(value)?;
    let serialized = url.as_str();
    let Some((path_start, path_end)) = url_path_bounds(serialized) else {
        return Ok(serialized.to_owned());
    };
    let path = &serialized[path_start..path_end];
    let canonical_path = match path.trim_end_matches('/') {
        "" => "/",
        trimmed => trimmed,
    };
    if canonical_path == path {
        Ok(serialized.to_owned())
    } else {
        Ok(format!(
            "{}{}{}",
            &serialized[..path_start],
            canonical_path,
            &serialized[path_end..]
        ))
    }
}

fn normalize_full_request_url(value: &str) -> Result<String> {
    Ok(parse_request_url(value)?.as_str().to_owned())
}

pub(crate) fn normalize_base_url(value: &str, use_full_url: bool) -> Result<String> {
    if use_full_url {
        normalize_full_request_url(value)
    } else {
        normalize_request_url(value)
    }
}

fn url_path_bounds(serialized: &str) -> Option<(usize, usize)> {
    let authority_end = serialized.find("://")? + 3;
    let path_start = serialized[authority_end..]
        .find('/')
        .map(|i| authority_end + i)?;
    let path_end = serialized[path_start..]
        .find('?')
        .map(|i| path_start + i)
        .unwrap_or(serialized.len());
    Some((path_start, path_end))
}

pub fn resolve_request_url(
    base_url: &str,
    openai_endpoint: &str,
    use_full_url: bool,
) -> Result<String> {
    if use_full_url {
        let base_url = normalize_full_request_url(base_url)?;
        normalize_openai_endpoint(openai_endpoint)?;
        return Ok(base_url);
    }
    let base_url = normalize_request_url(base_url)?;
    let endpoint = normalize_openai_endpoint(openai_endpoint)?;
    append_standard_endpoint(&base_url, &endpoint)
}

fn append_standard_endpoint(base_url: &str, endpoint: &str) -> Result<String> {
    let url = Url::parse(base_url)
        .map_err(|error| Error::Config(format!("invalid model server URL: {error}")))?;
    let serialized = url.as_str();
    let Some((path_start, path_end)) = url_path_bounds(serialized) else {
        return normalize_request_url(url.as_str());
    };
    let base_path = serialized[path_start..path_end].trim_end_matches('/');
    let endpoint = if has_trailing_version(base_path) {
        endpoint.strip_prefix("/v1").unwrap_or(endpoint)
    } else {
        endpoint
    };
    let resolved = format!(
        "{}{}{}{}",
        &serialized[..path_start],
        base_path,
        endpoint,
        &serialized[path_end..]
    );
    normalize_request_url(&resolved)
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

/// Output-only redaction marker for nonempty saved API keys and sensitive
/// header values. Explicit replace input stores it literally; omission of a
/// header clears it and built-in API-key clear is rejected.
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

/// `none`/`off` are axis-level disable markers, not provider effort levels.
/// A model declares reasoning only when at least one saved effort value can
/// enable it. Shared by model configuration and the Cursor model catalog.
pub(crate) fn effort_enables_reasoning(value: &str) -> bool {
    let value = value.trim();
    !value.is_empty() && !value.eq_ignore_ascii_case("none") && !value.eq_ignore_ascii_case("off")
}

/// provider effort 取值域。`none`/`off` 是轴级禁用标记，不在这里；
/// 保存入口另行接受。
fn effort_allowed_list() -> String {
    let mut allowed = EFFORT_WHITELIST.to_vec();
    for axis_disable in ["none", "off"] {
        if !allowed.contains(&axis_disable) {
            allowed.push(axis_disable);
        }
    }
    allowed.join(", ")
}

/// 保存轴取值校验：每个非空项必须是 provider 域值或 `none/off`。全空白轴
/// （非空输入但没有任何值）显式拒绝；真正的空轴由调用方解释为“无推理”。
fn effort_axis_domain_error(effort_options: &[String]) -> Option<String> {
    let mut saw_value = false;
    for value in effort_options {
        let value = value.trim().to_ascii_lowercase();
        if value.is_empty() {
            continue;
        }
        saw_value = true;
        if matches!(value.as_str(), "none" | "off") || EFFORT_WHITELIST.contains(&value.as_str()) {
            continue;
        }
        return Some(format!(
            "unsupported effort option: {value}; use one of {}",
            effort_allowed_list()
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
        // effort enums and stay even when `accepted` omits them.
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

/// 精确匹配优先；否则按 token 等值匹配，返回保存轴上的规范字符串。
fn find_context_option<'a>(options: &'a [String], requested: &str) -> Option<&'a str> {
    options
        .iter()
        .find(|option| option.as_str() == requested)
        .or_else(|| {
            let tokens = super::parse_token_count(requested)?;
            options
                .iter()
                .find(|option| super::parse_token_count(option) == Some(tokens))
        })
        .map(String::as_str)
}

/// 保存入口的 Context 轴归一,插件覆盖使用:去空白、转小写、去重保序;
/// 显式空/缺省轴重置轴与默认;非空轴默认取轴上的显式值(含 token 等值匹配)
/// 或回退轴首项,与运行时默认口径一致。
pub(crate) fn normalize_plugin_context_override(
    context_options: Option<Vec<String>>,
    default_context: Option<String>,
) -> (Option<Vec<String>>, Option<String>) {
    let mut options = Vec::new();
    for value in context_options.unwrap_or_default() {
        let value = value.trim().to_ascii_lowercase();
        if !value.is_empty() && !options.contains(&value) {
            options.push(value);
        }
    }
    if options.is_empty() {
        return (None, None);
    }
    let requested = default_context
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| !value.is_empty());
    let default = requested
        .as_deref()
        .and_then(|value| find_context_option(&options, value))
        .map(str::to_owned)
        .unwrap_or_else(|| options[0].clone());
    (Some(options), Some(default))
}

/// 显式空 Effort 轴与未提供轴都表示无 effort 覆盖:返回 `(None, None)`,
/// 不把宿主五档写成用户覆盖;默认值不能脱离轴单独存在。非空轴沿用宽松
/// 归一:过滤、去重,全无效时回填五档。
pub(crate) fn normalize_plugin_effort_override(
    effort_options: Option<Vec<String>>,
    default_effort: Option<String>,
) -> (Option<Vec<String>>, Option<String>) {
    let has_value = effort_options
        .as_deref()
        .is_some_and(|options| options.iter().any(|value| !value.trim().is_empty()));
    if !has_value {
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

pub(crate) fn default_effort_options() -> Vec<String> {
    DEFAULT_EFFORT_OPTIONS
        .iter()
        .map(|value| (*value).into())
        .collect()
}

pub(crate) fn default_context_options() -> Vec<String> {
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
