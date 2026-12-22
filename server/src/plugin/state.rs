//! Owns core-side persistence of plugin resources and model catalogs.
use serde::{Deserialize, Serialize};

use super::data::PluginDataStore;
use crate::{Error, Result};

/// 核心理解的资源运行状态;插件只能通过 draft/patch/report 改变它。
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum ResourceState {
    Ready,
    Cooling {
        #[serde(default, rename = "retryAtMs", skip_serializing_if = "Option::is_none")]
        retry_at_ms: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    Invalid {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
}

impl ResourceState {
    /// 冷却到期后自动恢复可用。
    pub fn is_ready(&self, now_ms: i64) -> bool {
        match self {
            Self::Ready => true,
            Self::Cooling { retry_at_ms, .. } => retry_at_ms.is_none_or(|at| at <= now_ms),
            Self::Invalid { .. } => false,
        }
    }
    pub fn effective(&self, now_ms: i64) -> Self {
        if self.is_ready(now_ms) {
            Self::Ready
        } else {
            self.clone()
        }
    }
}

/// 核心持久化的一条插件资源。`private_data` 只回传给插件。
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ResourceRecord {
    pub id: String,
    pub key: String,
    pub private_data: serde_json::Value,
    pub state: ResourceState,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

impl ResourceRecord {
    /// 传给插件的快照形状(SDK 的 ResourceSnapshot)。
    pub fn snapshot(&self, resource_type: &str) -> serde_json::Value {
        serde_json::json!({
            "id": self.id,
            "type": resource_type,
            "key": self.key,
            "privateData": self.private_data,
            "state": state_json(&self.state.effective(now_ms())),
        })
    }
}

fn state_json(state: &ResourceState) -> serde_json::Value {
    match state {
        ResourceState::Ready => serde_json::json!({ "status": "ready" }),
        ResourceState::Cooling {
            retry_at_ms,
            message,
        } => serde_json::json!({
            "status": "cooling",
            "retryAtMs": retry_at_ms,
            "message": message,
        }),
        ResourceState::Invalid { message } => serde_json::json!({
            "status": "invalid",
            "message": message,
        }),
    }
}

/// 插件返回的新资源(SDK 的 ResourceDraft)。
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResourceDraft {
    pub key: String,
    pub private_data: serde_json::Value,
    #[serde(default)]
    pub state: Option<ResourceStateInput>,
}

/// 插件对单条资源的部分更新(SDK 的 ResourcePatch)。
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResourcePatch {
    #[serde(default)]
    pub private_data: Option<serde_json::Value>,
    #[serde(default)]
    pub state: Option<ResourceStateInput>,
}

/// SDK 侧 camelCase 状态输入,转换成核心存储形状。
#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "status", rename_all = "kebab-case", deny_unknown_fields)]
pub enum ResourceStateInput {
    Ready,
    Cooling {
        #[serde(default, rename = "retryAtMs")]
        retry_at_ms: Option<i64>,
        #[serde(default)]
        message: Option<String>,
    },
    Invalid {
        #[serde(default)]
        message: Option<String>,
    },
}

impl From<ResourceStateInput> for ResourceState {
    fn from(input: ResourceStateInput) -> Self {
        match input {
            ResourceStateInput::Ready => Self::Ready,
            ResourceStateInput::Cooling {
                retry_at_ms,
                message,
            } => Self::Cooling {
                retry_at_ms,
                message,
            },
            ResourceStateInput::Invalid { message } => Self::Invalid { message },
        }
    }
}

/// 插件发现的一个模型(SDK 的 ModelDefinition),由核心整体替换目录。
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct StoredModel {
    pub id: String,
    pub display_name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub max_output_tokens: Option<u64>,
    #[serde(default)]
    pub images: bool,
    /// 插件给出的 effort 档位;为空时描述符回退到宿主的默认列表。
    #[serde(default)]
    pub effort_options: Vec<String>,
    /// 插件给出的上下文窗口;为空时描述符回退到宿主的默认列表。
    #[serde(default)]
    pub context_options: Vec<String>,
    #[serde(default)]
    pub private_data: serde_json::Value,
}

/// 选项列表按覆盖路径的同一规则归一:去空白、小写、丢空值、保序去重。
fn definition_options(
    object: &serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> Vec<String> {
    let mut options: Vec<String> = Vec::new();
    for value in object
        .get(key)
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(option) = value.as_str() else {
            continue;
        };
        let option = option.trim().to_ascii_lowercase();
        if !option.is_empty() && !options.contains(&option) {
            options.push(option);
        }
    }
    options
}

impl StoredModel {
    pub fn from_definition(value: &serde_json::Value) -> Result<Self> {
        let object = value
            .as_object()
            .ok_or_else(|| Error::Protocol("plugin model definition must be an object".into()))?;
        let id = object
            .get("id")
            .and_then(serde_json::Value::as_str)
            .filter(|id| !id.trim().is_empty())
            .ok_or_else(|| Error::Protocol("plugin model definition requires id".into()))?;
        let display_name = object
            .get("displayName")
            .and_then(serde_json::Value::as_str)
            .filter(|name| !name.trim().is_empty())
            .ok_or_else(|| {
                Error::Protocol("plugin model definition requires displayName".into())
            })?;
        let capabilities = object
            .get("capabilities")
            .and_then(|value| value.as_object());
        let capability = |name: &str| {
            capabilities
                .and_then(|value| value.get(name))
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
        };
        Ok(Self {
            id: id.to_owned(),
            display_name: display_name.to_owned(),
            description: object
                .get("description")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned),
            max_output_tokens: object
                .get("maxOutputTokens")
                .and_then(serde_json::Value::as_u64),
            images: capability("images"),
            effort_options: definition_options(object, "effortOptions"),
            context_options: definition_options(object, "contextOptions"),
            private_data: object
                .get("privateData")
                .cloned()
                .unwrap_or(serde_json::Value::Null),
        })
    }

    /// 传给插件的模型快照(SDK 的 ModelSnapshot)。
    pub fn snapshot(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.id,
            "displayName": self.display_name,
            "description": self.description,
            "maxOutputTokens": self.max_output_tokens,
            "effortOptions": self.effort_options,
            "contextOptions": self.context_options,
            "capabilities": { "images": self.images },
            "privateData": self.private_data,
        })
    }
}

