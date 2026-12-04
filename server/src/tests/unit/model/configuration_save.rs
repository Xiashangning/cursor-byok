use super::*;

fn input() -> ModelConfigInput {
    serde_json::from_value(serde_json::json!({
        "display_name":"test", "type":"openai", "base_url":"https://example.invalid",
        "api_key":"secret", "tooltip_data":"test", "model_id":"upstream",
        "context_options":[" 1M ","200K","1m"], "default_context":"200000"
    }))
    .unwrap()
}

#[test]
fn saved_context_axis_is_canonical_and_default_slug_round_trips() {
    let normalized = normalize_model_input(&input()).unwrap();
    assert_eq!(normalized.context_options, ["1m", "200k"]);
    assert_eq!(normalized.default_context.as_deref(), Some("200k"));
    let axis = ModelVariantAxis {
        context_options: normalized.context_options,
        effort_options: normalized.effort_options,
        default_context: normalized.default_context,
        default_effort: normalized.default_effort,
    };
    let parts = axis.default_parts().unwrap();
    assert_eq!(
        axis.parse_slug("hash", &axis.bake_slug("hash", &parts)),
        Some(parts)
    );
}

#[test]
fn invalid_context_and_http_headers_are_rejected_at_save() {
    for context in ["0", "0k", "unknown", "-1"] {
        let mut input = input();
        input.context_options = vec![context.into()];
        let error = normalize_model_input(&input).unwrap_err();
        assert!(
            matches!(
                &error,
                crate::Error::Config(message)
                    if message == &format!("invalid model context option: {context}")
            ),
            "{context}: {error}"
        );
    }
    for (headers, expected_prefix) in [
        (
            serde_json::json!({"bad header":"x"}),
            "invalid custom header name:",
        ),
        (
            serde_json::json!({"x-test":"a\r\nb"}),
            "invalid custom header value:",
        ),
    ] {
        let mut input = input();
        input.custom_headers = headers;
        let error = normalize_model_input(&input).unwrap_err();
        assert!(
            matches!(
                &error,
                crate::Error::Config(message) if message.starts_with(expected_prefix)
            ),
            "{expected_prefix} {error}"
        );
    }
}

#[test]
fn empty_effort_axis_clears_a_default() {
    let mut input = input();
    input.effort_options.clear();
    input.default_effort = Some("high".into());
    let normalized = normalize_model_input(&input).unwrap();
    assert!(normalized.effort_options.is_empty());
    assert_eq!(normalized.default_effort, None);

    // 空轴 + 无默认/none/off 同样归一为 null。
    input.default_effort = None;
    let normalized = normalize_model_input(&input).unwrap();
    assert!(normalized.effort_options.is_empty());
    assert_eq!(normalized.default_effort, None);
    for disabled in ["none", "off"] {
        input.default_effort = Some(disabled.into());
        let normalized = normalize_model_input(&input).unwrap();
        assert!(normalized.effort_options.is_empty());
        assert_eq!(normalized.default_effort, None);
    }
}

#[test]
fn empty_endpoint_and_request_url_select_the_same_protocol() {
    let mut model = ModelConfig {
        base_url: "https://example.invalid".into(),
        ..Default::default()
    };
    assert_eq!(model.provider_type(), ProviderType::OpenAiResponses);
    assert_eq!(
        model.request_url().unwrap(),
        "https://example.invalid/v1/responses"
    );
    model.openai_endpoint = OPENAI_CHAT_ENDPOINT.into();
    assert_eq!(model.provider_type(), ProviderType::OpenAiChat);
    assert_eq!(
        model.request_url().unwrap(),
        "https://example.invalid/v1/chat/completions"
    );
}

