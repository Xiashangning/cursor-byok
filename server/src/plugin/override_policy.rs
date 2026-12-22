//! Plugin-owned policy for user overrides of plugin models.
use std::collections::HashMap;

use serde::Deserialize;

use crate::{
    model::{
        as_model_validation, normalize_plugin_context_override, normalize_plugin_effort_override,
        validate_headers, validate_object, HeaderTarget, HeaderTargetMap, PreserveHeaderOp,
        PreserveHeaderOperation,
    },
    store::PluginModelOverride,
    Error, Result,
};

/// Wire input for saving one plugin model override. Custom headers are a
/// complete explicit target map: preserve a stored override header, replace it
/// with a literal value, or omit it to clear. Literal replacements, including
/// the redaction marker, are stored literally.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetModelOverrideInput {
    pub id: String,
    pub display_name: String,
    pub tooltip: String,
    pub effort_options: Vec<String>,
    pub context_options: Vec<String>,
    pub max_output_tokens: Option<u64>,
    pub default_effort: Option<String>,
    pub default_context: Option<String>,
    pub fast_model_id: String,
    pub supports_images: bool,
    pub custom_headers_enabled: bool,
    pub custom_headers: HeaderTargetMap,
    pub extra_params_enabled: bool,
    pub extra_params: serde_json::Value,
}

/// Normalizes a persisted or candidate override. Empty text fields and empty
/// or zero values mean "no override"; an empty axis resets both the axis and
/// its default; a non-empty axis canonicalizes its default onto the axis.
pub(crate) fn normalize_stored(over: PluginModelOverride) -> PluginModelOverride {
    let text = |value: Option<String>| {
        value
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    };
    let (effort_options, default_effort) =
        normalize_plugin_effort_override(over.effort_options, over.default_effort);
    let (context_options, default_context) =
        normalize_plugin_context_override(over.context_options, over.default_context);
    PluginModelOverride {
        display_name: text(over.display_name),
        tooltip: text(over.tooltip),
        effort_options,
        context_options,
        max_output_tokens: over.max_output_tokens.filter(|tokens| *tokens > 0),
        default_effort,
        default_context,
        fast_model_id: text(over.fast_model_id),
        supports_images: over.supports_images,
        custom_headers_enabled: over.custom_headers_enabled.filter(|enabled| *enabled),
        custom_headers: over.custom_headers.filter(|headers| !headers.is_empty()),
        extra_params_enabled: over.extra_params_enabled.filter(|enabled| *enabled),
        extra_params: over
            .extra_params
            .filter(|params| params.as_object().is_some_and(|params| !params.is_empty())),
    }
}

/// Normalizes one persisted or candidate override entry and drops it when it
/// collapses to no override.
pub(crate) fn normalize_entry(over: PluginModelOverride) -> Option<PluginModelOverride> {
    let over = normalize_stored(over);
    (over != PluginModelOverride::default()).then_some(over)
}

/// Normalizes persisted rows and drops entries that collapse to no override.
/// Damaged or hand-edited rows therefore behave like their normalized policy.
pub(crate) fn normalize_overrides(
    overrides: HashMap<String, PluginModelOverride>,
) -> HashMap<String, PluginModelOverride> {
    overrides
        .into_iter()
        .filter_map(|(id, over)| normalize_entry(over).map(|over| (id, over)))
        .collect()
}

fn resolve_headers(
    targets: &HeaderTargetMap,
    prior: Option<&HashMap<String, String>>,
) -> Result<HashMap<String, String>> {
    let mut headers = HashMap::with_capacity(targets.len());
    for (name, target) in targets {
        let value = match target {
            HeaderTarget::Literal(value) => value.clone(),
            HeaderTarget::Preserve(PreserveHeaderOperation {
                op: PreserveHeaderOp::Preserve,
            }) => prior
                .and_then(|stored| {
                    stored
                        .iter()
                        .find(|(key, _)| key.eq_ignore_ascii_case(name))
                        .map(|(_, value)| value.clone())
                })
                .ok_or_else(|| {
                    Error::ModelValidation(format!(
                        "custom header '{name}' is not stored on the plugin model override"
                    ))
                })?,
        };
        headers.insert(name.clone(), value);
    }
    Ok(headers)
}

/// Validates input, resolves explicit header operations against the prior
/// stored override, and returns the normalized override to persist. `None`
/// removes the override entry because every field resets to plugin defaults.
pub(crate) fn resolve_override(
    input: &SetModelOverrideInput,
    prior: Option<&PluginModelOverride>,
) -> Result<Option<PluginModelOverride>> {
    validate_object(&input.extra_params, "plugin extra params").map_err(as_model_validation)?;
    let headers = resolve_headers(
        &input.custom_headers,
        prior.and_then(|over| over.custom_headers.as_ref()),
    )?;
    validate_headers(&serde_json::to_value(&headers)?).map_err(as_model_validation)?;
    Ok(normalize_entry(PluginModelOverride {
        display_name: Some(input.display_name.clone()),
        tooltip: Some(input.tooltip.clone()),
        effort_options: Some(input.effort_options.clone()),
        context_options: Some(input.context_options.clone()),
        max_output_tokens: input.max_output_tokens,
        default_effort: input.default_effort.clone(),
        default_context: input.default_context.clone(),
        fast_model_id: Some(input.fast_model_id.clone()),
        supports_images: Some(input.supports_images),
        custom_headers_enabled: Some(input.custom_headers_enabled),
        custom_headers: Some(headers),
        extra_params_enabled: Some(input.extra_params_enabled),
        extra_params: Some(input.extra_params.clone()),
    }))
}

#[cfg(test)]
#[path = "../tests/unit/plugin/override_policy.rs"]
mod tests;
