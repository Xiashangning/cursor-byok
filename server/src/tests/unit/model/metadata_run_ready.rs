//! Run-ready metadata, six modes, rules, and subagent catalog tests.

use super::*;
use crate::model::{ModelSelection, ModelType, ModelVariantAxis, SelectionParameters};

fn selection(reasoning: Option<&str>) -> ModelSelection {
    ModelSelection::Local {
        id: "byok-model".into(),
        parameters: SelectionParameters {
            context: Some("200k".into()),
            reasoning: reasoning.map(str::to_owned),
            fast: Some(true),
        },
    }
}

fn config() -> ModelConfig {
    ModelConfig {
        model_hash: "byok-model".into(),
        display_name: "BYOK Model".into(),
        model_type: ModelType::OpenAi,
        model_id: "gpt-5.3-codex".into(),
        effort_options: vec!["low".into(), "high".into()],
        default_effort: Some("low".into()),
        max_completion_tokens: Some(4096),
        ..Default::default()
    }
}

#[test]
fn run_ready_publishes_the_gpt56_family_and_five_modes() {
    let resolved = ResolvedModel::builtin(selection(Some("high")), &config());
    let ready = run_ready(&resolved);
    assert!(ready.supports_self_summary);
    assert!(ready.routed_model_display_name.is_none());
    let prompt = ready.prompt_model_metadata.expect("prompt metadata");
    assert_eq!(prompt.vendor, "openai");
    assert_eq!(prompt.prompt_version, "gpt5-codex");
    assert!(prompt.is_codex_family);
    assert!(!prompt.is_gpt53_codex);
    assert!(prompt.is_gpt56);
    assert!(prompt.is_gpt5_family);
    assert!(!prompt.is_gpt5);
    assert!(!prompt.is_gpt53_codex_spark);
    assert_eq!(prompt.self_identity_name, "BYOK Model");
    assert_eq!(prompt.reasoning_effort.as_deref(), Some("high"));
    assert_eq!(prompt.agent_token_limit, Some(200_000));
    assert!(!prompt.supports_assistant_message_prefill);
    assert!(prompt.enable_line_numbers);
    assert_eq!(prompt.use_new_plan_mode_prompts, Some(true));
    let nudge = prompt.loop_nudge.expect("loop nudge");
    assert_eq!(nudge.min_repetitions, 3);
    assert_eq!(nudge.min_message_length, 10);
    assert!(nudge.inject_reminder);
    assert_eq!(prompt.progress_reminder_threshold, Some(10));
    assert_eq!(prompt.post_tool_reminders.len(), 1);
    assert_eq!(prompt.post_tool_reminders[0].id, "laziness-prevention");
    assert_eq!(prompt.post_tool_reminders[0].interval_tool_calls, Some(15));
    assert_eq!(prompt.agent_mode_configs.len(), 5);
    assert_eq!(
        prompt
            .agent_mode_configs
            .iter()
            .map(|mode| mode.mode_id.as_str())
            .collect::<Vec<_>>(),
        vec!["agent", "chat", "plan", "debug", "multitask"]
    );
    for mode in &prompt.agent_mode_configs {
        assert!(mode.enable_ask_question_tool);
        let switch = mode
            .switch_mode_tool_config
            .as_ref()
            .expect("switch config");
        let expected: Vec<&str> = match mode.mode_id.as_str() {
            "agent" => vec!["plan", "debug", "multitask"],
            "chat" => vec!["agent", "plan", "debug", "multitask"],
            "plan" => vec!["agent", "debug", "multitask"],
            "debug" => vec!["agent", "plan", "multitask"],
            "multitask" => vec!["agent", "plan", "debug"],
            other => panic!("unexpected mode {other}"),
        };
        assert_eq!(switch.target_modes, expected);
    }
    let ask = prompt.ask_question_config.expect("ask config");
    assert_eq!(ask.tool_name, "AskQuestion");
    assert!(!ask.auto_reject_first);
    assert_eq!(
        prompt
            .feature_flags
            .get("enableAgentStoreConflictNotices")
            .and_then(|flag| flag.value.as_ref()),
        Some(&inference_pb::run_inference_flag_value::Value::BoolValue(
            true
        ))
    );
    assert_eq!(
        prompt
            .feature_flags
            .get("enableEmptyResponseRetry")
            .and_then(|flag| flag.value.as_ref()),
        Some(&inference_pb::run_inference_flag_value::Value::BoolValue(
            true
        ))
    );
    assert_eq!(
        prompt
            .feature_flags
            .get("useClientSideSubagent")
            .and_then(|flag| flag.value.as_ref()),
        Some(&inference_pb::run_inference_flag_value::Value::BoolValue(
            true
        ))
    );
    assert_eq!(
        prompt
            .feature_flags
            .get("subagentSupportInterrupt")
            .and_then(|flag| flag.value.as_ref()),
        Some(&inference_pb::run_inference_flag_value::Value::BoolValue(
            true
        ))
    );
    assert_eq!(
        prompt
            .feature_flags
            .get("longRunningJobs")
            .and_then(|flag| flag.value.as_ref()),
        Some(&inference_pb::run_inference_flag_value::Value::BoolValue(
            true
        ))
    );
    assert_eq!(
        prompt
            .feature_flags
            .get("enableAwaitForSubagents")
            .and_then(|flag| flag.value.as_ref()),
        Some(&inference_pb::run_inference_flag_value::Value::BoolValue(
            true
        ))
    );
    assert_eq!(
        prompt
            .feature_flags
            .get("enableBoundedSubagentAwait")
            .and_then(|flag| flag.value.as_ref()),
        Some(&inference_pb::run_inference_flag_value::Value::BoolValue(
            true
        ))
    );
    assert_eq!(
        prompt
            .feature_flags
            .get("disableBackgroundTaskFollowUp")
            .and_then(|flag| flag.value.as_ref()),
        Some(&inference_pb::run_inference_flag_value::Value::BoolValue(
            false
        ))
    );
    assert_eq!(
        prompt
            .feature_flags
            .get("enableGoalTools")
            .and_then(|flag| flag.value.as_ref()),
        Some(&inference_pb::run_inference_flag_value::Value::BoolValue(
            true
        ))
    );
    assert_eq!(
        prompt
            .feature_flags
            .get("enableSubagentTaskDepthLimit")
            .and_then(|flag| flag.value.as_ref()),
        Some(&inference_pb::run_inference_flag_value::Value::BoolValue(
            true
        ))
    );
    assert_eq!(
        prompt
            .feature_flags
            .get("collectModelUxStats")
            .and_then(|flag| flag.value.as_ref()),
        Some(&inference_pb::run_inference_flag_value::Value::BoolValue(
            false
        ))
    );
    assert_eq!(
        prompt
            .feature_flags
            .get("enableWatchVideoInIdeSubagent")
            .and_then(|flag| flag.value.as_ref()),
        Some(&inference_pb::run_inference_flag_value::Value::BoolValue(
            false
        ))
    );
    assert_eq!(
        prompt
            .feature_flags
            .get("dynamicToolProfile")
            .and_then(|flag| flag.value.as_ref()),
        Some(&inference_pb::run_inference_flag_value::Value::StringValue(
            "all-static".into()
        ))
    );
    assert_eq!(
        prompt
            .feature_flags
            .get("outputNotificationLimit")
            .and_then(|flag| flag.value.as_ref()),
        Some(&inference_pb::run_inference_flag_value::Value::NumberValue(
            100.0
        ))
    );
    assert!(ready.accepts_client_heartbeat);
    assert!(ready.accepts_aborted_finish);
    assert!(!ready.accepts_delta_invocations);
    assert!(!ready.accepts_agent_events);
    assert!(ready.accepts_tool_call_events);
    assert!(!ready.accepts_subagent_model_resolution);
    assert!(!ready.accepts_client_first_call_timings);
    assert!(ready.request_compression.is_none());
    assert!(ready.thinking_notes.is_none());
    assert_eq!(ready.self_summary_flavor.as_deref(), Some("openai-compact"));
    assert!(!ready.self_summary_include_transcript);
    assert_eq!(ready.config_fingerprint.len(), 32);
    let model = ready.resolved_model.expect("model");
    assert_eq!(model.model_id, "byok-model");
    assert!(model.built_in_model);
    assert!(!model.max_mode);
    assert_eq!(model.parameters.len(), 3);
    assert_eq!(model.parameters[0].id, "context");
    assert_eq!(model.parameters[0].value, "200k");
    assert_eq!(model.parameters[1].id, "reasoning");
    assert_eq!(model.parameters[1].value, "high");
    assert_eq!(model.parameters[2].id, "fast");
    assert_eq!(model.parameters[2].value, "true");
    let summary = ready.summarization.expect("summarization");
    assert!(summary.is_fallback_to_main_model);
    assert_eq!(summary.model.expect("summary model").model_id, "byok-model");
    assert_eq!(summary.max_prompt_chars, 0);
    let background = summary.background.expect("background summarization");
    assert_eq!(
        background.unused_percent_tokens_threshold_to_start,
        Some(0.20)
    );
    assert_eq!(
        background.unused_percent_tokens_threshold_to_persist,
        Some(0.25)
    );
    assert!(background.require_trigger_threshold_for_mid_loop_persist);
    assert!(background.discard_on_error);
    assert!(background.unused_tokens_threshold_to_start.is_none());
    assert!(background.unused_tokens_threshold_to_persist.is_none());

    let without_config = ResolvedModel::new(
        ModelSelection::Local {
            id: "byok-model".into(),
            parameters: SelectionParameters::default(),
        },
        None,
    );
    let prompt = run_ready(&without_config)
        .prompt_model_metadata
        .expect("prompt metadata without saved config");
    assert!(prompt.agent_token_limit.is_none());
}