#[test]
fn exact_directory_resolution_does_not_capture_an_official_name() {
    use crate::model::{ModelDirectory, Resolution};
    let model = ModelConfig {
        model_hash: "local-id".into(),
        model_id: "official-name".into(),
        display_name: "official-name".into(),
        ..Default::default()
    };
    let directory = ModelDirectory::new(&[model], &[]).unwrap();
    assert_eq!(
        directory.resolve_exact("official-name"),
        Resolution::NotFound
    );
    assert!(
        matches!(directory.resolve("official-name"), Resolution::Matched { id, .. } if id == "local-id")
    );
    assert!(
        matches!(directory.resolve_exact("local-id"), Resolution::Matched { id, .. } if id == "local-id")
    );
}

#[test]
fn explicit_window_is_the_default_for_bare_id_and_variant() {
    use crate::model::{ModelDirectory, ModelSelection, ModelSpec, Resolution};
    let mut input = input();
    input.context_window_tokens = Some(350_000);
    input.default_context = Some("1m".into());
    let normalized = normalize_model_input(&input).unwrap();
    assert_eq!(normalized.default_context.as_deref(), Some("350000"));
    let model = ModelConfig {
        model_hash: "local".into(),
        model_id: "upstream".into(),
        context_window_tokens: Some(350_000),
        default_context: Some("1m".into()),
        context_options: normalized.context_options,
        effort_options: normalized.effort_options,
        default_effort: normalized.default_effort,
        ..Default::default()
    };
    let directory = ModelDirectory::new(std::slice::from_ref(&model), &[]).unwrap();
    let mut bare = ModelSpec::new("local");
    model.configure(&mut bare);
    let selection = ModelSelection::matched(&directory, "local".into(), None);
    let parts = directory.default_parts("local").unwrap();
    let wire_id = directory
        .get("local")
        .unwrap()
        .axis
        .bake_slug("local", &parts);
    let variant = directory.resolve_exact(&wire_id);
    assert_eq!(bare.context_window_tokens, Some(350_000));
    assert_eq!(selection.parameters().context.as_deref(), Some("350000"));
    assert!(
        matches!(variant, Resolution::Matched { parts: Some(ModelVariantParts { context, .. }), .. } if context == "350000")
    );
}

#[test]
fn exact_resolution_accepts_only_local_slug_variants() {
    use crate::model::{ModelDirectory, Resolution};
    let model = ModelConfig {
        model_hash: "local".into(),
        model_id: "official".into(),
        display_name: "official".into(),
        context_options: vec!["200k".into(), "1m".into()],
        effort_options: vec!["low".into()],
        ..Default::default()
    };
    let directory = ModelDirectory::new(&[model], &[]).unwrap();
    for slug in [
        "local-1m-low",
        "local-1M-LOW",
        "local[context=1m,reasoning=low,fast=false]",
    ] {
        assert!(
            matches!(directory.resolve_exact(slug), Resolution::Matched { id, parts:Some(ModelVariantParts { context, effort:Some(effort), fast:false }) } if id == "local" && context == "1m" && effort == "low"),
            "{slug}"
        );
    }
    assert_eq!(directory.resolve_exact("official"), Resolution::NotFound);
}

