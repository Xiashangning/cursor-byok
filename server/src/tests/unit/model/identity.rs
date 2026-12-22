use crate::model::{ModelConfigInput, ModelDirectory};
#[path = "identity_provider.rs"]
mod identity_provider;

const BUILTIN_VECTOR_1_EXPECTED: &str = "d594df";
const BUILTIN_VECTOR_2_EXPECTED: &str = "339e95";

fn input() -> ModelConfigInput {
    serde_json::from_value(serde_json::json!({
        "display_name": "Display", "tooltip_data": "Tooltip",
        "base_url": "https://api.example.com", "model_id": "provider-model-a",
        "api_key": "secret-key-1"
    }))
    .unwrap()
}

#[test]
fn fixed_identity_vectors() {
    for (key, expected) in [
        ("secret-key-1", BUILTIN_VECTOR_1_EXPECTED),
        ("secret-key-2", BUILTIN_VECTOR_2_EXPECTED),
    ] {
        let mut model = input();
        model.api_key = key.into();
        assert_eq!(ModelDirectory::builtin_model_id(&model).unwrap(), expected);
    }
    assert_eq!(
        ModelDirectory::plugin_model_id("dev.example", "codex", "org/gpt-5"),
        "b91a39"
    );
}

#[test]
fn identity_tracks_configuration_not_display_settings() {
    let model = input();
    let id = ModelDirectory::builtin_model_id(&model).unwrap();
    let mut renamed = model.clone();
    renamed.display_name = "Renamed".into();
    renamed.tooltip_data.clear();
    renamed.context_window_tokens = Some(1_000_000);
    assert_eq!(ModelDirectory::builtin_model_id(&renamed).unwrap(), id);
    for (url, upstream, key) in [
        (
            "https://other.example.com",
            "provider-model-a",
            "secret-key-1",
        ),
        ("https://api.example.com", "other-model", "secret-key-1"),
        (
            "https://api.example.com",
            "provider-model-a",
            "secret-key-2",
        ),
    ] {
        let mut changed = model.clone();
        changed.base_url = url.into();
        changed.model_id = upstream.into();
        changed.api_key = key.into();
        assert_ne!(ModelDirectory::builtin_model_id(&changed).unwrap(), id);
    }
    let mut invalid = model;
    invalid.base_url = "not a url".into();
    let error = ModelDirectory::builtin_model_id(&invalid).unwrap_err();
    assert!(
        matches!(
            &error,
            crate::Error::Config(message)
                if message.starts_with("invalid model request URL:")
        ),
        "error: {error}"
    );
}

#[test]
fn full_url_does_not_hide_request_protocol() {
    let mut model = input();
    model.use_full_url = true;
    let responses = ModelDirectory::builtin_model_id(&model).unwrap();
    model.openai_endpoint = crate::model::OPENAI_CHAT_ENDPOINT.into();
    let chat = ModelDirectory::builtin_model_id(&model).unwrap();
    assert_ne!(responses, chat);
}

#[test]
fn full_url_trailing_slash_changes_identity() {
    let mut model = input();
    model.use_full_url = true;
    model.base_url = "https://api.example.com/v1/responses/".into();
    let with_slash = ModelDirectory::builtin_model_id(&model).unwrap();
    model.base_url = "https://api.example.com/v1/responses".into();
    let without_slash = ModelDirectory::builtin_model_id(&model).unwrap();
    assert_ne!(with_slash, without_slash);
}