#[test]
fn metadata_catalog_produces_the_subagent_policy_rows() {
    let resolved = ResolvedModel::builtin(selection(None), &config());
    let metadata = RunMetadata {
        rules: vec![agent_pb::CursorRule {
            content: "use spaces".into(),
            ..Default::default()
        }],
        catalog: vec![
            CatalogModel {
                id: "byok-model".into(),
                display_name: "BYOK Model".into(),
                upstream_model_id: "gpt-5.3-codex".into(),
                aliases: vec!["fast-model".into()],
                max_output_tokens: Some(4096),
                axis: Default::default(),
                supports_fast: true,
            },
            CatalogModel {
                id: "plugin:aa:bb:cc".into(),
                display_name: "Plugin Model".into(),
                upstream_model_id: "plugin-upstream".into(),
                aliases: Vec::new(),
                max_output_tokens: None,
                axis: Default::default(),
                supports_fast: false,
            },
        ],
        ..Default::default()
    };
    let ready = run_ready_with_metadata(&resolved, &metadata);
    assert_eq!(ready.non_file_rules, metadata.rules);
    let prompt = ready.prompt_model_metadata.expect("metadata");
    let subagents = prompt.subagent_model_config.expect("subagent config");
    assert_eq!(subagents.force_policy, "none");
    assert!(!subagents.task_tool_omitted);
    assert!(!subagents.parent_max_mode);
    assert_eq!(subagents.parent_requested_model_name, "byok-model");
    assert_eq!(subagents.force_policy, "none");
    assert!(subagents.force_model_id.is_none());
    // The unified catalog has no subagent-type -> model mapping; the runtime
    // keeps the parent model. This is an explicit empty set, not a placeholder.
    assert!(subagents.overrides.is_empty());
    assert_eq!(subagents.models.len(), 2);
    let byok = &subagents.models[0];
    assert_eq!(byok.slug, "byok-model");
    assert!(byok.advertised && byok.valid && !byok.blocked);
    assert_eq!(
        byok.legacy_aliases,
        vec![
            "BYOK Model".to_owned(),
            "byok-model".to_owned(),
            "fast-model".to_owned(),
            "gpt-5.3-codex".to_owned()
        ]
    );
    let plugin = &subagents.models[1];
    assert_eq!(plugin.slug, "plugin:aa:bb:cc");
    assert!(plugin.advertised && plugin.valid && !plugin.blocked);
    assert_eq!(
        plugin.legacy_aliases,
        vec![
            "Plugin Model".to_owned(),
            "plugin-upstream".to_owned(),
            "plugin:aa:bb:cc".to_owned()
        ]
    );
}

