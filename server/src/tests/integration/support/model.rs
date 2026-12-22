//! OpenAI model configuration used by provider and local-loop tests.

use cursor_server::{
    model::{ModelConfig, ModelConfigInput, OPENAI_CHAT_ENDPOINT},
    store::Store,
};

#[allow(dead_code)]
pub async fn create_model(store: &Store, input: &ModelConfigInput) -> ModelConfig {
    cursor_server::model_catalog::test_support::create_model(store, input)
        .await
        .unwrap()
}

#[allow(dead_code)]
pub async fn update_model(
    store: &Store,
    current_hash: &str,
    input: &ModelConfigInput,
) -> ModelConfig {
    cursor_server::model_catalog::test_support::update_model(store, current_hash, input)
        .await
        .unwrap()
}

#[allow(dead_code)]
pub async fn delete_model(store: &Store, hash: &str) {
    cursor_server::model_catalog::test_support::delete_model(store, hash)
        .await
        .unwrap();
}

#[allow(dead_code)]
pub fn openai_model_target(model_id: &str) -> serde_json::Value {
    serde_json::json!({
        "sort_order": 0,
        "display_name": "Test Model",
        "group_name": null,
        "base_url": "https://example.com/v1/chat/completions",
        "use_full_url": true,
        "api_key": {"op": "replace", "value": "test-key"},
        "tooltip_data": model_id,
        "model_id": model_id,
        "fast_model_id": "",
        "default_context": null,
        "default_effort": null,
        "effort_options": [],
        "context_options": [],
        "openai_endpoint": OPENAI_CHAT_ENDPOINT,
        "openai_extra_params_enabled": false,
        "openai_extra_params": {},
        "custom_headers_enabled": false,
        "custom_headers": {},
        "context_window_tokens": null,
        "max_completion_tokens": null,
        "supports_images": false
    })
}

pub fn openai_model_input(model_id: &str, context_window_tokens: Option<u64>) -> ModelConfigInput {
    ModelConfigInput {
        sort_order: 0,
        display_name: "Test Model".into(),
        group_name: None,
        base_url: "https://example.com/v1/chat/completions".into(),
        use_full_url: true,
        api_key: "test-key".into(),
        tooltip_data: model_id.into(),
        model_id: model_id.into(),
        fast_model_id: String::new(),
        default_context: None,
        default_effort: None,
        effort_options: Vec::new(),
        context_options: Vec::new(),
        openai_endpoint: OPENAI_CHAT_ENDPOINT.into(),
        openai_extra_params_enabled: false,
        openai_extra_params: serde_json::json!({}),
        custom_headers_enabled: false,
        custom_headers: serde_json::json!({}),
        context_window_tokens,
        max_completion_tokens: None,
        supports_images: false,
    }
}
