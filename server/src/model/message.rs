//! Provider-visible message content. Local conversation history is owned by
//! the Node hosted session; these types are only inference/provider DTOs.
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ToolCallContent {
    pub index: usize,
    pub call_id: String,
    pub name: String,
    pub arguments: Value,
    /// Original wire argument text when the client sent one. Provider adapters
    /// prefer it over re-serializing `arguments`, so patch text stays exact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_arguments: Option<String>,
}

impl ToolCallContent {
    pub fn arguments_text(&self) -> crate::Result<String> {
        if let Some(raw) = self.raw_arguments.as_deref() {
            return Ok(raw.to_owned());
        }
        match &self.arguments {
            Value::String(text) => Ok(text.clone()),
            value => Ok(serde_json::to_string(value)?),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ToolResultContent {
    pub call_id: String,
    pub name: String,
    pub parts: Vec<super::ToolResultPart>,
    pub is_error: bool,
    #[serde(skip)]
    pub provider_parts: Vec<ContentPart>,
}

impl ToolResultContent {
    pub fn text_view(&self) -> String {
        super::text_view(&self.parts)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ProviderReplayState {
    pub provider_kind: String,
    pub value: Value,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentPart {
    Text {
        text: String,
    },
    Image {
        mime_type: String,
        #[serde(with = "base64_bytes")]
        data: Vec<u8>,
    },
}

/// One provider-visible reasoning block. `signature` and `redacted_data` are
/// provider-private values the runtime round-trips; we never interpret them.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ReasoningPart {
    #[serde(default)]
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    #[serde(default)]
    pub redacted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redacted_data: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lineage_tag: Option<String>,
}

/// Assistant content in the exact order the runtime sent it. The joined
/// `text`/`thinking`/`calls` fields remain the canonical view; adapters use
/// `parts` when it is non-empty so interleaved reasoning and tool calls keep
/// their provider-visible order.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AssistantPart {
    Reasoning(ReasoningPart),
    Text { text: String },
    ToolCall(ToolCallContent),
}

/// `openai_phase` is tri-state on the wire: absent, explicit null, or a value.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OpenAiPhase {
    #[default]
    Unset,
    Null,
    Value(String),
}

impl OpenAiPhase {
    pub fn is_unset(&self) -> bool {
        matches!(self, Self::Unset)
    }

    pub fn value(&self) -> Option<&str> {
        match self {
            Self::Value(value) => Some(value),
            Self::Unset | Self::Null => None,
        }
    }
}

pub(crate) mod base64_bytes {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S>(data: &[u8], serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&STANDARD.encode(data))
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Vec<u8>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let encoded = String::deserialize(deserializer)?;
        STANDARD.decode(encoded).map_err(serde::de::Error::custom)
    }
}
