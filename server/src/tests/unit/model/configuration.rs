use super::*;
use crate::model::ModelDirectory;

fn input() -> ModelConfigInput {
    ModelConfigInput {
        sort_order: 1,
        display_name: "Model A".into(),
        group_name: None,
        model_type: ModelType::OpenAi,
        base_url: "https://example.com/custom/generate".into(),
        use_full_url: true,
        api_key: "secret".into(),
        tooltip_data: "Model A".into(),
        model_id: "model-a".into(),
        fast_model_id: String::new(),
        default_context: None,
        default_effort: Some("high".into()),
        effort_options: default_effort_options(),
        context_options: default_context_options(),
        openai_endpoint: OPENAI_RESPONSES_ENDPOINT.into(),
        openai_extra_params_enabled: false,
        openai_extra_params: empty_object(),
        custom_headers_enabled: false,
        custom_headers: empty_object(),
        anthropic_extra_params_enabled: false,
        anthropic_extra_params: empty_object(),
        context_window_tokens: Some(200_000),
        max_completion_tokens: None,
        anthropic_max_tokens: None,
        thinking_budget_tokens: None,
        supports_images: false,
    }
}

fn config(input: &ModelConfigInput) -> ModelConfig {
    ModelConfig {
        model_hash: "hash".into(),
        sort_order: input.sort_order,
        display_name: input.display_name.clone(),
        group_name: None,
        model_type: input.model_type,
        base_url: input.base_url.clone(),
        use_full_url: input.use_full_url,
        api_key: input.api_key.clone(),
        tooltip_data: input.tooltip_data.clone(),
        model_id: input.model_id.clone(),
        fast_model_id: input.fast_model_id.clone(),
        default_context: input.default_context.clone(),
        default_effort: input.default_effort.clone(),
        effort_options: input.effort_options.clone(),
        context_options: input.context_options.clone(),
        openai_endpoint: input.openai_endpoint.clone(),
        openai_extra_params_enabled: input.openai_extra_params_enabled,
        openai_extra_params: input.openai_extra_params.clone(),
        custom_headers_enabled: input.custom_headers_enabled,
        custom_headers: input.custom_headers.clone(),
        anthropic_extra_params_enabled: input.anthropic_extra_params_enabled,
        anthropic_extra_params: input.anthropic_extra_params.clone(),
        context_window_tokens: input.context_window_tokens,
        max_completion_tokens: input.max_completion_tokens,
        anthropic_max_tokens: input.anthropic_max_tokens,
        thinking_budget_tokens: input.thinking_budget_tokens,
        supports_images: input.supports_images,
        created_at_ms: 0,
        updated_at_ms: 0,
    }
}

#[test]
fn a_thinking_budget_flows_to_the_spec_and_enables_reasoning_for_anthropic_only() {
    let mut anthropic = input();
    anthropic.model_type = ModelType::Anthropic;
    anthropic.effort_options.clear();
    anthropic.default_effort = None;
    anthropic.thinking_budget_tokens = Some(8_000);
    let mut spec = super::super::ModelSpec::new("model-a");

    config(&anthropic).configure(&mut spec);

    assert_eq!(spec.thinking_budget_tokens, Some(8_000));
    assert!(spec.reasoning.enabled);
    assert_eq!(spec.reasoning.effort, None);

    // OpenAI 模型不消费该字段,也不应因此开启 reasoning。
    let mut openai = input();
    openai.effort_options.clear();
    openai.default_effort = None;
    openai.thinking_budget_tokens = Some(8_000);
    let mut spec = super::super::ModelSpec::new("model-a");

    config(&openai).configure(&mut spec);

    assert!(!spec.reasoning.enabled);

    // 显式关闭 reasoning 优先于预算。
    let mut spec = super::super::ModelSpec::new("model-a");
    spec.reasoning.explicitly_disabled = true;

    config(&anthropic).configure(&mut spec);

    assert!(!spec.reasoning.enabled);
}