#[test]
fn effort_axis_is_normalized_to_the_provider_domain() {
    use crate::model::ModelType;
    let mut input = input();
    input.effort_options = vec![
        "xhigh".into(),
        "HIGH".into(),
        "minimal".into(),
        "max".into(),
    ];
    input.default_effort = Some("xhigh".into());
    // OpenAI keeps every documented level, including minimal.
    let openai = normalize_model_input(&input).unwrap();
    assert_eq!(openai.effort_options, ["xhigh", "high", "minimal", "max"]);
    assert_eq!(openai.default_effort.as_deref(), Some("xhigh"));

    // Anthropic has no `minimal` effort level: the save entry rejects the
    // foreign value instead of filtering it into a different axis.
    input.model_type = ModelType::Anthropic;
    assert!(matches!(
        normalize_model_input(&input),
        Err(Error::Config(_))
    ));
    input.effort_options = vec!["xhigh".into(), "HIGH".into(), "max".into()];
    let anthropic = normalize_model_input(&input).unwrap();
    assert_eq!(anthropic.effort_options, ["xhigh", "high", "max"]);
    assert_eq!(anthropic.default_effort.as_deref(), Some("xhigh"));

    // A provider-valid default outside the saved axis falls back to the first
    // axis entry for both provider domains, not Config.
    for model_type in [ModelType::OpenAi, ModelType::Anthropic] {
        input.model_type = model_type;
        input.effort_options = vec!["low".into()];
        input.default_effort = Some("high".into());
        let normalized = normalize_model_input(&input).unwrap();
        assert_eq!(normalized.effort_options, ["low"]);
        assert_eq!(normalized.default_effort.as_deref(), Some("low"));
    }
    input.model_type = ModelType::Anthropic;

    // `none`/`off` are axis-level disables, not provider effort levels: they
    // survive a non-empty Anthropic axis and keep the saved default.
    input.effort_options = vec!["none".into()];
    input.default_effort = Some("none".into());
    let disabled = normalize_model_input(&input).unwrap();
    assert_eq!(disabled.effort_options, ["none"]);
    assert_eq!(disabled.default_effort.as_deref(), Some("none"));

    input.effort_options = vec!["off".into()];
    input.default_effort = Some("off".into());
    let off = normalize_model_input(&input).unwrap();
    assert_eq!(off.effort_options, ["off"]);
    assert_eq!(off.default_effort.as_deref(), Some("off"));

    // An axis made only of a foreign level is rejected, not silently turned
    // into the documented five-level axis with `low`.
    input.effort_options = vec!["minimal".into()];
    input.default_effort = Some("minimal".into());
    assert!(matches!(
        normalize_model_input(&input),
        Err(Error::Config(_))
    ));
}

#[test]
fn none_and_off_defaults_disable_reasoning_across_providers() {
    use crate::model::{ModelSpec, ModelType};
    for model_type in [ModelType::OpenAi, ModelType::Anthropic] {
        for (effort_options, default_effort) in [
            (vec!["none".into(), "off".into()], "off"),
            (vec!["low".into(), "high".into()], "none"),
        ] {
            let mut input = input();
            input.model_type = model_type;
            input.effort_options = effort_options;
            input.default_effort = Some(default_effort.into());
            let normalized = normalize_model_input(&input).unwrap();
            assert_eq!(normalized.effort_options, input.effort_options);
            assert_eq!(normalized.default_effort.as_deref(), Some(default_effort));

            let model = ModelConfig {
                model_type,
                effort_options: normalized.effort_options,
                default_effort: normalized.default_effort,
                ..Default::default()
            };
            let mut spec = ModelSpec::new("local");
            model.configure(&mut spec);
            assert!(spec.reasoning.explicitly_disabled);
            assert!(!spec.reasoning.enabled);
            assert_eq!(spec.reasoning.effort, None);
        }
    }
}

#[test]
fn saved_anthropic_minimal_out_of_axis_falls_back_to_the_axis() {
    use crate::model::{ModelSpec, ModelType};
    let model = ModelConfig {
        model_type: ModelType::Anthropic,
        effort_options: vec!["low".into()],
        default_effort: Some("minimal".into()),
        ..Default::default()
    };
    let mut spec = ModelSpec::new("local");
    model.configure(&mut spec);
    // An off-axis saved default falls back to the first axis option.
    // `minimal` is not sent as an effort enum for Anthropic.
    assert_eq!(spec.reasoning.effort.as_deref(), Some("low"));
    assert!(spec.reasoning.enabled);
    assert!(!spec.reasoning.explicitly_disabled);

    model.configure(&mut spec);
    assert_eq!(spec.reasoning.effort.as_deref(), Some("low"));
    assert!(spec.reasoning.enabled);

    // A saved budget stays the Anthropic capability; the adapter's budget
    // branch still takes precedence over the effort value.
    let with_budget = ModelConfig {
        thinking_budget_tokens: Some(8_000),
        supports_images: false,
        ..model.clone()
    };
    let mut spec = ModelSpec::new("local");
    with_budget.configure(&mut spec);
    assert_eq!(spec.reasoning.effort.as_deref(), Some("low"));
    assert!(spec.reasoning.enabled);
    assert_eq!(spec.thinking_budget_tokens, Some(8_000));

    // A valid explicit client selection wins over the saved default.
    let mut spec = ModelSpec::new("local");
    spec.reasoning.effort = Some("high".into());
    spec.reasoning.enabled = true;
    model.configure(&mut spec);
    assert_eq!(spec.reasoning.effort.as_deref(), Some("high"));
    assert!(spec.reasoning.enabled);
}

