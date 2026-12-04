//! Model identity lookup, name resolution, and cross-source collision validation.
use std::collections::{BTreeMap, HashMap};

use sha2::{Digest, Sha256};

use crate::{model::ModelConfig, plugin::PluginModelDescriptor, Error, Result};

use super::{
    ModelConfigInput, ModelType, ModelVariantAxis, ModelVariantParts, OPENAI_RESPONSES_ENDPOINT,
};

/// Canonical configured-model facts retained by the directory. Runtime
/// `ModelSpec`, wire projection, and persistence policies consume this source
/// data without rediscovering it from separate stores.
#[derive(Clone, Debug)]
pub enum ConfiguredModel {
    Builtin(ModelConfig),
    Plugin(PluginModelDescriptor),
}

/// 目录条目:统一 ID + 展示名 + 上游模型名 + 来源 + 参数轴。
#[derive(Clone, Debug)]
pub struct DirectoryEntry {
    pub id: String,
    pub display_name: String,
    /// 供应商实际使用的上游模型名(内置的 model_id 或插件 model_id)。
    pub upstream_model_id: String,
    pub model: ConfiguredModel,
    pub axis: ModelVariantAxis,
    availability: ModelAvailability,
}

/// One configured model's execution outcome. Draft is also the catalog
/// publication boundary; other incomplete built-ins remain editable and visible.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelAvailability {
    Available,
    Draft,
    MissingBaseUrl,
    MissingApiKey,
    InvalidRequestUrl(String),
}

impl DirectoryEntry {
    pub fn availability(&self) -> &ModelAvailability {
        &self.availability
    }
}

fn builtin_availability(model: &ModelConfig) -> ModelAvailability {
    if model.is_draft() {
        return ModelAvailability::Draft;
    }
    if model.base_url.trim().is_empty() {
        return ModelAvailability::MissingBaseUrl;
    }
    if model.api_key.trim().is_empty() {
        return ModelAvailability::MissingApiKey;
    }
    match model.request_url() {
        Ok(_) => ModelAvailability::Available,
        Err(error) => ModelAvailability::InvalidRequestUrl(error.to_string()),
    }
}

/// 唯一匹配函数的结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolution {
    /// 唯一命中:统一 ID + 变体分量(输入是变体 slug 时携带)。
    Matched {
        id: String,
        parts: Option<ModelVariantParts>,
    },
    /// 名称命中多个模型:返回全部候选 ID,禁止按遍历顺序任选。
    Ambiguous { candidates: Vec<String> },
    /// 目录中没有任何模型命中。
    NotFound,
}

/// 合并目录。构建时检测 ID 冲突,冲突返回明确错误。
/// `Default` 是空目录(无模型),运行时目录由 `new` 构建。
#[derive(Clone, Debug, Default)]
pub struct ModelDirectory {
    entries: BTreeMap<String, DirectoryEntry>,
    /// Stable source order for catalog publication; the map is lookup-only.
    order: Vec<String>,
    /// 名称索引:NOCASE 匹配名(展示名/上游模型名)→ 候选 ID 集合。
    name_index: HashMap<String, Vec<String>>,
}

impl ModelDirectory {
    /// Normalizes a built-in configuration before computing its persisted ID.
    pub fn model_hash(input: &ModelConfigInput) -> Result<String> {
        let normalized = super::normalize_model_input(input)?;
        Self::builtin_model_id(&normalized)
    }

    /// Newline-separated protocol, request URL, upstream model, and API key.
    /// The API key remains part of this persisted identity preimage.
    pub fn builtin_model_id(input: &ModelConfigInput) -> Result<String> {
        let request_url = super::resolve_request_url(
            input.model_type,
            &input.base_url,
            &input.openai_endpoint,
            input.use_full_url,
        )?;
        let protocol = match input.model_type {
            ModelType::Anthropic => "anthropic",
            ModelType::OpenAi
                if super::configuration::normalize_openai_endpoint(&input.openai_endpoint)?
                    == OPENAI_RESPONSES_ENDPOINT =>
            {
                "openai-responses"
            }
            ModelType::OpenAi => "openai-chat",
        };
        Ok(short_id(&format!(
            "{protocol}\n{request_url}\n{}\n{}",
            input.model_id, input.api_key
        )))
    }

