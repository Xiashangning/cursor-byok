//! Server-owned editor defaults for the OpenAI-only built-in model template.
use std::collections::BTreeMap;

use serde::Serialize;

use crate::model::{
    default_context_options, default_effort_options, DEFAULT_OPENAI_HEADERS,
    OPENAI_RESPONSES_ENDPOINT,
};

#[derive(Clone, Debug, Serialize)]
pub struct ModelEditorDefaults {
    pub sort_order: i64,
    pub group_name: Option<String>,
    pub base_url: String,
    pub use_full_url: bool,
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
    pub custom_headers: BTreeMap<String, String>,
    pub context_window_tokens: Option<u64>,
    pub max_completion_tokens: Option<u64>,
    pub supports_images: bool,
}

pub fn editor_defaults() -> ModelEditorDefaults {
    ModelEditorDefaults {
        sort_order: 0,
        group_name: None,
        base_url: String::new(),
        use_full_url: false,
        tooltip_data: String::new(),
        model_id: String::new(),
        fast_model_id: String::new(),
        default_context: None,
        default_effort: None,
        effort_options: default_effort_options(),
        context_options: default_context_options(),
        openai_endpoint: OPENAI_RESPONSES_ENDPOINT.into(),
        openai_extra_params_enabled: false,
        openai_extra_params: serde_json::json!({}),
        custom_headers_enabled: false,
        custom_headers: DEFAULT_OPENAI_HEADERS
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect(),
        context_window_tokens: None,
        max_completion_tokens: None,
        supports_images: false,
    }
}
