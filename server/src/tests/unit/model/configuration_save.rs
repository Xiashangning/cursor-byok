use super::*;

fn input() -> ModelConfigInput {
    serde_json::from_value(serde_json::json!({
        "display_name":"test", "base_url":"https://example.invalid",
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
                crate::Error::ModelValidation(message)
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
                crate::Error::ModelValidation(message) if message.starts_with(expected_prefix)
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
    let mut input = input();
    input.effort_options = vec![
        "xhigh".into(),
        "HIGH".into(),
        "minimal".into(),
        "max".into(),
    ];
    input.default_effort = Some("xhigh".into());
    // OpenAI keeps every documented level, including minimal.
    let normalized = normalize_model_input(&input).unwrap();
    assert_eq!(
        normalized.effort_options,
        ["xhigh", "high", "minimal", "max"]
    );
    assert_eq!(normalized.default_effort.as_deref(), Some("xhigh"));

    // A provider-valid default outside the saved axis falls back to the first
    // axis entry, not Config.
    input.effort_options = vec!["low".into()];
    input.default_effort = Some("high".into());
    let normalized = normalize_model_input(&input).unwrap();
    assert_eq!(normalized.effort_options, ["low"]);
    assert_eq!(normalized.default_effort.as_deref(), Some("low"));

    // `none`/`off` are axis-level disables, not provider effort levels: they
    // survive a non-empty axis and keep the saved default.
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
    input.effort_options = vec!["turbo".into()];
    input.default_effort = Some("turbo".into());
    assert!(matches!(
        normalize_model_input(&input),
        Err(Error::ModelValidation(_))
    ));
}

#[test]
fn none_and_off_defaults_disable_reasoning() {
    use crate::model::ModelSpec;
    for (effort_options, default_effort) in [
        (vec!["none".into(), "off".into()], "off"),
        (vec!["low".into(), "high".into()], "none"),
    ] {
        let mut input = input();
        input.effort_options = effort_options;
        input.default_effort = Some(default_effort.into());
        let normalized = normalize_model_input(&input).unwrap();
        assert_eq!(normalized.effort_options, input.effort_options);
        assert_eq!(normalized.default_effort.as_deref(), Some(default_effort));

        let model = ModelConfig {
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

#[test]
fn a_second_configure_pass_keeps_a_valid_saved_default_effort() {
    use crate::model::ModelSpec;
    let model = ModelConfig {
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
    use crate::model::ModelSpec;
    for echoed in [false, true] {
        let model = ModelConfig {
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
    use crate::model::ModelSpec;
    let model = ModelConfig {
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
fn invalid_client_effort_survives_the_capability_gate() {
    use crate::model::ModelSpec;
    let model = ModelConfig {
        effort_options: vec!["low".into()],
        default_effort: None,
        ..Default::default()
    };
    let mut spec = ModelSpec::new("local");
    spec.reasoning.effort = Some("turbo".into());
    spec.reasoning.enabled = true;

    for _ in 0..2 {
        model.configure(&mut spec);
        // Keep the explicit invalid value for the adapter's pre-HTTP Config;
        // a missing axis may not silently rewrite it.
        assert_eq!(spec.reasoning.effort.as_deref(), Some("turbo"));
        assert!(spec.reasoning.enabled);
    }
}

#[test]
fn a_disable_default_does_not_block_an_explicit_valid_client_effort() {
    use crate::model::ModelSpec;
    for default in ["none", "off"] {
        let model = ModelConfig {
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
fn explicit_disable_wins_over_invalid_saved_effort() {
    use crate::model::ModelSpec;
    let model = ModelConfig {
        effort_options: vec!["low".into()],
        default_effort: Some("high".into()),
        ..Default::default()
    };
    let mut spec = ModelSpec::new("local");
    spec.reasoning.explicitly_disabled = true;

    // A second configure must not let the saved effort re-enable reasoning
    // behind an explicit disable.
    model.configure(&mut spec);
    model.configure(&mut spec);
    assert!(spec.reasoning.explicitly_disabled);
    assert!(!spec.reasoning.enabled);
    assert_eq!(spec.reasoning.effort, None);
}

#[test]
fn client_valid_effort_survives_a_legacy_invalid_axis() {
    use crate::model::ModelSpec;
    // Old/manual rows may have an invalid axis member. A provider-valid
    // explicit client value is still legal and must not be gated away by the
    // invalid axis; the final request-body check only sees the valid value.
    let model = ModelConfig {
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
fn reasoning_is_enabled_only_by_a_saved_axis_or_default() {
    use crate::model::{ModelSpec, ReasoningSpec};
    let no_axis = ModelConfig {
        effort_options: Vec::new(),
        default_effort: None,
        ..Default::default()
    };
    let mut spec = ModelSpec::new("local");
    no_axis.configure(&mut spec);
    assert_eq!(spec.reasoning, ReasoningSpec::default());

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
    use crate::model::ModelSpec;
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
    use crate::model::ModelSpec;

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

#[test]
fn canonical_base_url_uses_url_parser_normalization_and_keeps_significant_parts() {
    assert_eq!(
        normalize_request_url("  HTTPS://Example.COM:443/v1/  ").unwrap(),
        "https://example.com/v1"
    );
    assert_eq!(
        normalize_request_url("https://example.com").unwrap(),
        "https://example.com/"
    );
    assert_eq!(
        normalize_request_url("https://example.com/").unwrap(),
        "https://example.com/"
    );
    assert_eq!(
        normalize_request_url("https://example.com/v1/../v1/a/").unwrap(),
        "https://example.com/v1/a"
    );
    assert_eq!(
        normalize_request_url("http://example.com:80/v1/").unwrap(),
        "http://example.com/v1"
    );
    assert_eq!(
        normalize_request_url("https://example.com/v1/").unwrap(),
        normalize_request_url("https://example.com/v1").unwrap()
    );

    for (left, right) in [
        ("https://example.com/v1?a=1", "https://example.com/v1"),
        ("https://user:pass@example.com/v1", "https://example.com/v1"),
        ("https://example.com/a/b", "https://example.com/a/c"),
        ("https://example.com:8443/v1", "https://example.com/v1"),
    ] {
        assert_ne!(
            normalize_request_url(left).unwrap(),
            normalize_request_url(right).unwrap(),
            "{left} vs {right} must remain significant"
        );
    }
    for invalid in [
        "not a url",
        "ftp://example.com/v1",
        "https://",
        "https://example.com/v1#fragment",
    ] {
        assert!(
            matches!(normalize_request_url(invalid), Err(Error::Config(_))),
            "{invalid} must be rejected"
        );
    }
}

#[test]
fn canonical_base_url_feeds_request_url_and_normalized_storage() {
    assert_eq!(
        resolve_request_url(
            "HTTPS://Example.COM:443/v1/",
            OPENAI_RESPONSES_ENDPOINT,
            false
        )
        .unwrap(),
        "https://example.com/v1/responses"
    );
    assert_eq!(
        resolve_request_url(
            "https://example.com/v1/?api-version=2026-01-01",
            OPENAI_CHAT_ENDPOINT,
            false
        )
        .unwrap(),
        "https://example.com/v1/chat/completions?api-version=2026-01-01"
    );
    let mut candidate = input();
    candidate.base_url = "  HTTPS://Example.COM:443/custom/generate/  ".into();
    let normalized = normalize_model_input(&candidate).unwrap();
    assert_eq!(normalized.base_url, "https://example.com/custom/generate");
}

#[test]
fn full_url_trailing_slash_is_preserved_for_request_hash_and_preserve() {
    let mut full = input();
    full.use_full_url = true;
    full.base_url = "https://example.com/custom/responses/".into();
    let normalized = normalize_model_input(&full).unwrap();
    assert_eq!(normalized.base_url, "https://example.com/custom/responses/");
    let model = ModelConfig {
        base_url: normalized.base_url.clone(),
        use_full_url: true,
        openai_endpoint: OPENAI_RESPONSES_ENDPOINT.into(),
        ..Default::default()
    };
    assert_eq!(
        model.request_url().unwrap(),
        "https://example.com/custom/responses/"
    );
    let with_slash = crate::model::ModelDirectory::builtin_model_id(&normalized).unwrap();
    let mut without_slash_input = normalized.clone();
    without_slash_input.base_url = "https://example.com/custom/responses".into();
    let without_slash =
        crate::model::ModelDirectory::builtin_model_id(&without_slash_input).unwrap();
    assert_ne!(with_slash, without_slash);

    let source = ModelConfig {
        base_url: "https://api.example.com/v1/responses/".into(),
        use_full_url: true,
        api_key: "stored-key".into(),
        model_id: "model-a".into(),
        custom_headers: serde_json::json!({}),
        ..Default::default()
    };
    let mut preserved =
        complete_target(serde_json::json!({"op": "preserve"}), serde_json::json!({}));
    preserved.use_full_url = true;
    preserved.base_url = "https://api.example.com/v1/responses/".into();
    let resolved = resolve_model_target(&preserved, Some(&source)).unwrap();
    assert_eq!(resolved.base_url, "https://api.example.com/v1/responses/");
    assert_eq!(resolved.api_key, "stored-key");
    let mut changed_slash = preserved.clone();
    changed_slash.base_url = "https://api.example.com/v1/responses".into();
    assert!(matches!(
        resolve_model_target(&changed_slash, Some(&source)),
        Err(Error::ModelValidation(_))
    ));

    // Ordinary base URLs keep canonical trailing-slash equivalence.
    let mut ordinary = input();
    ordinary.use_full_url = false;
    ordinary.base_url = "https://example.com/v1/".into();
    let normalized = normalize_model_input(&ordinary).unwrap();
    assert_eq!(normalized.base_url, "https://example.com/v1");
    assert_eq!(
        resolve_request_url("https://example.com/v1/", OPENAI_RESPONSES_ENDPOINT, false).unwrap(),
        "https://example.com/v1/responses"
    );
}

fn target_input(value: serde_json::Value) -> ModelTargetInput {
    serde_json::from_value(value).unwrap()
}

fn stored_source() -> ModelConfig {
    ModelConfig {
        model_hash: "source".into(),
        display_name: "Source".into(),
        base_url: "https://api.example.com/v1".into(),
        api_key: "stored-key".into(),
        model_id: "model-a".into(),
        custom_headers_enabled: true,
        custom_headers: serde_json::json!({
            "Authorization": "Bearer stored-header",
            "X-Tenant": "tenant-a"
        }),
        ..Default::default()
    }
}

fn complete_target(api_key: serde_json::Value, headers: serde_json::Value) -> ModelTargetInput {
    target_input(serde_json::json!({
        "sort_order": 2,
        "display_name": "Target",
        "group_name": null,
        "base_url": "https://api.example.com/v1",
        "use_full_url": false,
        "api_key": api_key,
        "tooltip_data": "note",
        "model_id": "model-b",
        "fast_model_id": "",
        "default_context": null,
        "default_effort": null,
        "effort_options": ["low", "high"],
        "context_options": ["200k", "1m"],
        "openai_endpoint": "/v1/responses",
        "openai_extra_params_enabled": false,
        "openai_extra_params": {},
        "custom_headers_enabled": true,
        "custom_headers": headers,
        "context_window_tokens": null,
        "max_completion_tokens": null,
        "supports_images": false
    }))
}

#[test]
fn explicit_secret_operations_are_resolved_against_the_source_model() {
    let source = stored_source();
    let preserved = complete_target(
        serde_json::json!({"op": "preserve"}),
        serde_json::json!({
            "authorization": {"op": "preserve"},
            "X-Marker": crate::model::REDACTED_SECRET
        }),
    );
    let resolved = resolve_model_target(&preserved, Some(&source)).unwrap();
    assert_eq!(resolved.api_key, "stored-key");
    assert_eq!(resolved.model_id, "model-b");
    assert_eq!(
        resolved.custom_headers["authorization"],
        "Bearer stored-header"
    );
    assert_eq!(
        resolved.custom_headers["X-Marker"],
        crate::model::REDACTED_SECRET
    );
    assert!(resolved.custom_headers.get("X-Tenant").is_none());

    let mut canonical_equivalent = preserved.clone();
    canonical_equivalent.base_url = "  HTTPS://API.EXAMPLE.COM:443/v1/  ".into();
    let resolved = resolve_model_target(&canonical_equivalent, Some(&source)).unwrap();
    assert_eq!(resolved.base_url, "https://api.example.com/v1");
    assert_eq!(resolved.api_key, "stored-key");

    let mut changed_url = preserved.clone();
    changed_url.base_url = "https://other.example.com/v1".into();
    assert!(matches!(
        resolve_model_target(&changed_url, Some(&source)),
        Err(Error::ModelValidation(_))
    ));

    let mut clear_key = preserved.clone();
    clear_key.api_key = SecretOperation::Clear;
    assert!(matches!(
        resolve_model_target(&clear_key, Some(&source)),
        Err(Error::ModelValidation(_))
    ));
    assert!(resolve_model_target(
        &complete_target(
            serde_json::json!({"op": "replace", "value": "new"}),
            serde_json::json!({})
        ),
        None
    )
    .is_ok());
    assert!(matches!(
        resolve_model_target(
            &complete_target(serde_json::json!({"op": "preserve"}), serde_json::json!({})),
            None
        ),
        Err(Error::ModelValidation(_))
    ));
    assert!(matches!(
        resolve_model_target(
            &complete_target(serde_json::json!({"op": "clear"}), serde_json::json!({})),
            None
        ),
        Err(Error::ModelValidation(_))
    ));

    let missing_header = complete_target(
        serde_json::json!({"op": "preserve"}),
        serde_json::json!({"X-Missing": {"op": "preserve"}}),
    );
    assert!(matches!(
        resolve_model_target(&missing_header, Some(&source)),
        Err(Error::ModelValidation(_))
    ));

    let literal_replace = complete_target(
        serde_json::json!({"op": "replace", "value": crate::model::REDACTED_SECRET}),
        serde_json::json!({"Authorization": crate::model::REDACTED_SECRET}),
    );
    let resolved = resolve_model_target(&literal_replace, Some(&source)).unwrap();
    assert_eq!(resolved.api_key, crate::model::REDACTED_SECRET);
    assert_eq!(
        resolved.custom_headers["Authorization"],
        crate::model::REDACTED_SECRET
    );
}

#[test]
fn ordinary_header_preserve_does_not_require_unchanged_base_url() {
    let mut source = stored_source();
    source.custom_headers = serde_json::json!({
        "Authorization": "Bearer stored-header",
        "X-Tenant": "tenant-a",
        "User-Agent": "codex-cli"
    });
    let mut target = complete_target(
        serde_json::json!({"op": "replace", "value": "new-key"}),
        serde_json::json!({
            "User-Agent": {"op": "preserve"},
            "X-Tenant": {"op": "preserve"}
        }),
    );
    target.base_url = "https://other.example.com/v1".into();
    let resolved = resolve_model_target(&target, Some(&source)).unwrap();
    assert_eq!(resolved.api_key, "new-key");
    assert_eq!(resolved.base_url, "https://other.example.com/v1");
    assert_eq!(resolved.custom_headers["User-Agent"], "codex-cli");
    assert_eq!(resolved.custom_headers["X-Tenant"], "tenant-a");

    let mut sensitive = target.clone();
    sensitive.custom_headers = [(
        "Authorization".into(),
        HeaderTarget::Preserve(PreserveHeaderOperation {
            op: PreserveHeaderOp::Preserve,
        }),
    )]
    .into_iter()
    .collect();
    assert!(matches!(
        resolve_model_target(&sensitive, Some(&source)),
        Err(Error::ModelValidation(_))
    ));

    source.base_url = "not a url".into();
    let resolved = resolve_model_target(&target, Some(&source)).unwrap();
    assert_eq!(resolved.custom_headers["X-Tenant"], "tenant-a");
}

#[test]
fn replace_secret_operations_repair_a_corrupt_source_base_url() {
    let mut source = stored_source();
    source.base_url = "not a url".into();
    let replacement = complete_target(
        serde_json::json!({"op": "replace", "value": "new-key"}),
        serde_json::json!({"X-Tenant": "tenant-b"}),
    );
    let resolved = resolve_model_target(&replacement, Some(&source)).unwrap();
    assert_eq!(resolved.base_url, "https://api.example.com/v1");
    assert_eq!(resolved.api_key, "new-key");
    let preserve = complete_target(serde_json::json!({"op": "preserve"}), serde_json::json!({}));
    assert!(matches!(
        resolve_model_target(&preserve, Some(&source)),
        Err(Error::ModelValidation(_))
    ));
}

#[test]
fn target_wire_contract_rejects_legacy_fields_and_validates_executable_inputs() {
    let value = serde_json::to_value(complete_target(
        serde_json::json!({"op": "replace", "value": "key"}),
        serde_json::json!({"X-Tenant": "tenant-a"}),
    ))
    .unwrap();
    let parsed: ModelTargetInput = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(parsed.model_id, "model-b");
    assert!(matches!(parsed.api_key, SecretOperation::Replace { .. }));
    assert_eq!(
        serde_json::to_value(SecretOperation::Preserve).unwrap(),
        serde_json::json!({"op": "preserve"})
    );
    assert_eq!(
        serde_json::to_value(SecretOperation::Replace {
            value: "key".into()
        })
        .unwrap(),
        serde_json::json!({"op": "replace", "value": "key"})
    );
    assert_eq!(
        serde_json::to_value(SecretOperation::Clear).unwrap(),
        serde_json::json!({"op": "clear"})
    );
    for value in [
        serde_json::json!({"op": "preserve", "extra": 1}),
        serde_json::json!({"op": "replace", "value": "key", "extra": 1}),
        serde_json::json!({"op": "clear", "extra": 1}),
    ] {
        assert!(serde_json::from_value::<SecretOperation>(value).is_err());
    }
    assert_eq!(
        serde_json::to_value(HeaderTarget::Preserve(PreserveHeaderOperation {
            op: PreserveHeaderOp::Preserve,
        }))
        .unwrap(),
        serde_json::json!({"op": "preserve"})
    );

    let mut legacy = value.clone();
    legacy["type"] = serde_json::json!("openai");
    assert!(serde_json::from_value::<ModelTargetInput>(legacy).is_err());
    let mut legacy = value.clone();
    legacy["model_type"] = serde_json::json!("openai");
    assert!(serde_json::from_value::<ModelTargetInput>(legacy).is_err());

    for api_key in [
        serde_json::json!({"op": "preserve"}),
        serde_json::json!({"op": "clear"}),
        serde_json::json!({"op": "replace", "value": "  "}),
    ] {
        let target = complete_target(api_key, serde_json::json!({}));
        assert!(matches!(
            resolve_model_target(&target, None),
            Err(Error::ModelValidation(_))
        ));
    }
    let mut empty_id = complete_target(
        serde_json::json!({"op": "replace", "value": "key"}),
        serde_json::json!({}),
    );
    empty_id.model_id.clear();
    assert!(matches!(
        resolve_model_target(&empty_id, None),
        Err(Error::ModelValidation(_))
    ));
    let mut zero_tokens = complete_target(
        serde_json::json!({"op": "replace", "value": "key"}),
        serde_json::json!({}),
    );
    zero_tokens.max_completion_tokens = Some(0);
    assert!(matches!(
        resolve_model_target(&zero_tokens, None),
        Err(Error::ModelValidation(_))
    ));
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

    // 空白-only 轴不成为真实覆盖,与空轴一样重置。
    assert_eq!(
        normalize_plugin_effort_override(Some(vec![" ".into()]), None),
        (None, None)
    );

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