#[test]
fn omitted_subagent_model_inherits_the_full_parent_variant() {
    let mut model = config();
    model.context_options = vec!["200k".into(), "1m".into()];
    model.default_context = Some("200k".into());
    model.fast_model_id = "gpt-5.3-codex-fast".into();
    let parent = ModelSelection::Local {
        id: "byok-model".into(),
        parameters: SelectionParameters {
            context: Some("1m".into()),
            reasoning: Some("high".into()),
            fast: Some(true),
        },
    };
    let resolved = ResolvedModel::builtin(parent.clone(), &model);
    let metadata = RunMetadata {
        catalog: vec![CatalogModel {
            id: "byok-model".into(),
            display_name: "BYOK Model".into(),
            upstream_model_id: "gpt-5.3-codex".into(),
            aliases: Vec::new(),
            max_output_tokens: Some(4096),
            axis: model.variant_axis(),
            supports_fast: true,
        }],
        ..Default::default()
    };
    let ready = run_ready_with_metadata(&resolved, &metadata);
    let parent_name = ready
        .prompt_model_metadata
        .and_then(|metadata| metadata.subagent_model_config)
        .expect("subagent config")
        .parent_requested_model_name;
    assert_eq!(parent_name, "byok-model-1m-high-fast");

    // Cursor uses the parent's slug when Task omits `model`. A stale saved
    // preference alongside that slug must not change the inherited selection.
    let directory = crate::model::ModelDirectory::new(&[model], &[]).unwrap();
    let request = agent_pb::AgentRunRequest {
        requested_model: Some(agent_pb::RequestedModel {
            model_id: parent_name,
            parameters: vec![agent_pb::requested_model::ModelParameterValue {
                id: "fast".into(),
                value: "false".into(),
            }],
            ..Default::default()
        }),
        ..Default::default()
    };
    let child = crate::api::cursor::bidi::requested_selection(&directory, &request)
        .unwrap()
        .expect("inherited child model");
    assert_eq!(child.parameters(), parent.parameters());
}