    /// Stable 6-hex identity for a plugin/provider/upstream tuple. Length
    /// prefixes keep arbitrary content unambiguous before hashing.
    pub fn plugin_model_id(plugin_id: &str, provider_id: &str, upstream_model_id: &str) -> String {
        let mut preimage = String::from("plugin-model-id");
        for part in [plugin_id, provider_id, upstream_model_id] {
            preimage.push('\n');
            preimage.push_str(&part.len().to_string());
            preimage.push(':');
            preimage.push_str(part);
        }
        short_id(&preimage)
    }

    pub fn new(models: &[ModelConfig], plugin_models: &[PluginModelDescriptor]) -> Result<Self> {
        let mut entries = BTreeMap::new();
        let mut order = Vec::new();
        let mut name_index: HashMap<String, Vec<String>> = HashMap::new();
        for model in models {
            let id = model.model_hash.clone();
            if let Some(existing) = entries.get(&id) {
                return Err(conflict(&id, existing, &describe_builtin(model)));
            }
            let axis = model.variant_axis();
            index_name(&mut name_index, &id, &model.display_name);
            index_name(&mut name_index, &id, &model.model_id);
            order.push(id.clone());
            entries.insert(
                id,
                DirectoryEntry {
                    id: model.model_hash.clone(),
                    display_name: model.display_name.clone(),
                    upstream_model_id: model.model_id.clone(),
                    model: ConfiguredModel::Builtin(model.clone()),
                    axis,
                    availability: builtin_availability(model),
                },
            );
        }
        for descriptor in plugin_models {
            let id = descriptor.id.clone();
            if let Some(existing) = entries.get(&id) {
                return Err(conflict(&id, existing, &describe_plugin(descriptor)));
            }
            let axis = descriptor.variant_axis();
            index_name(&mut name_index, &id, &descriptor.display_name);
            index_name(&mut name_index, &id, &descriptor.model_id);
            order.push(id.clone());
            entries.insert(
                id,
                DirectoryEntry {
                    id: descriptor.id.clone(),
                    display_name: descriptor.display_name.clone(),
                    upstream_model_id: descriptor.model_id.clone(),
                    model: ConfiguredModel::Plugin(descriptor.clone()),
                    axis,
                    availability: ModelAvailability::Available,
                },
            );
        }
        for candidates in name_index.values_mut() {
            candidates.sort();
        }
        Ok(Self {
            entries,
            order,
            name_index,
        })
    }

    pub fn get(&self, id: &str) -> Option<&DirectoryEntry> {
        self.entries.get(id)
    }

    /// Catalog-visible configured entries in source order. Drafts stay in the
    /// directory for editing and resolution but are never published.
    pub fn published(&self) -> impl Iterator<Item = &DirectoryEntry> {
        self.order.iter().filter_map(|id| {
            self.entries
                .get(id)
                .filter(|entry| !matches!(entry.availability, ModelAvailability::Draft))
        })
    }

    /// Execution and execution-backed selection share this fail-closed gate.
    pub fn require_available(&self, id: &str) -> Result<&DirectoryEntry> {
        let entry = self
            .entries
            .get(id)
            .ok_or_else(|| Error::Config(format!("model '{id}' is not configured")))?;
        match &entry.availability {
            ModelAvailability::Available => Ok(entry),
            ModelAvailability::Draft => Err(Error::Config(format!(
                "model '{id}' is a draft: missing model_id"
            ))),
            ModelAvailability::MissingBaseUrl => Err(Error::Config(format!(
                "model '{id}' must define a base URL"
            ))),
            ModelAvailability::MissingApiKey => Err(Error::Config(format!(
                "model '{id}' must define an API key"
            ))),
            ModelAvailability::InvalidRequestUrl(error) => Err(Error::Config(format!(
                "model '{id}' has an invalid request URL: {error}"
            ))),
        }
    }