#[test]
fn anthropic_invalid_axis_effort_is_kept_for_the_adapter() {
    use crate::model::{ModelSpec, ModelType};
    // Old/manual rows can contain a provider-invalid axis member. It is read
    // verbatim and kept for the adapter's request-time Config; save rejects new
    // rows with the same axis.
    let model = ModelConfig {
        model_type: ModelType::Anthropic,
        effort_options: vec!["minimal".into()],
        default_effort: Some("minimal".into()),
        ..Default::default()
    };
    let mut spec = ModelSpec::new("local");
    model.configure(&mut spec);
    assert_eq!(spec.reasoning.effort.as_deref(), Some("minimal"));
    assert!(spec.reasoning.enabled);
    model.configure(&mut spec);
    assert_eq!(spec.reasoning.effort.as_deref(), Some("minimal"));
    assert!(spec.reasoning.enabled);
}

#[test]
fn saved_minimal_and_explicit_minimal_stay_minimal_for_the_adapter() {
    use crate::model::{ModelSpec, ModelType};
    let model = ModelConfig {
        model_type: ModelType::Anthropic,
        effort_options: vec!["low".into()],
        default_effort: Some("minimal".into()),
        thinking_budget_tokens: Some(8_000),
        supports_images: false,
        ..Default::default()
    };
    let mut spec = ModelSpec::new("local");
    spec.reasoning.enabled = true;
    spec.reasoning.effort = Some("minimal".into());

    model.configure(&mut spec);
    // The explicit request value equals the saved default; it must not be
    // mistaken for a default-only pass and silently turned into adaptive.
    assert_eq!(spec.reasoning.effort.as_deref(), Some("minimal"));
    assert!(spec.reasoning.enabled);
    assert_eq!(spec.thinking_budget_tokens, None);

    model.configure(&mut spec);
    assert_eq!(spec.reasoning.effort.as_deref(), Some("minimal"));
    assert!(spec.reasoning.enabled);
    assert_eq!(spec.thinking_budget_tokens, None);
}

#[test]
fn anthropic_budget_enables_reasoning_without_axis_or_client_echo() {
    use crate::model::{ModelSpec, ModelType};
    let model = ModelConfig {
        model_type: ModelType::Anthropic,
        effort_options: Vec::new(),
        default_effort: None,
        thinking_budget_tokens: Some(8_000),
        supports_images: false,
        ..Default::default()
    };
    let mut spec = ModelSpec::new("local");
    model.configure(&mut spec);
    assert!(spec.reasoning.enabled);
    assert_eq!(spec.reasoning.effort, None);
    assert_eq!(spec.thinking_budget_tokens, Some(8_000));

    // The router configures a second time after variant preparation; the
    // budget must still enable reasoning without a client echo.
    model.configure(&mut spec);
    assert!(spec.reasoning.enabled);
    assert_eq!(spec.reasoning.effort, None);

    // An explicit disable still wins over the saved budget.
    let mut spec = ModelSpec::new("local");
    spec.reasoning.explicitly_disabled = true;
    model.configure(&mut spec);
    assert!(!spec.reasoning.enabled);
    assert_eq!(spec.reasoning.effort, None);
}