/// 资源与模型目录的核心存储,构建在插件私有 JSON 文件之上。
#[derive(Clone)]
pub struct PluginStateStore {
    data: PluginDataStore,
}

pub struct UpsertOutcome {
    pub added: usize,
    pub updated: usize,
}

impl PluginStateStore {
    pub fn new(data: PluginDataStore) -> Self {
        Self { data }
    }

    pub async fn resources(
        &self,
        plugin_id: &str,
        resource_type: &str,
    ) -> Result<Vec<ResourceRecord>> {
        let value = self
            .data
            .read(plugin_id, &resource_key(resource_type))
            .await?;
        parse_records(value)
    }

    pub async fn upsert_resources(
        &self,
        plugin_id: &str,
        resource_type: &str,
        drafts: Vec<ResourceDraft>,
    ) -> Result<UpsertOutcome> {
        let now = now_ms();
        let mut outcome = UpsertOutcome {
            added: 0,
            updated: 0,
        };
        for draft in &drafts {
            if draft.key.trim().is_empty() {
                return Err(Error::Protocol("plugin resource draft requires key".into()));
            }
        }
        self.data
            .modify(plugin_id, &resource_key(resource_type), |value| {
                let mut records = parse_records(value)?;
                for draft in drafts {
                    let state = draft
                        .state
                        .map_or(ResourceState::Ready, ResourceState::from);
                    match records.iter_mut().find(|record| record.key == draft.key) {
                        Some(existing) => {
                            existing.private_data = draft.private_data;
                            existing.state = state;
                            existing.updated_at_ms =
                                now.max(existing.updated_at_ms.checked_add(1).ok_or_else(
                                    || Error::Protocol("plugin resource revision exhausted".into()),
                                )?);
                            outcome.updated += 1;
                        }
                        None => {
                            records.push(ResourceRecord {
                                id: uuid::Uuid::new_v4().to_string(),
                                key: draft.key,
                                private_data: draft.private_data,
                                state,
                                created_at_ms: now,
                                updated_at_ms: now,
                            });
                            outcome.added += 1;
                        }
                    }
                }
                Ok(serde_json::to_value(records)?)
            })
            .await?;
        Ok(outcome)
    }

    pub async fn apply_patch(
        &self,
        plugin_id: &str,
        resource_type: &str,
        resource: &ResourceRecord,
        patch: ResourcePatch,
    ) -> Result<()> {
        self.data
            .modify(plugin_id, &resource_key(resource_type), |value| {
                let mut records = parse_records(value)?;
                let record = records
                    .iter_mut()
                    .find(|record| record.id == resource.id)
                    .ok_or_else(|| {
                        Error::RunNotFound(format!("plugin resource {}", resource.id))
                    })?;
                if record.updated_at_ms != resource.updated_at_ms {
                    return Err(Error::Protocol(format!(
                        "plugin resource {} changed while the operation was running",
                        resource.id
                    )));
                }
                if let Some(private_data) = patch.private_data {
                    record.private_data = private_data;
                }
                if let Some(state) = patch.state {
                    record.state = state.into();
                }
                record.updated_at_ms =
                    now_ms().max(record.updated_at_ms.checked_add(1).ok_or_else(|| {
                        Error::Protocol("plugin resource revision exhausted".into())
                    })?);
                Ok(serde_json::to_value(records)?)
            })
            .await
    }