#[test]
fn subagent_catalog_publishes_fast_variants_only_when_supported() {
    let resolved = ResolvedModel::builtin(selection(None), &config());
    let axis = ModelVariantAxis {
        context_options: vec!["200k".into(), "1m".into()],
        effort_options: vec!["low".into(), "high".into()],
        default_context: Some("200k".into()),
        default_effort: Some("low".into()),
    };
    for (supports_fast, expected_count) in [(false, 4), (true, 8)] {
        let metadata = RunMetadata {
            catalog: vec![CatalogModel {
                id: "byok-model".into(),
                display_name: "BYOK Model".into(),
                upstream_model_id: "gpt-5.3-codex".into(),
                aliases: Vec::new(),
                max_output_tokens: Some(4096),
                axis: axis.clone(),
                supports_fast,
            }],
            ..Default::default()
        };
        let ready = run_ready_with_metadata(&resolved, &metadata);
        let config = ready
            .prompt_model_metadata
            .and_then(|metadata| metadata.subagent_model_config)
            .expect("subagent config");
        assert_eq!(config.models.len(), expected_count);
        assert_eq!(
            config
                .models
                .iter()
                .any(|model| model.slug.ends_with("-fast")),
            supports_fast
        );
        for model in &config.models {
            if model.slug != "byok-model" {
                axis.parse_slug("byok-model", &model.slug)
                    .unwrap_or_else(|| panic!("variant slug must round-trip: {}", model.slug));
            }
        }
        let description = subagent_catalog_description(&resolved, &metadata);
        assert!(
            description.contains("BYOK Model (effort: high, context: 1m): `byok-model-1m-high`")
        );
        assert_eq!(description.contains("-fast"), supports_fast);
        assert_eq!(
            description.contains(
                "BYOK Model (effort: high, context: 1m, fast): `byok-model-1m-high-fast`"
            ),
            supports_fast
        );
    }
}