#[test]
fn a_second_configure_pass_keeps_a_valid_saved_default_effort() {
    use crate::model::{ModelSpec, ModelType};
    let model = ModelConfig {
        model_type: ModelType::OpenAi,
        effort_options: vec!["low".into(), "high".into()],
        default_effort: Some("high".into()),
        ..Default::default()
    };
    let mut spec = ModelSpec::new("local");
    model.configure(&mut spec);
    assert_eq!(spec.reasoning.effort.as_deref(), Some("high"));
    assert!(spec.reasoning.enabled);

    // The router configures again after variant preparation. The default
    // injected by the first pass must not be mistaken for a client effort
    // and gated away on the second pass.
    model.configure(&mut spec);
    assert_eq!(spec.reasoning.effort.as_deref(), Some("high"));
    assert!(spec.reasoning.enabled);

    // An explicit selection inside the provider domain is honored even when
    // it differs from the saved default (explicit parameter contract).
    let mut selected = ModelSpec::new("local");
    selected.reasoning.effort = Some("low".into());
    selected.reasoning.enabled = true;
    model.configure(&mut selected);
    assert_eq!(selected.reasoning.effort.as_deref(), Some("low"));
    assert!(selected.reasoning.enabled);
    model.configure(&mut selected);
    assert_eq!(selected.reasoning.effort.as_deref(), Some("low"));
    assert!(selected.reasoning.enabled);
}

#[test]
fn client_effort_cannot_enable_a_model_without_a_saved_reasoning_axis() {
    use crate::model::{ModelSpec, ModelType};
    for echoed in [false, true] {
        let model = ModelConfig {
            model_type: ModelType::OpenAi,
            effort_options: Vec::new(),
            default_effort: None,
            ..Default::default()
        };
        let mut spec = ModelSpec::new("local");
        spec.reasoning.enabled = echoed;
        spec.reasoning.effort = Some("high".into());
        model.configure(&mut spec);
        assert_eq!(spec.reasoning.effort, None);
        assert!(!spec.reasoning.enabled);
        // A second pass (router) keeps the gate closed.
        model.configure(&mut spec);
        assert_eq!(spec.reasoning.effort, None);
        assert!(!spec.reasoning.enabled);
    }

    // An axis made only of `none` declares disable, not enable.
    let disable_only = ModelConfig {
        model_type: ModelType::OpenAi,
        effort_options: vec!["none".into()],
        default_effort: None,
        ..Default::default()
    };
    let mut spec = ModelSpec::new("local");
    spec.reasoning.effort = Some("high".into());
    disable_only.configure(&mut spec);
    assert_eq!(spec.reasoning.effort, None);
    assert!(!spec.reasoning.enabled);
}

#[test]
fn client_effort_is_honored_within_the_provider_domain() {
    use crate::model::{ModelSpec, ModelType};
    let model = ModelConfig {
        model_type: ModelType::OpenAi,
        effort_options: vec!["low".into(), "high".into()],
        default_effort: Some("low".into()),
        ..Default::default()
    };
    let mut spec = ModelSpec::new("local");
    spec.reasoning.effort = Some("high".into());
    model.configure(&mut spec);
    assert_eq!(spec.reasoning.effort.as_deref(), Some("high"));
    assert!(spec.reasoning.enabled);

    // The saved axis advertises defaults/variants; an explicit request may
    // select another provider-valid level (explicit parameter contract).
    let mut selected = ModelSpec::new("local");
    selected.reasoning.effort = Some("max".into());
    selected.reasoning.enabled = true;
    model.configure(&mut selected);
    assert_eq!(selected.reasoning.effort.as_deref(), Some("max"));
    assert!(selected.reasoning.enabled);
}

