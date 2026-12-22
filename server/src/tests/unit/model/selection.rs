use super::*;
use crate::model::{ModelConfig, ModelVariantParts, PluginModelDescriptor};

#[test]
fn structured_selection_round_trip() {
    for value in [
        serde_json::json!({"kind":"local","id":"abcd1234","parameters":{"context":"200k","reasoning":"high","fast":false}}),
        serde_json::json!({"kind":"official","model":"unknown-model","parameters":{}}),
    ] {
        let selection: ModelSelection = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(selection).unwrap(), value);
    }
}

#[test]
fn selection_parameters_project_over_model_defaults() {
    let mut model = ModelSpec::new("provider-model");
    model.latency = ModelLatency::Fast;
    SelectionParameters {
        context: Some("1m".into()),
        reasoning: Some("high".into()),
        fast: Some(false),
    }
    .apply_to(&mut model);
    assert_eq!(model.context_window_tokens, Some(1_000_000));
    assert!(model.reasoning.enabled);
    assert!(!model.reasoning.explicitly_disabled);
    assert_eq!(model.reasoning.effort.as_deref(), Some("high"));
    assert_eq!(model.latency, ModelLatency::Standard);

    SelectionParameters {
        context: Some("not-a-token-count".into()),
        reasoning: Some("none".into()),
        fast: Some(true),
    }
    .apply_to(&mut model);
    assert_eq!(model.context_window_tokens, Some(1_000_000));
    assert!(!model.reasoning.enabled);
    assert!(model.reasoning.explicitly_disabled);
    assert_eq!(model.reasoning.effort, None);
    assert_eq!(model.latency, ModelLatency::Fast);
}

fn commit_builtin(hash: &str, model_id: &str) -> ModelConfig {
    ModelConfig {
        model_hash: hash.into(),
        display_name: "Commit model".into(),
        model_id: model_id.into(),
        base_url: "https://commit.example/v1".into(),
        api_key: "commit-key".into(),
        effort_options: vec!["low".into()],
        context_options: vec!["200k".into()],
        ..Default::default()
    }
}

fn commit_plugin_model(id: &str, display_name: &str) -> PluginModelDescriptor {
    PluginModelDescriptor {
        id: id.into(),
        plugin_id: "dev.i5".into(),
        plugin_name: "I5 plugin".into(),
        provider_id: "openai".into(),
        model_id: "upstream-model".into(),
        display_name: display_name.into(),
        provider_type: "openai".into(),
        enabled: true,
        effort_options: vec!["low".into()],
        context_options: vec!["200k".into()],
        ..Default::default()
    }
}

fn resolve_commit(
    models: &[ModelConfig],
    plugins: &[PluginModelDescriptor],
    key: &str,
) -> crate::Result<ModelSelection> {
    let directory = ModelDirectory::new(models, plugins)?;
    resolve_commit_model(&directory, key)
}

#[test]
fn a_configured_builtin_model_is_a_custom_destination() {
    let model = commit_builtin("aaaa", "commit-model");
    let selection = resolve_commit(std::slice::from_ref(&model), &[], "aaaa").unwrap();
    assert_eq!(selection.id(), "aaaa");
    assert_eq!(selection.parameters().context.as_deref(), Some("200k"));
}

#[test]
fn an_unconfigured_or_blank_model_is_refused() {
    let model = commit_builtin("aaaa", "commit-model");
    for key in ["", "   ", "unknown-model"] {
        let error = resolve_commit(std::slice::from_ref(&model), &[], key)
            .expect_err("an unknown model must not become a destination");
        assert!(matches!(error, crate::Error::Config(_)), "{key:?}: {error}");
    }
}

#[test]
fn an_incomplete_builtin_model_is_refused() {
    let incomplete = commit_builtin("bbbb", "");
    let error = resolve_commit(std::slice::from_ref(&incomplete), &[], "bbbb")
        .expect_err("an incomplete model cannot execute");
    assert!(
        error.to_string().contains("must define a model ID"),
        "the refusal must name the reason: {error}"
    );
}

#[test]
fn a_builtin_without_endpoint_credentials_is_refused() {
    let mut model = commit_builtin("cccc", "commit-model");
    model.api_key.clear();
    let error = resolve_commit(std::slice::from_ref(&model), &[], "cccc")
        .expect_err("a model without credentials cannot execute");
    assert!(error.to_string().contains("API key"), "{error}");
}

#[test]
fn a_plugin_model_from_the_configured_directory_is_a_custom_destination() {
    let plugin = commit_plugin_model("plugin:64:6f:75", "Plugin model");
    let selection = resolve_commit(&[], std::slice::from_ref(&plugin), &plugin.id).unwrap();
    assert_eq!(selection.id(), plugin.id);
}

#[test]
fn a_plugin_model_absent_from_the_configured_directory_is_refused() {
    let error = resolve_commit(&[], &[], "plugin:deadbeef:00:00")
        .expect_err("a plugin model outside the configured directory cannot be selected");
    assert!(
        error.to_string().contains("not configured or is disabled"),
        "{error}"
    );
}

#[test]
fn an_ambiguous_name_lists_candidates_instead_of_picking_one() {
    let first = commit_plugin_model("plugin:aa:bb:cc", "Same model");
    let second = commit_plugin_model("plugin:11:22:33", "Same model");
    let error = resolve_commit(&[], &[first, second], "Same model")
        .expect_err("an ambiguous name must be refused");
    let message = error.to_string();
    assert!(message.contains("ambiguous"), "{message}");
    assert!(message.contains("plugin:aa:bb:cc"), "{message}");
    assert!(message.contains("plugin:11:22:33"), "{message}");
}

#[test]
fn a_variant_slug_keeps_the_requested_axis() {
    let model = commit_builtin("dddd", "commit-model");
    let slug = "dddd[context=200k]";
    let selection = resolve_commit(std::slice::from_ref(&model), &[], slug).unwrap();
    assert_eq!(selection.id(), "dddd");
    assert_eq!(selection.parameters().context.as_deref(), Some("200k"));
    assert_eq!(
        selection.parameters(),
        &crate::model::SelectionParameters::from(ModelVariantParts {
            context: "200k".into(),
            effort: None,
            fast: false,
        })
    );
}