    pub async fn remove_resource(
        &self,
        plugin_id: &str,
        resource_type: &str,
        resource_id: &str,
    ) -> Result<ResourceRecord> {
        let mut removed: Option<ResourceRecord> = None;
        self.data
            .modify(plugin_id, &resource_key(resource_type), |value| {
                let mut records = parse_records(value)?;
                let index = records
                    .iter()
                    .position(|record| record.id == resource_id)
                    .ok_or_else(|| Error::RunNotFound(format!("plugin resource {resource_id}")))?;
                removed = Some(records.remove(index));
                Ok(serde_json::to_value(records)?)
            })
            .await?;
        Ok(removed.expect("remove_resource stashed the removed record"))
    }

    pub async fn models(&self, plugin_id: &str, provider_id: &str) -> Result<Vec<StoredModel>> {
        let value = self.data.read(plugin_id, &model_key(provider_id)).await?;
        if value.is_null() {
            return Ok(Vec::new());
        }
        Ok(serde_json::from_value(value)?)
    }

    /// True when any persisted plugin model catalog file exists under the
    /// plugin data root. Unreadable state returns an error so callers fail
    /// closed.
    pub async fn has_persisted_models(&self) -> Result<bool> {
        self.data.has_file_with_prefix("models-").await
    }

    pub async fn replace_models(
        &self,
        plugin_id: &str,
        provider_id: &str,
        models: &[StoredModel],
    ) -> Result<()> {
        self.data
            .update(
                plugin_id,
                &model_key(provider_id),
                &serde_json::to_value(models)?,
            )
            .await
    }

    #[cfg(test)]
    pub(super) async fn settings_ids(&self, plugin_id: &str) -> Result<(Vec<String>, Vec<String>)> {
        self.inventory_ids(plugin_id, true).await
    }

    /// Best-effort identity inventory used only before deleting plugin data:
    /// malformed keys or identities must not block the repair path.
    pub(super) async fn cleanup_ids(&self, plugin_id: &str) -> Result<(Vec<String>, Vec<String>)> {
        self.inventory_ids(plugin_id, false).await
    }

    async fn inventory_ids(
        &self,
        plugin_id: &str,
        strict: bool,
    ) -> Result<(Vec<String>, Vec<String>)> {
        let mut models = Vec::new();
        let mut accounts = Vec::new();
        for (key, value) in self.data.readable_values(plugin_id).await? {
            // Cleanup only needs the exact persisted identity; malformed state
            // or presentation fields must not prevent removal of known settings.
            let Some(records) = value.as_array() else {
                continue;
            };
            for record in records {
                let Some(id) = record.get("id").and_then(serde_json::Value::as_str) else {
                    continue;
                };
                if key.starts_with("resources-") {
                    accounts.push(id.to_owned());
                } else if let Some(provider_id) = key.strip_prefix("models-") {
                    if let Err(error) =
                        super::manifest::validate_id(provider_id, "plugin provider id")
                    {
                        if strict {
                            return Err(error);
                        }
                        tracing::warn!(plugin = plugin_id, key = %key, %error, "skipping malformed provider key during plugin data cleanup");
                        continue;
                    }
                    if id.trim().is_empty() {
                        if strict {
                            return Err(Error::Config("plugin model ID must not be blank".into()));
                        }
                        tracing::warn!(plugin = plugin_id, key = %key, "skipping blank model identity during plugin data cleanup");
                        continue;
                    }
                    models.push(crate::model::ModelDirectory::plugin_model_id(
                        plugin_id,
                        provider_id,
                        id,
                    ));
                }
            }
        }
        Ok((models, accounts))
    }

    pub async fn clear(&self, plugin_id: &str) -> Result<()> {
        self.data.clear(plugin_id).await
    }
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or_default()
}

fn parse_records(value: serde_json::Value) -> Result<Vec<ResourceRecord>> {
    if value.is_null() {
        return Ok(Vec::new());
    }
    Ok(serde_json::from_value(value)?)
}

fn resource_key(resource_type: &str) -> String {
    format!("resources-{resource_type}")
}

fn model_key(provider_id: &str) -> String {
    format!("models-{provider_id}")
}

#[cfg(test)]
#[path = "../tests/unit/plugin/state.rs"]
mod tests;