#[test]
fn anthropic_invalid_client_effort_survives_capability_and_budget_gates() {
    use crate::model::{ModelSpec, ModelType};
    for (effort_options, thinking_budget_tokens) in
        [(vec!["low".into()], None), (Vec::new(), Some(8_000))]
    {
        let model = ModelConfig {
            model_type: ModelType::Anthropic,
            effort_options,
            default_effort: None,
            thinking_budget_tokens,
            supports_images: false,
            ..Default::default()
        };
        let mut spec = ModelSpec::new("local");
        spec.reasoning.effort = Some("minimal".into());
        spec.reasoning.enabled = true;

        for _ in 0..2 {
            model.configure(&mut spec);
            // Keep the explicit invalid value for the adapter's pre-HTTP Config;
            // neither a missing axis nor a budget may silently rewrite it.
            assert_eq!(spec.reasoning.effort.as_deref(), Some("minimal"));
            assert!(spec.reasoning.enabled);
            assert_eq!(spec.thinking_budget_tokens, None);
        }
    }
}

#[test]
fn a_disable_default_does_not_block_an_explicit_valid_client_effort() {
    use crate::model::{ModelSpec, ModelType};
    for default in ["none", "off"] {
        let model = ModelConfig {
            model_type: ModelType::OpenAi,
            effort_options: vec!["low".into(), "high".into()],
            default_effort: Some(default.into()),
            ..Default::default()
        };
        let mut spec = ModelSpec::new("local");
        spec.reasoning.effort = Some("high".into());
        spec.reasoning.enabled = true;
        model.configure(&mut spec);
        assert_eq!(spec.reasoning.effort.as_deref(), Some("high"), "{default}");
        assert!(spec.reasoning.enabled, "{default}");
        assert!(!spec.reasoning.explicitly_disabled, "{default}");
    }
}

#[test]
fn explicit_disable_wins_over_invalid_saved_effort_and_budget() {
    use crate::model::{ModelSpec, ModelType};
    let model = ModelConfig {
        model_type: ModelType::Anthropic,
        effort_options: vec!["low".into()],
        default_effort: Some("minimal".into()),
        thinking_budget_tokens: Some(8_000),
        supports_images: false,
        ..Default::default()
    };
    let mut spec = ModelSpec::new("local");
    spec.reasoning.explicitly_disabled = true;

    model.configure(&mut spec);
    assert!(spec.reasoning.explicitly_disabled);
    assert!(!spec.reasoning.enabled);
    assert_eq!(spec.reasoning.effort, None);

    model.configure(&mut spec);
    assert!(spec.reasoning.explicitly_disabled);
    assert!(!spec.reasoning.enabled);
    assert_eq!(spec.reasoning.effort, None);
}

#[test]
fn client_valid_effort_survives_a_legacy_invalid_axis() {
    use crate::model::{ModelSpec, ModelType};
    // Old/manual rows may have an invalid axis member. A provider-valid
    // explicit client value is still legal and must not be gated away by the
    // invalid axis; the final request-body check only sees the valid value.
    let model = ModelConfig {
        model_type: ModelType::OpenAi,
        effort_options: vec!["turbo".into()],
        default_effort: None,
        ..Default::default()
    };
    let mut spec = ModelSpec::new("local");
    spec.reasoning.effort = Some("high".into());
    spec.reasoning.enabled = true;
    model.configure(&mut spec);
    assert_eq!(spec.reasoning.effort.as_deref(), Some("high"));
    assert!(spec.reasoning.enabled);

    // Without an explicit value the invalid legacy default/axis is kept for
    // the final request-body Config.
    let mut spec = ModelSpec::new("local");
    model.configure(&mut spec);
    assert_eq!(spec.reasoning.effort.as_deref(), Some("turbo"));
    assert!(spec.reasoning.enabled);
}