    /// 运行期目录:全部内置配置 + 已配置插件模型(禁用与未配置的插件模型不在其内)。
    pub async fn configured(
        store: &crate::store::Store,
        plugins: Option<&crate::plugin::PluginRegistry>,
    ) -> Result<Self> {
        let plugin_models = match plugins {
            Some(plugins) => plugins.configured_models().await?,
            None => Vec::new(),
        };
        Self::new(&store.models().await?, &plugin_models)
    }

    /// 唯一匹配:精确 ID(区分大小写)→ 变体 slug → 名称(NOCASE)。
    /// 歧义必须返回候选,禁止按遍历顺序取第一个。
    pub fn resolve(&self, key: &str) -> Resolution {
        let exact = self.resolve_exact(key);
        if !matches!(exact, Resolution::NotFound) {
            return exact;
        }
        if super::is_local_model_identity(key) {
            return Resolution::NotFound;
        }
        let lowercase = key.to_ascii_lowercase();
        let candidates = self
            .name_index
            .get(&lowercase)
            .map(Vec::as_slice)
            .unwrap_or_default();
        match candidates {
            [] => Resolution::NotFound,
            [id] => Resolution::Matched {
                id: id.clone(),
                parts: None,
            },
            _ => Resolution::Ambiguous {
                candidates: candidates.to_vec(),
            },
        }
    }

    /// Cursor wire routing accepts local identities only, never display or
    /// upstream names that may also identify an official model.
    pub fn resolve_exact(&self, key: &str) -> Resolution {
        if let Some(entry) = self.entries.get(key) {
            return Resolution::Matched {
                id: entry.id.clone(),
                parts: None,
            };
        }
        let lowercase = key.to_ascii_lowercase();
        for entry in self.entries.values() {
            if let Some(parts) = entry.axis.parse_slug(&entry.id, key).or_else(|| {
                // Normalize variant parameters; model IDs are already lowercase.
                entry.axis.parse_slug(&entry.id, &lowercase)
            }) {
                return Resolution::Matched {
                    id: entry.id.clone(),
                    parts: Some(parts),
                };
            }
        }
        Resolution::NotFound
    }

    /// 目录中是否含有该 ID(仅精确匹配)。
    pub fn contains(&self, id: &str) -> bool {
        self.entries.contains_key(id)
    }

    /// 为无变体分量输入解析默认变体;无 context 轴时返回 None。
    pub fn default_parts(&self, id: &str) -> Option<ModelVariantParts> {
        self.entries
            .get(id)
            .and_then(|entry| entry.axis.default_parts())
    }
}

fn short_id(preimage: &str) -> String {
    let digest = Sha256::digest(preimage.as_bytes());
    hex::encode(&digest[..3])
}

fn index_name(index: &mut HashMap<String, Vec<String>>, id: &str, name: &str) {
    let key = name.to_ascii_lowercase();
    if key.is_empty() {
        return;
    }
    let entry = index.entry(key).or_default();
    if !entry.iter().any(|candidate| candidate == id) {
        entry.push(id.to_string());
    }
}

fn conflict(id: &str, existing: &DirectoryEntry, other: &str) -> Error {
    Error::Config(format!(
        "model ID conflict: '{id}' maps to both {} and {other}; refusing to pick one silently",
        describe_entry(existing),
    ))
}

fn describe_entry(entry: &DirectoryEntry) -> String {
    match &entry.model {
        ConfiguredModel::Builtin(_) => format!("built-in model '{}'", entry.display_name),
        ConfiguredModel::Plugin(plugin) => {
            format!("plugin model '{}'", plugin.display_name)
        }
    }
}

fn describe_builtin(model: &ModelConfig) -> String {
    format!("built-in model '{}'", model.display_name)
}

fn describe_plugin(descriptor: &PluginModelDescriptor) -> String {
    format!(
        "plugin model '{}' from plugin '{}'",
        descriptor.display_name, descriptor.plugin_name
    )
}

#[cfg(test)]
#[path = "../tests/unit/model/directory.rs"]
mod tests;
