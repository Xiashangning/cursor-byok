//! Catalog capabilities must follow the saved model contract, not a
//! model-name guess. Builtin reasoning is derived from the declared effort
//! axis / Anthropic budget; max mode is derived from the published variants.
//! Builtin images stay untouched here: the configured-model interface has no
//! image capability field.

use super::*;
use crate::model::ModelType;

fn builtin(
    model_type: ModelType,
    effort_options: &[&str],
    thinking_budget_tokens: Option<u64>,
) -> ModelConfig {
    ModelConfig {
        model_hash: "reasoning-hash".into(),
        display_name: "Catalog Model".into(),
        model_type,
        base_url: "https://provider.example/v1".into(),
        use_full_url: true,
        api_key: "secret".into(),
        tooltip_data: "catalog".into(),
        model_id: "upstream-b38".into(),
        effort_options: effort_options.iter().map(|value| (*value).into()).collect(),
        context_options: vec!["200k".into()],
        openai_endpoint: "/v1/responses".into(),
        thinking_budget_tokens,
        ..Default::default()
    }
}

fn plugin(effort_options: &[&str], images: bool) -> PluginModelDescriptor {
    PluginModelDescriptor {
        id: "plugin:test/provider/model".into(),
        plugin_id: "plugin:test".into(),
        plugin_name: "Test Plugin".into(),
        provider_id: "provider".into(),
        model_id: "model".into(),
        display_name: "Plugin Model".into(),
        provider_type: "test".into(),
        enabled: true,
        images,
        effort_options: effort_options.iter().map(|value| (*value).into()).collect(),
        context_options: vec!["200k".into()],
        ..Default::default()
    }
}

fn reasoning_parameter(model: &AvailableModel) -> Option<&ModelParameterDefinition> {
    model
        .parameter_definitions
        .iter()
        .find(|parameter| parameter.id == "reasoning")
}

fn reasoning_values(model: &AvailableModel) -> Vec<&str> {
    reasoning_parameter(model)
        .and_then(|parameter| parameter.parameter_type.as_ref())
        .and_then(|parameter_type| parameter_type.enum_parameter.as_ref())
        .expect("reasoning enum parameter")
        .values
        .iter()
        .map(|value| value.value.as_str())
        .collect()
}

#[test]
fn text_only_builtin_models_do_not_advertise_thinking() {
    for model_type in [ModelType::OpenAi, ModelType::Anthropic] {
        let mapped = available_model(&builtin(model_type, &[], None));
        assert_eq!(
            mapped.supports_thinking,
            Some(false),
            "text-only {model_type:?} must not advertise thinking"
        );
        assert!(
            reasoning_parameter(&mapped).is_none(),
            "text-only {model_type:?} must not publish a reasoning parameter"
        );
    }
}

#[test]
fn a_declared_effort_axis_advertises_thinking_and_the_reasoning_parameter() {
    let mapped = available_model(&builtin(ModelType::OpenAi, &["low", "high"], None));
    assert_eq!(mapped.supports_thinking, Some(true));
    assert_eq!(reasoning_values(&mapped), ["low", "high"]);
}

#[test]
fn an_anthropic_budget_without_an_effort_axis_advertises_thinking_without_an_effort_parameter() {
    let mapped = available_model(&builtin(ModelType::Anthropic, &[], Some(8_000)));
    assert_eq!(mapped.supports_thinking, Some(true));
    assert!(
        reasoning_parameter(&mapped).is_none(),
        "a fixed budget is not an effort level"
    );
}

#[test]
fn an_openai_budget_without_an_effort_axis_does_not_advertise_thinking() {
    let mapped = available_model(&builtin(ModelType::OpenAi, &[], Some(8_000)));
    assert_eq!(mapped.supports_thinking, Some(false));
    assert!(reasoning_parameter(&mapped).is_none());
}

#[test]
fn disable_only_effort_axes_do_not_advertise_thinking_but_keep_the_saved_disable_option() {
    for axis in [&["none"][..], &["off"][..], &[" NONE "][..]] {
        let mapped = available_model(&builtin(ModelType::OpenAi, axis, None));
        assert_eq!(mapped.supports_thinking, Some(false), "axis {axis:?}");
        // The variant grid carries the saved disable value, so the parameter
        // definition must keep it selectable. Only the capability flag is off.
        assert_eq!(
            reasoning_values(&mapped)
                .iter()
                .map(|value| value.trim().to_ascii_lowercase())
                .collect::<Vec<_>>(),
            vec![axis[0].trim().to_ascii_lowercase()],
            "axis {axis:?}"
        );
    }
    // An effort axis that only disables reasoning wins over an Anthropic budget:
    // `configure` returns explicitly-disabled before consulting the budget.
    let mapped = available_model(&builtin(ModelType::Anthropic, &["none"], Some(8_000)));
    assert_eq!(mapped.supports_thinking, Some(false));
    assert_eq!(reasoning_values(&mapped), ["none"]);
}

#[test]
fn a_mixed_axis_keeps_the_disable_option_and_advertises_thinking() {
    let mapped = available_model(&builtin(ModelType::OpenAi, &["none", "low"], None));
    assert_eq!(mapped.supports_thinking, Some(true));
    assert_eq!(reasoning_values(&mapped), ["none", "low"]);
}

#[test]
fn builtin_catalog_does_not_advertise_max_mode_without_a_max_variant() {
    let mapped = available_model(&builtin(ModelType::OpenAi, &["low"], None));
    assert_eq!(mapped.supports_max_mode, Some(false));
    assert!(mapped.variants.iter().all(|variant| !variant.is_max_mode));
}

#[test]
fn plugin_thinking_follows_the_declared_effort_axis() {
    let text = available_plugin_model(&plugin(&[], false), None, None);
    assert_eq!(text.supports_thinking, Some(false));
    assert!(reasoning_parameter(&text).is_none());

    let thinking = available_plugin_model(&plugin(&["low"], false), None, None);
    assert_eq!(thinking.supports_thinking, Some(true));
    assert_eq!(reasoning_values(&thinking), ["low"]);
}

#[test]
fn plugin_fast_follows_the_configured_variant() {
    let without = available_plugin_model(&plugin(&["low"], false), None, None);
    assert!(
        without
            .parameter_definitions
            .iter()
            .all(|parameter| parameter.id != "fast"),
        "Fast must not be published without a configured upstream variant"
    );
    assert_eq!(without.variants.len(), 1);

    let mut with_fast = plugin(&["low"], false);
    with_fast.fast_model_id = Some("fast-model".into());
    let mapped = available_plugin_model(&with_fast, None, None);
    assert!(mapped
        .parameter_definitions
        .iter()
        .any(|parameter| parameter.id == "fast"));
    assert_eq!(mapped.variants.len(), 2);
    assert!(mapped.variants.iter().any(|variant| variant
        .parameter_values
        .iter()
        .any(|value| value.id == "fast" && value.value == "true")));
}

#[test]
fn plugin_images_keep_following_the_descriptor_field() {
    assert_eq!(
        available_plugin_model(&plugin(&["low"], false), None, None).supports_images,
        Some(false)
    );
    assert_eq!(
        available_plugin_model(&plugin(&["low"], true), None, None).supports_images,
        Some(true)
    );
}

#[test]
fn builtin_images_follow_the_saved_capability() {
    let mut model = builtin(ModelType::OpenAi, &["low"], None);
    model.supports_images = false;
    assert_eq!(available_model(&model).supports_images, Some(false));
    model.supports_images = true;
    assert_eq!(available_model(&model).supports_images, Some(true));
}
