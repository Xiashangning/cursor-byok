//! Provider tool definitions and ordered tool-result content.
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Removes JSON Schema annotations that Cursor does not advertise for native
/// tools. Dynamic MCP schemas remain unchanged through `provider_parameters`.
pub fn strip_schema_artifacts(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(strip_schema_artifacts).collect()),
        Value::Object(object) => Value::Object(
            object
                .iter()
                .filter(|(key, _)| {
                    !matches!(
                        key.as_str(),
                        "$schema"
                            | "default"
                            | "definitions"
                            | "markdownDescription"
                            | "additionalProperties"
                    )
                })
                .map(|(key, value)| (key.clone(), strip_schema_artifacts(value)))
                .collect(),
        ),
        _ => value.clone(),
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub enum ToolSource {
    #[default]
    Builtin,
    DynamicMcp,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub parameters: Value,
    #[serde(skip)]
    pub source: ToolSource,
}

impl ToolDefinition {
    pub fn provider_parameters(&self) -> Value {
        match self.source {
            ToolSource::Builtin => strip_schema_artifacts(&self.parameters),
            ToolSource::DynamicMcp => self.parameters.clone(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToolResultPart {
    Text { text: String },
    Image { image: ToolResultImage },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ToolResultImage {
    Data {
        #[serde(with = "super::message::base64_bytes")]
        data: Vec<u8>,
        mime_type: String,
    },
    Blob {
        blob_id: String,
        mime_type: String,
    },
}

impl ToolResultImage {
    pub fn mime_type(&self) -> &str {
        match self {
            Self::Data { mime_type, .. } | Self::Blob { mime_type, .. } => mime_type,
        }
    }
}

impl ToolResultPart {
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text { text: text.into() }
    }

    pub fn image_data(data: Vec<u8>, mime_type: impl Into<String>) -> Self {
        Self::Image {
            image: ToolResultImage::Data {
                data,
                mime_type: mime_type.into(),
            },
        }
    }

    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text { text } => Some(text),
            Self::Image { .. } => None,
        }
    }
}

pub fn text_view(parts: &[ToolResultPart]) -> String {
    let mut view = String::new();
    for part in parts {
        let Some(text) = part.as_text() else { continue };
        if text.is_empty() {
            continue;
        }
        if !view.is_empty() {
            view.push_str("\n\n");
        }
        view.push_str(text);
    }
    view
}