#[test]
fn reasoning_is_enabled_only_by_a_saved_axis_budget_or_default() {
    use crate::model::{ModelSpec, ReasoningSpec};
    let no_axis = ModelConfig {
        effort_options: Vec::new(),
        default_effort: None,
        ..Default::default()
    };
    let mut spec = ModelSpec::new("local");
    no_axis.configure(&mut spec);
    assert_eq!(spec.reasoning, ReasoningSpec::default());
    assert!(spec.thinking_budget_tokens.is_none());

    let with_axis = ModelConfig {
        effort_options: vec!["low".into(), "high".into()],
        default_effort: Some("high".into()),
        ..Default::default()
    };
    let mut spec = ModelSpec::new("local");
    with_axis.configure(&mut spec);
    assert_eq!(spec.reasoning.effort.as_deref(), Some("high"));
    assert!(spec.reasoning.enabled);

    // A client echo of thinking support (model_details.thinking_details or
    // MAX mode) does not create a reasoning axis the saved model lacks.
    let mut echoed = ModelSpec::new("local");
    echoed.reasoning.enabled = true;
    no_axis.configure(&mut echoed);
    assert!(!echoed.reasoning.enabled);

    // Inside a declared axis without an explicit default, the first axis
    // option is the derived default, so the explicit enable keeps it.
    let axis_without_default = ModelConfig {
        effort_options: vec!["low".into()],
        default_effort: None,
        ..Default::default()
    };
    let mut echoed = ModelSpec::new("local");
    echoed.reasoning.enabled = true;
    axis_without_default.configure(&mut echoed);
    assert!(echoed.reasoning.enabled);
    assert_eq!(echoed.reasoning.effort.as_deref(), Some("low"));
}

fn round_trip_axis(input: &ModelConfigInput) -> (ModelVariantParts, crate::model::ModelSpec) {
    use crate::model::{ModelSpec, ModelType};
    let normalized = normalize_model_input(input).unwrap();
    let axis = ModelVariantAxis {
        context_options: normalized.context_options.clone(),
        effort_options: normalized.effort_options.clone(),
        default_context: normalized.default_context.clone(),
        default_effort: normalized.default_effort.clone(),
    };
    let parts = axis.default_parts().expect("default variant is readable");
    assert_eq!(
        axis.parse_slug("hash", &axis.bake_slug("hash", &parts)),
        Some(parts.clone())
    );
    let model = ModelConfig {
        model_type: ModelType::OpenAi,
        effort_options: normalized.effort_options,
        default_effort: normalized.default_effort,
        ..Default::default()
    };
    let mut spec = ModelSpec::new("local");
    model.configure(&mut spec);
    model.configure(&mut spec);
    (parts, spec)
}

#[test]
fn in_axis_default_round_trips_through_save_parse_and_two_configure_passes() {
    let mut input = input();
    input.effort_options = vec!["low".into(), "high".into()];
    input.default_effort = Some("high".into());
    let (parts, spec) = round_trip_axis(&input);
    assert_eq!(parts.context, "200k");
    assert_eq!(parts.effort.as_deref(), Some("high"));
    assert_eq!(spec.reasoning.effort.as_deref(), Some("high"));
    assert!(spec.reasoning.enabled);
    assert!(!spec.reasoning.explicitly_disabled);
}

#[test]
fn disabled_default_round_trips_through_save_parse_and_two_configure_passes() {
    let mut input = input();
    input.effort_options = vec!["low".into(), "high".into()];
    input.default_effort = Some("none".into());
    let (parts, spec) = round_trip_axis(&input);
    assert_eq!(parts.context, "200k");
    assert_eq!(parts.effort.as_deref(), Some("none"));
    assert_eq!(spec.reasoning.effort, None);
    assert!(!spec.reasoning.enabled);
    assert!(spec.reasoning.explicitly_disabled);
}

