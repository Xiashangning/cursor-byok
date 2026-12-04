//! Commit destination resolution: which configured models may serve a `custom`
//! Commit, and which must be refused.
//!
//! These cases pin the boundary the requirement cares about: built-in models are
//! eligible only when they can actually execute, plugin models are eligible
//! because `PluginRegistry::configured_models()` already filtered them, and
//! nothing unknown or ambiguous is quietly redirected to `direct`.
use super::*;
use crate::model::{ModelConfig, ModelDirectory, ModelVariantParts};
use crate::plugin::PluginModelDescriptor;

fn builtin(hash: &str, model_id: &str) -> ModelConfig {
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

fn plugin_model(id: &str, display_name: &str) -> PluginModelDescriptor {
    PluginModelDescriptor {
        id: id.into(),
        plugin_id: "dev.i5".into(),
        plugin_name: "I5 plugin".into(),
        provider_id: "openai".into(),
        model_id: "upstream-model".into(),
        display_name: display_name.into(),
        provider_type: "openai".into(),
        // Always true on a descriptor; availability comes from the directory.
        enabled: true,
        effort_options: vec!["low".into()],
        context_options: vec!["200k".into()],
        ..Default::default()
    }
}

fn resolve(
    models: &[ModelConfig],
    plugins: &[PluginModelDescriptor],
    key: &str,
) -> Result<crate::model::ModelSelection> {
    let directory = ModelDirectory::new(models, plugins)?;
    resolve_commit_model(&directory, key)
}

#[test]
fn a_configured_builtin_model_is_a_custom_destination() {
    let model = builtin("aaaa", "commit-model");
    let selection = resolve(std::slice::from_ref(&model), &[], "aaaa").unwrap();
    assert_eq!(selection.id(), "aaaa");
    // The directory default variant is applied, not left empty.
    assert_eq!(selection.parameters().context.as_deref(), Some("200k"));
}

#[test]
fn an_unconfigured_or_blank_model_is_refused() {
    let model = builtin("aaaa", "commit-model");
    for key in ["", "   ", "unknown-model"] {
        let error = resolve(std::slice::from_ref(&model), &[], key)
            .expect_err("an unknown model must not become a destination");
        assert!(matches!(error, crate::Error::Config(_)), "{key:?}: {error}");
    }
}

#[test]
fn a_draft_builtin_model_is_refused() {
    let draft = builtin("bbbb", "");
    let error =
        resolve(std::slice::from_ref(&draft), &[], "bbbb").expect_err("a draft cannot execute");
    assert!(
        error.to_string().contains("draft"),
        "the refusal must name the reason: {error}"
    );
}

#[test]
fn a_builtin_without_endpoint_credentials_is_refused() {
    let mut model = builtin("cccc", "commit-model");
    model.api_key.clear();
    let error = resolve(std::slice::from_ref(&model), &[], "cccc")
        .expect_err("a model without credentials cannot execute");
    assert!(error.to_string().contains("API key"), "{error}");
}

#[test]
fn a_plugin_model_from_the_configured_directory_is_a_custom_destination() {
    let plugin = plugin_model("plugin:64:6f:75", "Plugin model");
    // No built-in row exists for it: the plugin directory alone must be enough.
    let selection = resolve(&[], std::slice::from_ref(&plugin), &plugin.id).unwrap();
    assert_eq!(selection.id(), plugin.id);
}

#[test]
fn a_plugin_model_absent_from_the_configured_directory_is_refused() {
    // `configured_models()` drops disabled and unconfigured plugin models before
    // the directory is built, so absence is exactly the "not available" signal.
    let error = resolve(&[], &[], "plugin:deadbeef:00:00")
        .expect_err("a plugin model outside the configured directory cannot be selected");
    assert!(
        error.to_string().contains("not configured or is disabled"),
        "{error}"
    );
}

#[test]
fn an_ambiguous_name_lists_candidates_instead_of_picking_one() {
    let first = plugin_model("plugin:aa:bb:cc", "Same model");
    let second = plugin_model("plugin:11:22:33", "Same model");
    let error = resolve(&[], &[first, second], "Same model")
        .expect_err("an ambiguous name must be refused");
    let message = error.to_string();
    assert!(message.contains("ambiguous"), "{message}");
    assert!(message.contains("plugin:aa:bb:cc"), "{message}");
    assert!(message.contains("plugin:11:22:33"), "{message}");
}

#[test]
fn a_variant_slug_keeps_the_requested_axis() {
    let model = builtin("dddd", "commit-model");
    let slug = "dddd[context=200k]";
    let selection = resolve(std::slice::from_ref(&model), &[], slug).unwrap();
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