#[test]
fn plugin_resolution_uses_the_descriptor_spec_and_a_distinct_fingerprint() {
    let mut spec = ModelSpec::new("plugin:aa:bb:cc");
    spec.display_name = Some("Plugin Model".into());
    spec.max_output_tokens = Some(2048);
    let plugin = ResolvedModel::plugin(selection(None), spec.clone());
    assert_eq!(plugin.display_name(), "Plugin Model");
    assert_eq!(plugin.spec.max_output_tokens, Some(2048));
    let ready = run_ready(&plugin);
    assert!(ready.resolved_model.expect("model").built_in_model);
    let prompt = ready.prompt_model_metadata.expect("prompt metadata");
    assert_eq!(prompt.vendor, "openai");
    assert_eq!(prompt.prompt_version, "gpt5-codex");
    let builtin = ResolvedModel::builtin(selection(None), &config());
    assert_ne!(plugin.fingerprint, builtin.fingerprint);
    assert_ne!(
        plugin.fingerprint,
        ResolvedModel::plugin(selection(Some("high")), spec).fingerprint
    );
}

#[test]
fn unknown_reasoning_effort_is_published_unchanged() {
    // The run-ready metadata publishes the resolved effort verbatim; the
    // provider adapter rejects a value outside its enum before HTTP
    // (`provider::contract::*_effort_*`).
    let resolved = ResolvedModel::builtin(selection(Some("turbo")), &config());
    let ready = run_ready(&resolved);
    let prompt = ready.prompt_model_metadata.expect("prompt metadata");
    assert_eq!(prompt.reasoning_effort.as_deref(), Some("turbo"));
}

#[test]
fn unsupported_modes_are_rejected_before_run_ready() {
    for mode in ["project", "custom", "spec", "unknown", "chat", "triage"] {
        let error = validate_agent_mode(Some(mode)).unwrap_err();
        assert_eq!(
            error.to_string(),
            format!("protocol error: unsupported-agent-mode: {mode}")
        );
    }
    for mode in WIRE_AGENT_MODES {
        validate_agent_mode(Some(mode)).unwrap();
    }
    validate_agent_mode(Some("unspecified")).unwrap();
    validate_agent_mode(None).unwrap();
    validate_agent_mode(Some("")).unwrap();
}

#[tokio::test]
async fn rules_are_loaded_from_the_database_sibling_rules_directory() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("store.db");
    let store = crate::store::Store::connect(&format!("sqlite://{}", database.display()))
        .await
        .unwrap();
    let rules_root = directory.path().join("rules");
    let rule_store = crate::cursor::services::knowledge::RuleStore::open(rules_root).unwrap();
    rule_store
        .insert_new(&crate::cursor::services::knowledge::RuleRecord {
            id: "local-one".into(),
            knowledge: "prefer tests".into(),
            title: "Testing".into(),
            created_at: "1".into(),
            is_generated: false,
            git_origin: String::new(),
        })
        .unwrap();
    let rules = load_rules(&store);
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].content, "prefer tests");
    assert_eq!(rules[0].full_path, "rules/local-one.md");
    assert_eq!(rules[0].source, agent_pb::CursorRuleSource::User as i32);
    assert!(matches!(
        rules[0]
            .r#type
            .as_ref()
            .and_then(|kind| kind.r#type.as_ref()),
        Some(agent_pb::cursor_rule_type::Type::Global(_))
    ));
    assert!(rules[0].git_remote_origin.is_none());
    assert!(rules[0].environments.is_empty());
    assert!(rules[0].disabled_environments.is_empty());
    assert!(rules[0].plugin.is_none());
    assert!(rules[0].marketplace.is_none());

    let empty = tempfile::tempdir().unwrap();
    let store = crate::store::Store::connect(&format!(
        "sqlite://{}",
        empty.path().join("store.db").display()
    ))
    .await
    .unwrap();
    assert!(load_rules(&store).is_empty());
}

#[test]
fn resolved_model_keeps_the_configured_display_name_and_defaults() {
    let resolved = ResolvedModel::builtin(selection(None), &config());
    assert_eq!(resolved.display_name(), "BYOK Model");
    assert_eq!(resolved.spec.model_id, "byok-model");
    assert_eq!(resolved.spec.max_output_tokens, Some(4096));
    assert_eq!(resolved.selection.id(), "byok-model");
    assert_eq!(
        fingerprint(&selection(None), Some(&config())),
        fingerprint(&selection(None), Some(&config()))
    );
    assert_eq!(fingerprint(&selection(None), Some(&config())).len(), 64);
    assert_ne!(
        fingerprint(&selection(None), Some(&config())),
        fingerprint(&selection(Some("high")), Some(&config()))
    );
}