#[test]
fn empty_and_out_of_axis_defaults_round_trip() {
    use crate::model::{ModelSpec, ModelType};

    // An out-of-axis provider-valid default falls back to the first axis item.
    let mut out_of_axis = input();
    out_of_axis.effort_options = vec!["low".into(), "high".into()];
    out_of_axis.default_effort = Some("max".into());
    let (parts, spec) = round_trip_axis(&out_of_axis);
    assert_eq!(parts.context, "200k");
    assert_eq!(parts.effort.as_deref(), Some("low"));
    assert_eq!(spec.reasoning.effort.as_deref(), Some("low"));
    assert!(spec.reasoning.enabled);

    // An empty axis is a legal "no reasoning" configuration.
    let mut empty = input();
    empty.effort_options.clear();
    empty.default_effort = None;
    let (parts, spec) = round_trip_axis(&empty);
    assert_eq!(parts.context, "200k");
    assert_eq!(parts.effort, None);
    assert_eq!(spec.reasoning.effort, None);
    assert!(!spec.reasoning.enabled);

    // A stale saved default on an empty axis is cleared by configure.
    let stale = ModelConfig {
        model_type: ModelType::OpenAi,
        effort_options: Vec::new(),
        default_effort: Some("max".into()),
        ..Default::default()
    };
    let mut spec = ModelSpec::new("local");
    stale.configure(&mut spec);
    assert_eq!(spec.reasoning.effort, None);
    assert!(!spec.reasoning.enabled);
    assert!(!spec.reasoning.explicitly_disabled);
    stale.configure(&mut spec);
    assert_eq!(spec.reasoning.effort, None);
    assert!(!spec.reasoning.enabled);
}

#[test]
fn normalized_effort_default_matches_b16() {
    assert_eq!(normalized_effort_default(&[], Some("high")), None);
    assert_eq!(
        normalized_effort_default(&["low".into(), "high".into()], Some("max")),
        Some("low".into())
    );
    assert_eq!(
        normalized_effort_default(&["low".into(), "high".into()], Some("none")),
        Some("none".into())
    );
    assert_eq!(
        normalized_effort_default(&["low".into(), "high".into()], None),
        Some("low".into())
    );
}

/// 桌面清空 Effort 文本框发送 `[]` + `null` 默认；显式空轴（无论是否
/// 携带默认值）必须重置为插件描述符默认，而不是把宿主五档写成一个用户覆盖。
/// 非空但全部非法的轴仍保留当前有证据的宽松归一（回填五档）；两条路径必须
/// 可区分。
#[test]
fn plugin_cleared_effort_axis_resets_instead_of_writing_the_host_axis() {
    assert_eq!(
        normalize_plugin_effort_override(Some(Vec::new()), None),
        (None, None)
    );
    // API 约定 `"" ⇒ 重置`，空白默认等同于未提供。
    assert_eq!(
        normalize_plugin_effort_override(Some(Vec::new()), Some("  ".into())),
        (None, None)
    );

    let (options, default) = normalize_plugin_effort_override(Some(vec!["turbo".into()]), None);
    assert_eq!(options, Some(default_effort_options()));
    assert_eq!(default, Some("low".into()));

    // 判别依据是数组本身是否为空；仅含空白的非空轴仍走宽松归一。
    let (options, default) = normalize_plugin_effort_override(Some(vec![" ".into()]), None);
    assert_eq!(options, Some(default_effort_options()));
    assert_eq!(default, Some("low".into()));

    // 显式空轴无条件重置：即使同时携带显式默认值也一并清除。
    assert_eq!(
        normalize_plugin_effort_override(Some(Vec::new()), Some(" HIGH ".into())),
        (None, None)
    );
    assert_eq!(
        normalize_plugin_effort_override(Some(Vec::new()), Some("turbo".into())),
        (None, None)
    );
    // 未提供轴时默认值也不能单独形成 effort 覆盖。
    assert_eq!(
        normalize_plugin_effort_override(None, Some(" HIGH ".into())),
        (None, None)
    );
}