#[test]
fn group_patch_distinguishes_omitted_and_cleared_names() {
    let omitted: ModelGroupEdit =
        serde_json::from_value(serde_json::json!({"model_hash":"id"})).unwrap();
    let cleared: ModelGroupEdit =
        serde_json::from_value(serde_json::json!({"model_hash":"id", "group_name":""})).unwrap();
    assert_eq!(omitted.group_name, None);
    assert_eq!(cleared.group_name, Some(String::new()));
}

#[test]
fn normalize_model_input_lowercases_effort_options() {
    let mut input = input();
    input.effort_options = vec!["LOW".into(), "High".into()];

    let normalized = normalize_model_input(&input).unwrap();

    assert_eq!(normalized.effort_options, vec!["low", "high"]);
}

/// 保存入口 strict:轴内非法值/轴外默认必须显式 Config,不能过滤成另一轴。
#[test]
fn effort_axis_rejects_foreign_values_and_out_of_axis_defaults() {
    // 有效轴:trim/lower/去重保序;OpenAI 的 none/minimal 合法。
    let mut input = input();
    input.effort_options = vec![
        " high ".into(),
        "High".into(),
        "XHIGH".into(),
        "none".into(),
        "minimal".into(),
    ];
    input.default_effort = Some(" HIGH ".into());
    let normalized = normalize_model_input(&input).unwrap();
    assert_eq!(
        normalized.effort_options,
        vec!["high", "xhigh", "none", "minimal"]
    );
    assert_eq!(normalized.default_effort, Some("high".into()));

    // 默认 none/off 即使不在轴上也是轴级禁用选择,不被改写成轴首项。
    input.default_effort = Some("none".into());
    let normalized = normalize_model_input(&input).unwrap();
    assert_eq!(normalized.default_effort, Some("none".into()));

    // 轴内出现 provider 域外值:显式拒绝,不再过滤/回退。
    input.default_effort = None;
    input.effort_options = vec!["turbo".into(), "low".into()];
    assert!(matches!(
        normalize_model_input(&input),
        Err(Error::Config(_))
    ));
    input.effort_options = vec!["turbo".into()];
    assert!(matches!(
        normalize_model_input(&input),
        Err(Error::Config(_))
    ));
    input.effort_options = vec!["  ".into()];
    assert!(matches!(
        normalize_model_input(&input),
        Err(Error::Config(_))
    ));

    // 轴合法但默认不在轴上(也不是 none/off):回退轴首项,不改写 provider 域。
    input.effort_options = vec!["low".into(), "high".into()];
    input.default_effort = Some("max".into());
    let normalized = normalize_model_input(&input).unwrap();
    assert_eq!(normalized.effort_options, ["low", "high"]);
    assert_eq!(normalized.default_effort.as_deref(), Some("low"));

    // provider 域外默认也按轴成员规则回轴首，不在保存期返回 Config。
    input.effort_options = vec!["low".into()];
    input.default_effort = Some("turbo".into());
    let normalized = normalize_model_input(&input).unwrap();
    assert_eq!(normalized.effort_options, ["low"]);
    assert_eq!(normalized.default_effort.as_deref(), Some("low"));

    // 显式空轴表示不支持 reasoning；陈旧默认清成 None，不产生 Config。
    input.effort_options = Vec::new();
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

/// 插件用户覆盖:显式空轴无条件重置;非空轴与内置保存共享宽松归一。
#[test]
fn plugin_effort_override_keeps_permissive_normalization() {
    let axis = |values: &[&str]| {
        values
            .iter()
            .map(|value| (*value).into())
            .collect::<Vec<String>>()
    };

    // 提供非空轴:过滤、去重、默认锚定与内置一致。
    let (options, default) = normalize_plugin_effort_override(
        Some(axis(&["turbo", "low", "LOW"])),
        Some("turbo".into()),
    );
    assert_eq!(options, Some(axis(&["low"])));
    assert_eq!(default, Some("low".into()));

    // 显式空轴是控制面的重置信号:即使同时携带默认值也一并清除。
    assert_eq!(
        normalize_plugin_effort_override(Some(Vec::new()), Some("turbo".into())),
        (None, None)
    );
    assert_eq!(
        normalize_plugin_effort_override(Some(Vec::new()), None),
        (None, None)
    );
    // `None` 与显式空轴一样是无 effort 覆盖;默认值不能脱离轴单独存在。
    assert_eq!(
        normalize_plugin_effort_override(None, Some(" HIGH ".into())),
        (None, None)
    );
    assert_eq!(normalize_plugin_effort_override(None, None), (None, None));

    // 非空全无效轴回填默认五档(与内置一致的宽松归一)。
    let (options, default) = normalize_plugin_effort_override(Some(axis(&["turbo"])), None);
    assert_eq!(options, Some(default_effort_options()));
    assert_eq!(default, Some("low".into()));

    assert_eq!(
        EFFORT_WHITELIST,
        ["none", "minimal", "low", "medium", "high", "xhigh", "max"]
    );
}

#[test]
fn normalize_default_context_trims_lowercases_and_falls_back_to_the_first_axis_option() {
    let mut input = input();
    input.context_window_tokens = None;
    input.default_context = Some("  1M ".into());
    assert_eq!(
        normalize_model_input(&input).unwrap().default_context,
        Some("1m".into())
    );
    input.default_context = Some("   ".into());
    assert_eq!(
        normalize_model_input(&input).unwrap().default_context,
        Some("200k".into())
    );
    // 默认不能脱离保存后的有效窗口轴。
    input.default_context = Some("2m".into());
    assert_eq!(
        normalize_model_input(&input).unwrap().default_context,
        Some("200k".into())
    );
    // 窗口存在时默认档位是窗口的轴表示,与 variant_axis 首项一致。
    input.default_context = None;
    input.context_window_tokens = Some(100_000);
    assert_eq!(
        normalize_model_input(&input).unwrap().default_context,
        Some("100000".into())
    );
    // 无窗口且轴为空时保持未指定,不猜测 200k 窗口。
    input.context_window_tokens = None;
    input.context_options = Vec::new();
    assert_eq!(normalize_model_input(&input).unwrap().default_context, None);
}

#[test]
fn hash_covers_url_model_and_key() {
    let original = input();
    let expected = Sha256::digest(
        "openai-responses\nhttps://example.com/custom/generate\nmodel-a\nsecret".as_bytes(),
    );
    assert_eq!(
        ModelDirectory::model_hash(&original).unwrap(),
        hex::encode(&expected[..3])
    );
}

#[test]
fn request_url_is_exact_and_protocol_does_not_depend_on_its_path() {
    assert_eq!(
        resolve_request_url(
            ModelType::OpenAi,
            "https://example.com/custom/generate?api-version=2026-01-01",
            OPENAI_RESPONSES_ENDPOINT,
            true,
        )
        .unwrap(),
        "https://example.com/custom/generate?api-version=2026-01-01"
    );
    assert_eq!(
        resolve_request_url(
            ModelType::OpenAi,
            "https://example.com/another/arbitrary/path",
            OPENAI_CHAT_ENDPOINT,
            true,
        )
        .unwrap(),
        "https://example.com/another/arbitrary/path"
    );
    assert_eq!(
        resolve_request_url(ModelType::Anthropic, "https://example.com/claude", "", true).unwrap(),
        "https://example.com/claude"
    );
    assert_eq!(
        resolve_request_url(
            ModelType::Anthropic,
            "https://example.com/claude/",
            "",
            true
        )
        .unwrap(),
        "https://example.com/claude/"
    );
    assert_eq!(
        resolve_request_url(
            ModelType::OpenAi,
            "https://example.com/v1",
            OPENAI_RESPONSES_ENDPOINT,
            false,
        )
        .unwrap(),
        "https://example.com/v1/responses"
    );
    assert_eq!(
        resolve_request_url(ModelType::Anthropic, "https://example.com/v1", "", false).unwrap(),
        "https://example.com/v1/messages"
    );
}

#[test]
fn configured_context_window_does_not_override_the_client_request() {
    let input = input();
    let mut config = config(&input);
    config.context_window_tokens = Some(350_000);
    let mut requested = super::super::ModelSpec::new("model-a");
    requested.context_window_tokens = Some(200_000);

    config.configure(&mut requested);

    assert_eq!(requested.context_window_tokens, Some(200_000));
}

#[test]
fn configured_context_window_fills_missing_client_value() {
    let input = input();
    let mut config = config(&input);
    config.context_window_tokens = Some(350_000);
    let mut requested = super::super::ModelSpec::new("model-a");

    config.configure(&mut requested);

    assert_eq!(requested.context_window_tokens, Some(350_000));
}

#[test]
fn configured_default_context_fills_missing_window_and_client_value() {
    let input = input();
    let mut config = config(&input);
    config.context_window_tokens = None;
    config.default_context = Some("1m".into());
    let mut requested = super::super::ModelSpec::new("model-a");

    config.configure(&mut requested);

    // 配置窗口为空时,默认 Context 档位解析出的 token 数兜底。
    assert_eq!(requested.context_window_tokens, Some(1_000_000));
}

fn axis() -> ModelVariantAxis {
    ModelVariantAxis {
        context_options: vec!["200k".into(), "1m".into()],
        effort_options: vec!["low".into(), "high".into()],
        ..Default::default()
    }
}

#[test]
fn variant_slug_round_trips_with_and_without_fast() {
    let axis = axis();
    let parts = ModelVariantParts {
        context: "1m".into(),
        effort: Some("low".into()),
        fast: true,
    };
    let slug = axis.bake_slug("hash", &parts);
    assert_eq!(slug, "hash-1m-low-fast");
    assert_eq!(axis.parse_slug("hash", &slug), Some(parts));
    assert_eq!(
        axis.parse_slug("hash", "hash-200k-high"),
        Some(ModelVariantParts {
            context: "200k".into(),
            effort: Some("high".into()),
            fast: false,
        })
    );
    assert_eq!(axis.parse_slug("hash", "hash-1m"), None);
    assert_eq!(axis.parse_slug("hash", "hash-1m-gone"), None);
    assert_eq!(axis.parse_slug("hash", "other-1m-low"), None);
}

#[test]
fn fast_model_id_selects_the_fast_upstream_and_keeps_model_identity() {
    let standard = input();
    let mut with_fast = input();
    with_fast.fast_model_id = "  model-a-fast  ".into();
    let saved = crate::model::normalize_model_input(&with_fast).unwrap();
    assert_eq!(saved.fast_model_id, "model-a-fast");
    // The stored hash is the model identity; the Fast alias is routing data.
    assert_eq!(
        ModelDirectory::model_hash(&with_fast).unwrap(),
        ModelDirectory::model_hash(&standard).unwrap()
    );

    let routed = config(&with_fast);
    assert_eq!(routed.upstream_model_id(false).unwrap(), "model-a");
    assert_eq!(routed.upstream_model_id(true).unwrap(), "model-a-fast");

    let missing = config(&standard);
    assert_eq!(missing.upstream_model_id(false).unwrap(), "model-a");
    let error = missing.upstream_model_id(true).unwrap_err().to_string();
    assert!(error.contains("no Fast model ID"), "{error}");
}

#[test]
fn variant_slug_omits_the_effort_segment_when_the_model_has_no_reasoning_axis() {
    let axis = ModelVariantAxis {
        context_options: vec!["200k".into(), "1m".into()],
        effort_options: Vec::new(),
        ..Default::default()
    };
    let parts = ModelVariantParts {
        context: "1m".into(),
        effort: None,
        fast: false,
    };
    assert_eq!(axis.bake_slug("hash", &parts), "hash-1m");
    assert_eq!(axis.parse_slug("hash", "hash-1m"), Some(parts));
    assert_eq!(
        axis.parse_slug("hash", "hash-1m-fast"),
        Some(ModelVariantParts {
            context: "1m".into(),
            effort: None,
            fast: true,
        })
    );
    assert_eq!(axis.parse_slug("hash", "hash-1m-low"), None);
    assert_eq!(
        axis.default_parts(),
        Some(ModelVariantParts {
            context: "200k".into(),
            effort: None,
            fast: false,
        })
    );
}

#[test]
fn variant_slug_parses_the_catalog_bracket_representation() {
    let axis = axis();
    assert_eq!(
        axis.parse_slug("hash", "hash[context=1m,reasoning=low,fast=true]"),
        Some(ModelVariantParts {
            context: "1m".into(),
            effort: Some("low".into()),
            fast: true,
        })
    );
    assert_eq!(
        axis.parse_slug("hash", "hash[context=200k,reasoning=high,fast=false]"),
        Some(ModelVariantParts {
            context: "200k".into(),
            effort: Some("high".into()),
            fast: false,
        })
    );
    // 与连字符 slug 同口径:档位必须落在轴上。
    assert_eq!(
        axis.parse_slug("hash", "hash[context=2m,reasoning=low,fast=false]"),
        None
    );
    assert_eq!(
        axis.parse_slug("hash", "hash[context=1m,reasoning=gone,fast=false]"),
        None
    );
    assert_eq!(axis.parse_slug("hash", "hash[reasoning=low]"), None);

    let no_effort = ModelVariantAxis {
        context_options: vec!["200k".into(), "1m".into()],
        effort_options: Vec::new(),
        ..Default::default()
    };
    assert_eq!(
        no_effort.parse_slug("hash", "hash[context=1m,fast=false]"),
        Some(ModelVariantParts {
            context: "1m".into(),
            effort: None,
            fast: false,
        })
    );
    assert_eq!(
        no_effort.parse_slug("hash", "hash[context=1m,reasoning=low,fast=false]"),
        None
    );
}

#[test]
fn default_variant_falls_back_to_the_first_axis_option() {
    let axis = ModelVariantAxis {
        context_options: vec!["272k".into(), "200k".into(), "1m".into()],
        effort_options: vec!["low".into(), "high".into()],
        ..Default::default()
    };
    assert_eq!(
        axis.default_parts(),
        Some(ModelVariantParts {
            context: "272k".into(),
            effort: Some("low".into()),
            fast: false,
        })
    );
    let single = ModelVariantAxis {
        context_options: vec!["272k".into(), "1m".into()],
        effort_options: vec!["low".into()],
        ..Default::default()
    };
    assert_eq!(
        single.default_parts(),
        Some(ModelVariantParts {
            context: "272k".into(),
            effort: Some("low".into()),
            fast: false,
        })
    );
}

#[test]
fn default_variant_falls_back_to_the_axis_for_out_of_axis_effort_defaults() {
    // context 的轴外命名默认回退轴首项（context 不在本次 effort 变更内）。
    let context_fallback = ModelVariantAxis {
        context_options: vec!["272k".into(), "200k".into()],
        effort_options: vec!["low".into(), "high".into()],
        default_context: Some("2m".into()),
        default_effort: None,
    };
    let parts = context_fallback.default_parts();
    assert_eq!(
        parts,
        Some(ModelVariantParts {
            context: "272k".into(),
            effort: Some("low".into()),
            fast: false,
        })
    );

    // effort 的轴外显式默认回退轴首项，并烘焙可回读的 slug。
    let out_of_axis = ModelVariantAxis {
        context_options: vec!["272k".into(), "200k".into()],
        effort_options: vec!["low".into(), "high".into()],
        default_context: Some("272k".into()),
        default_effort: Some("max".into()),
    };
    let parts = out_of_axis
        .default_parts()
        .expect("axis has a first option");
    assert_eq!(parts.effort.as_deref(), Some("low"));
    let slug = out_of_axis.bake_slug("abcd1234", &parts);
    assert_eq!(out_of_axis.parse_slug("abcd1234", &slug), Some(parts));

    // 轴外 none/off 是显式禁用例外，仍可烘焙并回读。
    let disabled = ModelVariantAxis {
        default_effort: Some("none".into()),
        ..out_of_axis
    };
    let parts = disabled.default_parts().expect("none is a valid default");
    assert_eq!(parts.effort.as_deref(), Some("none"));
    let slug = disabled.bake_slug("abcd1234", &parts);
    assert_eq!(disabled.parse_slug("abcd1234", &slug), Some(parts));

    // Legacy uppercase disables normalize instead of falling back to low.
    let uppercase = ModelVariantAxis {
        default_effort: Some("NONE".into()),
        ..disabled
    };
    assert_eq!(
        uppercase.default_parts().unwrap().effort.as_deref(),
        Some("none")
    );
}

#[test]
fn default_variant_without_a_context_axis_is_none() {
    // 无 context 轴且无显式默认时无法烘焙 slug;effort 轴空恒为 None。
    let axis = ModelVariantAxis {
        effort_options: vec!["low".into()],
        ..Default::default()
    };
    assert_eq!(axis.default_parts(), None);
    // 可解析的裸 token 默认即便 effort 轴为空也可烘焙 slug;空轴清 effort 默认。
    let explicit = ModelVariantAxis {
        default_context: Some("200000".into()),
        ..Default::default()
    };
    assert_eq!(
        explicit.default_parts(),
        Some(ModelVariantParts {
            context: "200000".into(),
            effort: None,
            fast: false,
        })
    );
    // 空 effort 轴 + 启用默认清成无 effort 的默认变体。
    let cleared_default = ModelVariantAxis {
        default_context: Some("200000".into()),
        default_effort: Some("high".into()),
        ..Default::default()
    };
    assert_eq!(
        cleared_default.default_parts(),
        Some(ModelVariantParts {
            context: "200000".into(),
            effort: None,
            fast: false,
        })
    );
    let unreadable = ModelVariantAxis {
        default_context: Some("200k".into()),
        ..Default::default()
    };
    assert_eq!(unreadable.default_parts(), None);
}

#[test]
fn parameter_validation_normalizes_case_and_lists_valid_options() {
    let axis = axis();
    assert_eq!(axis.validate_effort("HIGH").unwrap(), "high");
    assert_eq!(axis.validate_context("200000").unwrap(), "200k");
    assert!(matches!(
        axis.validate_effort("gone"),
        Err(Error::Protocol(message)) if message.contains("low, high")
    ));
    assert!(matches!(
        axis.validate_context("2m"),
        Err(Error::Protocol(message)) if message.contains("200k, 1m")
    ));
    let no_effort = ModelVariantAxis {
        context_options: vec!["200k".into()],
        effort_options: Vec::new(),
        ..Default::default()
    };
    assert!(no_effort.validate_effort("high").is_err());
}

/// Custom headers are saved through `normalize_model_input`; an illegal
/// name or value must fail before the configuration can reach reqwest. The
/// legal control keeps the boundary from passing by rejecting everything.
#[test]
fn custom_header_names_and_values_reject_illegal_boundaries() {
    let base = input();
    let with_header = |name: &str, value: serde_json::Value| {
        let mut candidate = base.clone();
        candidate.custom_headers_enabled = true;
        candidate.custom_headers =
            serde_json::Value::Object([(name.to_owned(), value)].into_iter().collect());
        candidate
    };
    let error = |candidate: &ModelConfigInput| match normalize_model_input(candidate) {
        Err(Error::Config(message)) => message,
        other => panic!("expected a Config error, got {other:?}"),
    };

    for name in [
        "",
        "Bad Header",
        "Bad:Header",
        "Bad\nHeader",
        "Bad\tHeader",
        "名",
    ] {
        let message = error(&with_header(name, serde_json::json!("ok")));
        assert!(
            message.starts_with("invalid custom header name:"),
            "header name {name:?} must be rejected as a name, got {message:?}"
        );
    }
    for value in [
        "line\nbreak",
        "carriage\rreturn",
        "nul\0byte",
        "del\u{7f}",
        "ok\r\nX-Evil: 1",
    ] {
        let message = error(&with_header("X-Test", serde_json::json!(value)));
        assert!(
            message.starts_with("invalid custom header value:"),
            "header value {value:?} must be rejected as a value, got {message:?}"
        );
    }

    // Legal boundary shapes stay untouched: token names (including uppercase
    // and underscore), an empty value, and space-padded values are valid.
    let legal = serde_json::json!({
        "X-Trace-Id": "abc-123",
        "Authorization": "Bearer token",
        "X_Empty": "",
        "X-Padded": " padded ",
    });
    let mut candidate = base;
    candidate.custom_headers_enabled = true;
    candidate.custom_headers = legal.clone();
    let normalized = normalize_model_input(&candidate).unwrap();
    assert_eq!(normalized.custom_headers, legal);
}

/// The header container is part of the same contract: it must be a JSON
/// object, and every entry must be a string. These are the public save-entry
/// errors from `normalize_model_input`, not direct helper calls.
#[test]
fn custom_headers_require_an_object_of_strings() {
    let base = input();
    let with_headers = |headers: serde_json::Value| {
        let mut candidate = base.clone();
        candidate.custom_headers_enabled = true;
        candidate.custom_headers = headers;
        candidate
    };
    let error = |candidate: &ModelConfigInput| match normalize_model_input(candidate) {
        Err(Error::Config(message)) => message,
        other => panic!("expected a Config error, got {other:?}"),
    };

    for headers in [
        serde_json::json!(null),
        serde_json::json!([]),
        serde_json::json!("X-Test: value"),
        serde_json::json!(1),
    ] {
        assert_eq!(
            error(&with_headers(headers.clone())),
            "custom headers must be a JSON object",
            "headers {headers:?}"
        );
    }

    for value in [
        serde_json::json!(1),
        serde_json::json!(null),
        serde_json::json!(true),
        serde_json::json!(["value"]),
        serde_json::json!({"value": "nested"}),
    ] {
        let headers = serde_json::json!({ "X-Test": value.clone() });
        assert_eq!(
            error(&with_headers(headers)),
            "custom header values must be strings",
            "value {value:?}"
        );
    }
}

/// `custom_headers_enabled` controls request application, not save-time
/// validation. The HTTP library allows obs-text bytes in values, so a legal
/// non-ASCII UTF-8 value must pass this boundary and remain unchanged.
#[test]
fn custom_header_disabled_still_validates_and_allows_obs_text() {
    let base = input();

    let mut illegal = base.clone();
    illegal.custom_headers_enabled = false;
    illegal.custom_headers = serde_json::json!({"Bad Header": "value"});
    assert!(matches!(
        normalize_model_input(&illegal),
        Err(Error::Config(message)) if message.starts_with("invalid custom header name:")
    ));

    let mut legal = base;
    legal.custom_headers_enabled = false;
    legal.custom_headers = serde_json::json!({
        "X-Obs-Text": "café",
        "X-Trace": "ok",
    });
    let normalized = normalize_model_input(&legal).unwrap();
    assert!(!normalized.custom_headers_enabled);
    assert_eq!(normalized.custom_headers, legal.custom_headers);
}
