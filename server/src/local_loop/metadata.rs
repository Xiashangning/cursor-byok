//! BYOK inference metadata and the per-turn resolved model.
//!
//! The extracted runtime receives provider-aware metadata derived from the
//! resolved model configuration; OpenAI/Codex remains the default local family.
//! The six agent modes, AskQuestion configuration, subagent catalog, and
//! `data_dir/rules` projection live here; nothing in this module invents a
//! provider request or a second prompt producer.

use std::collections::BTreeSet;

use sha2::{Digest, Sha256};

use crate::{
    cursor::{
        protocol::proto::{agent::v1 as agent_pb, inference::aiserver::v1 as inference_pb},
        services::knowledge::RuleStore,
    },
    model::{
        ConfiguredModel, ModelConfig, ModelSelection, ModelSpec, ModelVariantParts, ProviderType,
        SelectionParameters,
    },
    provider::CatalogModel,
    store::Store,
    Error, Result,
};

const VENDOR: &str = "openai";
const PROMPT_VERSION: &str = "gpt5-codex";

/// Mode ids advertised in `agent_mode_configs`. The daemon maps `chat` to Ask;
/// `ask` is only the `run_request.agent_mode` string, never a mode id.
pub const AGENT_MODES: [&str; 5] = ["agent", "chat", "plan", "debug", "multitask"];

/// Values the daemon sends in `run_request.agent_mode` for local-loop turns.
/// `triage` is not a local-loop mode, and `chat` is a mode id rather than a
/// wire mode name.
pub const WIRE_AGENT_MODES: [&str; 5] = ["agent", "ask", "plan", "debug", "multitask"];

/// Runtime metadata for one run-ready payload.
#[derive(Clone, Debug, Default)]
pub struct RunMetadata {
    pub rules: Vec<agent_pb::CursorRule>,
    pub catalog: Vec<CatalogModel>,
    pub subagent_model_overrides: Vec<inference_pb::RunInferenceResolvedSubagentModelOverride>,
}

/// Resolves the canonical model id and the effective provider spec for a turn.
pub struct ResolvedModel {
    pub selection: ModelSelection,
    pub spec: ModelSpec,
    pub provider_type: ProviderType,
    pub fingerprint: String,
}

impl ResolvedModel {
    /// Built-in model resolution. Configuration defaults, the selected variant,
    /// and the display name are applied before the fingerprint is computed.
    pub fn builtin(selection: ModelSelection, config: &ModelConfig) -> Self {
        let mut spec = ModelSpec::new(selection.id());
        selection.parameters().apply_to(&mut spec);
        config.configure(&mut spec);
        spec.max_output_tokens = config.max_output_tokens();
        let fingerprint = fingerprint(&selection, Some(config));
        Self {
            selection,
            spec,
            provider_type: config.provider_type(),
            fingerprint,
        }
    }

    /// Plugin model resolution. The plugin descriptor owns the provider spec;
    /// there is no `model_configs` row to read.
    pub fn plugin(selection: ModelSelection, mut spec: ModelSpec) -> Self {
        selection.parameters().apply_to(&mut spec);
        let fingerprint = plugin_fingerprint(&selection, &spec);
        Self {
            selection,
            spec,
            provider_type: ProviderType::Plugin,
            fingerprint,
        }
    }

    /// Serialization boundary for canonical configured-model facts. Built-in
    /// and plugin fingerprint preimages intentionally remain distinct.
    pub fn from_configured(selection: ModelSelection, configured: &ConfiguredModel) -> Self {
        match configured {
            ConfiguredModel::Builtin(config) => Self::builtin(selection, config),
            ConfiguredModel::Plugin(descriptor) => {
                let mut spec = ModelSpec::new(selection.id());
                spec.display_name = Some(descriptor.display_name.clone());
                spec.max_output_tokens = descriptor.max_output_tokens;
                Self::plugin(selection, spec)
            }
        }
    }

    /// Compatibility constructor for tests and callers that already hold a
    /// built-in configuration. `None` produces a spec with defaults only.
    pub fn new(selection: ModelSelection, config: Option<&ModelConfig>) -> Self {
        match config {
            Some(config) => Self::builtin(selection, config),
            None => {
                let mut spec = ModelSpec::new(selection.id());
                selection.parameters().apply_to(&mut spec);
                let fingerprint = fingerprint(&selection, None);
                Self {
                    selection,
                    spec,
                    provider_type: ProviderType::OpenAiResponses,
                    fingerprint,
                }
            }
        }
    }

    pub fn display_name(&self) -> &str {
        self.spec
            .display_name
            .as_deref()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| self.selection.id())
    }
}

/// SHA-256 over the resolved selection plus the configured provider content.
/// The saved API key is secret material and is not part of the identity.
pub fn fingerprint(selection: &ModelSelection, config: Option<&ModelConfig>) -> String {
    let model = config.map(|config| {
        serde_json::json!({
            "hash": config.model_hash,
            "model_type": config.model_type,
            "base_url": config.base_url,
            "use_full_url": config.use_full_url,
            "model_id": config.model_id,
            "fast_model_id": config.fast_model_id,
            "default_context": config.default_context,
            "default_effort": config.default_effort,
            "effort_options": config.effort_options,
            "context_options": config.context_options,
            "openai_endpoint": config.openai_endpoint,
            "openai_extra_params_enabled": config.openai_extra_params_enabled,
            "openai_extra_params": config.openai_extra_params,
            "custom_headers_enabled": config.custom_headers_enabled,
            "thinking_budget_tokens": config.thinking_budget_tokens,
            "context_window_tokens": config.context_window_tokens,
            "max_completion_tokens": config.max_completion_tokens,
            "anthropic_max_tokens": config.anthropic_max_tokens,
        })
    });
    let bytes = serde_json::to_vec(&serde_json::json!({
        "selection": selection,
        "config": model,
    }))
    .expect("model fingerprint payload serializes");
    hex::encode(Sha256::digest(bytes))
}

/// Plugin identity has no `ModelConfig`; the descriptor-derived spec is the
/// complete provider-visible input, so it is the fingerprint preimage.
fn plugin_fingerprint(selection: &ModelSelection, spec: &ModelSpec) -> String {
    let bytes = serde_json::to_vec(&serde_json::json!({
        "selection": selection,
        "plugin": spec,
    }))
    .expect("plugin fingerprint payload serializes");
    hex::encode(Sha256::digest(bytes))
}

/// Decodes the 64-hex fingerprint into the 32 bytes carried on the wire.
pub fn fingerprint_bytes(fingerprint: &str) -> Vec<u8> {
    hex::decode(fingerprint).unwrap_or_default()
}

/// Validates an optional wire agent mode. Absence means the runtime default
/// (`agent`); any name outside the six supported rows is an explicit
/// `unsupported-agent-mode`, never a guessed replacement.
pub fn validate_agent_mode(mode: Option<&str>) -> Result<()> {
    let Some(mode) = mode.filter(|mode| !mode.is_empty()) else {
        return Ok(());
    };
    if mode == "unspecified" || WIRE_AGENT_MODES.contains(&mode) {
        Ok(())
    } else {
        Err(Error::Protocol(format!("unsupported-agent-mode: {mode}")))
    }
}

/// Reads the local rule store next to the SQLite database. Rules are optional
/// prompt context: a missing store yields none; an unreadable store is logged
/// and does not fail the model call.
pub fn load_rules(store: &Store) -> Vec<agent_pb::CursorRule> {
    let options = store.pool().connect_options();
    let Some(parent) = options.get_filename().parent() else {
        return Vec::new();
    };
    if !parent.is_absolute() {
        return Vec::new();
    }
    let root = parent.join("rules");
    if !root.is_dir() {
        return Vec::new();
    }
    let records = match RuleStore::open(root) {
        Ok(store) => store.list(),
        Err(error) => {
            tracing::warn!(%error, "cannot read local rules for run_ready; continuing without them");
            return Vec::new();
        }
    };
    match records {
        Ok(records) => records
            .into_iter()
            .map(|record| agent_pb::CursorRule {
                full_path: format!("rules/{}.md", record.id),
                content: record.knowledge,
                r#type: Some(agent_pb::CursorRuleType {
                    r#type: Some(agent_pb::cursor_rule_type::Type::Global(
                        agent_pb::CursorRuleTypeGlobal {},
                    )),
                }),
                source: agent_pb::CursorRuleSource::User as i32,
                git_remote_origin: (!record.git_origin.trim().is_empty())
                    .then_some(record.git_origin),
                ..Default::default()
            })
            .collect(),
        Err(error) => {
            tracing::warn!(%error, "cannot list local rules for run_ready; continuing without them");
            Vec::new()
        }
    }
}

/// Builds the `RunInferenceRunReady` payload for this turn.
pub fn run_ready(resolved: &ResolvedModel) -> inference_pb::RunInferenceRunReady {
    run_ready_with_metadata(resolved, &RunMetadata::default())
}

/// Builds the `RunInferenceRunReady` payload with rules and the subagent catalog.
pub fn run_ready_with_metadata(
    resolved: &ResolvedModel,
    metadata: &RunMetadata,
) -> inference_pb::RunInferenceRunReady {
    let requested = requested_model(resolved);
    inference_pb::RunInferenceRunReady {
        resolved_model: Some(requested.clone()),
        supports_self_summary: true,
        // A local model is not routed; publishing a display name here would
        // make the daemon write a bogus routedModel label into the turn.
        routed_model_display_name: None,
        prompt_model_metadata: Some(prompt_model_metadata(resolved, &requested, metadata)),
        summarization: Some(inference_pb::RunInferenceSummarizationConfig {
            model: Some(requested),
            is_fallback_to_main_model: true,
            max_prompt_chars: 0,
            background: Some(inference_pb::RunInferenceBackgroundSummarizationConfig {
                // "Unused" percentages: start at 20% headroom (80% used),
                // persist at 25% headroom (75% used) once triggered.
                unused_percent_tokens_threshold_to_start: Some(0.20),
                unused_percent_tokens_threshold_to_persist: Some(0.25),
                require_trigger_threshold_for_mid_loop_persist: true,
                discard_on_error: true,
                ..Default::default()
            }),
        }),
        non_file_rules: metadata.rules.clone(),
        accepts_client_heartbeat: true,
        accepts_agent_events: false,
        agent_run_request_log_requested: false,
        kv_blob_telemetry_enabled: false,
        accepts_aborted_finish: true,
        metric_labels: Default::default(),
        accepts_subagent_model_resolution: false,
        accepts_tool_call_events: true,
        accepts_client_first_call_timings: false,
        config_fingerprint: fingerprint_bytes(&resolved.fingerprint),
        // The daemon's delta encoder sends tail-only requests; the local
        // engine consumes a full message history on every invoke.
        accepts_delta_invocations: false,
        request_compression: None,
        thinking_notes: None,
        self_summary_flavor: Some("openai-compact".into()),
        self_summary_include_transcript: false,
    }
}

fn requested_model(resolved: &ResolvedModel) -> inference_pb::InferenceRequestedModel {
    inference_pb::InferenceRequestedModel {
        model_id: resolved.selection.id().to_owned(),
        max_mode: false,
        parameters: selection_parameters(resolved.selection.parameters()),
        // Published models are always served by this process. The daemon only
        // echoes the field, so reporting true for plugin descriptors as well
        // keeps the run-ready identity uniform.
        built_in_model: true,
    }
}

fn selection_parameters(
    parameters: &SelectionParameters,
) -> Vec<inference_pb::InferenceModelParameterValue> {
    let mut values = Vec::new();
    if let Some(context) = &parameters.context {
        values.push(inference_pb::InferenceModelParameterValue {
            id: "context".into(),
            value: context.clone(),
        });
    }
    if let Some(reasoning) = &parameters.reasoning {
        values.push(inference_pb::InferenceModelParameterValue {
            id: "reasoning".into(),
            value: reasoning.clone(),
        });
    }
    if let Some(fast) = parameters.fast {
        values.push(inference_pb::InferenceModelParameterValue {
            id: "fast".into(),
            value: fast.to_string(),
        });
    }
    values
}

fn prompt_model_metadata(
    resolved: &ResolvedModel,
    requested: &inference_pb::InferenceRequestedModel,
    metadata: &RunMetadata,
) -> inference_pb::RunInferencePromptModelMetadata {
    // The daemon treats the wire map as all-or-nothing (`??` rather than a
    // per-key merge). Every desired value outside the daemon's built-in
    // defaults must therefore be present here explicitly.
    let feature_flags: std::collections::HashMap<String, inference_pb::RunInferenceFlagValue> = [
        ("useClientSideSubagent", bool_flag(true)),
        ("subagentSupportInterrupt", bool_flag(true)),
        ("enableEmptyResponseRetry", bool_flag(true)),
        ("enableAgentStoreConflictNotices", bool_flag(true)),
        ("longRunningJobs", bool_flag(true)),
        ("enableAwaitForSubagents", bool_flag(true)),
        ("enableBoundedSubagentAwait", bool_flag(true)),
        ("enableDebugSubagent", bool_flag(true)),
        ("enableExploreSubagent", bool_flag(true)),
        ("closeStdin", bool_flag(true)),
        ("enableGrepBroadGlobGuard", bool_flag(true)),
        ("enableReadToolNegativeOffset", bool_flag(true)),
        ("enableSandboxSharedBuildCache", bool_flag(true)),
        ("nalLoopDetection", bool_flag(true)),
        ("enableBackgroundTaskProgress", bool_flag(true)),
        ("disableBackgroundTaskFollowUp", bool_flag(false)),
        ("outputNotificationLimit", number_flag(100.0)),
        ("enableAgentChatLinks", bool_flag(true)),
        ("collectModelUxStats", bool_flag(false)),
        ("enableHookAdditionalContext", bool_flag(true)),
        ("localAgentMarkdownImages", bool_flag(true)),
        ("compactShellDescription", bool_flag(true)),
        ("enableMultitaskMode", bool_flag(true)),
        ("enableReadonlyShell", bool_flag(true)),
        ("stripCredentialedUrls", bool_flag(true)),
        ("protectLoopSkillDescription", bool_flag(true)),
        ("enableTrackedGitRepoState", bool_flag(true)),
        ("enhancedBranchChangeReminder", bool_flag(true)),
        ("planModePromptCitation", bool_flag(true)),
        ("prCreationForgeGuidance", bool_flag(true)),
        ("enableSetActiveBranch", bool_flag(true)),
        ("enablePromptMessageReadCache", bool_flag(true)),
        (
            "enableReadFileExplicitOffsetLimitDescription",
            bool_flag(true),
        ),
        ("dynamicToolProfile", string_flag("all-static")),
        ("enableGoalTools", bool_flag(true)),
        ("enableMCPFileSystem", bool_flag(true)),
        ("mcpSteerReleaseReadOnlyTools", bool_flag(true)),
        ("connectorCatalogDriftUpdate", bool_flag(true)),
        ("enableBrowserSubagent", bool_flag(true)),
        ("enableBrowserSubagentGating", bool_flag(true)),
        ("enableShellSubagent", bool_flag(true)),
        ("enableNestedSubagents", bool_flag(true)),
        ("enableSubagentTaskDepthLimit", bool_flag(true)),
        ("allowResumeSelfFork", bool_flag(true)),
        ("enableWatchVideoInIdeSubagent", bool_flag(false)),
        ("enableGrindSwarmSubagent", bool_flag(false)),
        ("enableBugbotSubagent", bool_flag(true)),
        ("enableSecurityReviewSubagent", bool_flag(true)),
        ("enableProactiveBugbotReviewSubagent", bool_flag(true)),
        (
            "enableReviewAgentNaturalLanguageDescription",
            bool_flag(true),
        ),
        ("enableCiInvestigatorSubagent", bool_flag(true)),
        ("enablePastConversationExplorerSubagent", bool_flag(true)),
        ("enableExploreParentModelInheritance", bool_flag(false)),
        ("updateCurrentStepOnAllSubagents", bool_flag(true)),
        ("agentStorePathsAdvertisedInPrompt", bool_flag(true)),
        ("metaAgentNotes", bool_flag(true)),
        ("useNewPlanModePrompts", bool_flag(true)),
        ("enableAffirmativePlanLanguage", bool_flag(true)),
        ("userMessageTimestamps", bool_flag(true)),
        ("agentPreviewCard", bool_flag(true)),
        ("deferUserInfoCatalogRerender", bool_flag(true)),
        ("rerenderUserInfoOnSummarization", bool_flag(true)),
        ("promptContextUsageTree", bool_flag(true)),
        ("inlineSubagentStateSummaries", bool_flag(true)),
        ("enableCoAuthoredByTrailer", bool_flag(false)),
        ("dropCustomPromptContext", bool_flag(false)),
        ("disableTerminalOutputUiStreaming", bool_flag(false)),
        ("aliasSkillCatalogPathPrefixes", bool_flag(false)),
        ("enableAntiAskQuestionSysReminder", bool_flag(false)),
        ("enableAntiAskQuestionToolDescription", bool_flag(false)),
        ("enableAntiAskQuestionUserRule", bool_flag(false)),
        ("boostSemanticSearch", bool_flag(false)),
        ("rerenderUserInfoOnRequestContextRecovery", bool_flag(false)),
        ("rerenderUserInfoOnTeamRulesChange", bool_flag(false)),
        ("chunkedStepWrites", bool_flag(false)),
        ("overlapPreTurnStateSnapshot", bool_flag(false)),
        ("skipPreTurnStateSnapshot", bool_flag(false)),
        ("deferSubagentStateRefLoads", bool_flag(false)),
        ("serializeSubagentStatesAsBlobRefs", bool_flag(false)),
        ("dynamicToolsDirectToolRecovery", bool_flag(false)),
        ("omitEditBeforeAfterFileStates", bool_flag(false)),
        ("omitEditDiffString", bool_flag(false)),
        ("emptyResponseRetryKeepsStoppedStep", bool_flag(false)),
        ("endTurnAfterSendMessageOnlyStep", bool_flag(false)),
        ("compactionSkipsSimulatedUserTurns", bool_flag(false)),
        ("agentFastFingerprintHash", bool_flag(false)),
        ("agentFastFingerprintHashDualVerify", bool_flag(false)),
        ("agentReplaceGraymatter", bool_flag(false)),
        ("replaceRe2js", bool_flag(false)),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_owned(), value))
    .collect();
    let is_openai = matches!(
        resolved.provider_type,
        ProviderType::OpenAiChat | ProviderType::OpenAiResponses
    );
    let model_id = resolved.spec.model_id.to_ascii_lowercase();
    let is_codex_family = is_openai
        && (model_id == "byok-model" || model_id.contains("gpt") || model_id.contains("codex"));
    let is_gpt5_family = is_codex_family
        && (model_id == "byok-model"
            || model_id.contains("gpt-5")
            || model_id.contains("gpt5")
            || model_id.contains("codex"));
    let is_gpt56 = is_gpt5_family
        && (model_id == "byok-model"
            || model_id.contains("gpt-5.6")
            || model_id.contains("gpt56")
            || model_id.contains("codex"));
    let (vendor, prompt_version) = match resolved.provider_type {
        ProviderType::Anthropic => ("anthropic", "claude"),
        ProviderType::Plugin | ProviderType::OpenAiChat | ProviderType::OpenAiResponses => {
            (VENDOR, PROMPT_VERSION)
        }
    };
    inference_pb::RunInferencePromptModelMetadata {
        vendor: vendor.into(),
        prompt_version: prompt_version.into(),
        is_codex_family,
        is_gpt56,
        is_gpt5_family,
        reasoning_effort: resolved.spec.reasoning.effort.clone(),
        self_identity_name: resolved.display_name().to_owned(),
        agent_token_limit: resolved
            .spec
            .context_window_tokens
            .and_then(|tokens| i32::try_from(tokens).ok())
            .filter(|tokens| *tokens > 0),
        feature_flags,
        agent_mode_configs: agent_mode_configs(),
        ask_question_config: Some(inference_pb::RunInferenceAskQuestionConfig {
            tool_name: "AskQuestion".into(),
            auto_reject_first: false,
        }),
        supports_assistant_message_prefill: false,
        enable_line_numbers: true,
        use_new_plan_mode_prompts: Some(true),
        loop_nudge: Some(inference_pb::RunInferenceLoopNudgeConfig {
            min_repetitions: 3,
            min_message_length: 10,
            inject_reminder: true,
        }),
        progress_reminder_threshold: Some(10),
        post_tool_reminders: vec![inference_pb::RunInferencePostToolReminder {
            id: "laziness-prevention".into(),
            interval_tool_calls: Some(15),
        }],
        subagent_model_config: Some(subagent_model_config(resolved, requested, metadata)),
        ..Default::default()
    }
}

fn bool_flag(value: bool) -> inference_pb::RunInferenceFlagValue {
    inference_pb::RunInferenceFlagValue {
        value: Some(inference_pb::run_inference_flag_value::Value::BoolValue(
            value,
        )),
    }
}

fn number_flag(value: f64) -> inference_pb::RunInferenceFlagValue {
    inference_pb::RunInferenceFlagValue {
        value: Some(inference_pb::run_inference_flag_value::Value::NumberValue(
            value,
        )),
    }
}

fn string_flag(value: &str) -> inference_pb::RunInferenceFlagValue {
    inference_pb::RunInferenceFlagValue {
        value: Some(inference_pb::run_inference_flag_value::Value::StringValue(
            value.to_owned(),
        )),
    }
}

fn agent_mode_configs() -> Vec<inference_pb::RunInferenceAgentModeConfig> {
    AGENT_MODES
        .iter()
        .map(|mode| {
            let mode_id: &str = mode;
            inference_pb::RunInferenceAgentModeConfig {
                mode_id: mode_id.to_owned(),
                enable_ask_question_tool: true,
                switch_mode_tool_config: Some(inference_pb::RunInferenceSwitchModeToolConfig {
                    // Every mode can switch to every other local-loop mode
                    // except itself and Ask. The daemon filters targets again
                    // and drops multitask for root project conversations.
                    target_modes: AGENT_MODES
                        .iter()
                        .copied()
                        .filter(|target| *target != mode_id && *target != "chat")
                        .map(str::to_owned)
                        .collect(),
                }),
            }
        })
        .collect()
}

struct AdvertisedModel {
    policy: inference_pb::RunInferenceSubagentModelPolicy,
    label: String,
}

fn policy(slug: String, aliases: Vec<String>) -> inference_pb::RunInferenceSubagentModelPolicy {
    inference_pb::RunInferenceSubagentModelPolicy {
        slug,
        advertised: true,
        valid: true,
        blocked: false,
        requires_max_mode: false,
        representative_cost_dollars: 0.0,
        legacy_aliases: aliases,
    }
}

fn variant_label(display_name: &str, parts: Option<&ModelVariantParts>, default: bool) -> String {
    let Some(parts) = parts else {
        return format!("{display_name} (provider defaults)");
    };
    let default = if default {
        ", default configuration"
    } else {
        ""
    };
    format!(
        "{display_name} (effort: {}, context: {}{}{default})",
        parts.effort.as_deref().unwrap_or("default"),
        parts.context,
        if parts.fast { ", fast" } else { "" }
    )
}

fn advertised_models(resolved: &ResolvedModel, metadata: &RunMetadata) -> Vec<AdvertisedModel> {
    let mut models = Vec::new();
    for entry in &metadata.catalog {
        let axis = &entry.axis;
        let defaults = axis.default_parts();
        let aliases = std::iter::once(&entry.id)
            .chain(entry.aliases.iter())
            .chain(std::iter::once(&entry.display_name))
            .chain(std::iter::once(&entry.upstream_model_id))
            .filter(|alias| !alias.trim().is_empty())
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let Some(defaults) = defaults else {
            models.push(AdvertisedModel {
                policy: policy(entry.id.clone(), aliases),
                label: variant_label(&entry.display_name, None, false),
            });
            continue;
        };
        let efforts: Vec<Option<&String>> = if axis.effort_options.is_empty() {
            vec![None]
        } else {
            axis.effort_options.iter().map(Some).collect()
        };
        let fast_axis: &[bool] = if entry.supports_fast {
            &[false, true]
        } else {
            &[false]
        };
        for context in &axis.context_options {
            for effort in &efforts {
                for fast in fast_axis.iter().copied() {
                    let parts = ModelVariantParts {
                        context: context.clone(),
                        effort: effort.map(|value| (*value).clone()),
                        fast,
                    };
                    let default = defaults == parts;
                    models.push(AdvertisedModel {
                        policy: policy(
                            axis.bake_slug(&entry.id, &parts),
                            if default { aliases.clone() } else { Vec::new() },
                        ),
                        label: variant_label(&entry.display_name, Some(&parts), default),
                    });
                }
            }
        }
    }
    if !metadata
        .catalog
        .iter()
        .any(|entry| entry.id == resolved.selection.id())
    {
        let parts = resolved
            .selection
            .parameters()
            .context
            .as_ref()
            .map(|context| ModelVariantParts {
                context: context.clone(),
                effort: resolved.selection.parameters().reasoning.clone(),
                fast: resolved.selection.parameters().fast == Some(true),
            });
        models.push(AdvertisedModel {
            policy: policy(resolved.selection.id().to_owned(), Vec::new()),
            label: variant_label(resolved.display_name(), parts.as_ref(), false),
        });
    }
    models
}

/// The daemon renders this explicit description instead of a bare slug list.
/// Slugs and their labels come from the same variant axis used by dispatch.
pub fn subagent_catalog_description(resolved: &ResolvedModel, metadata: &RunMetadata) -> String {
    let rows = advertised_models(resolved, metadata)
        .into_iter()
        .map(|model| format!("- {}: `{}`", model.label, model.policy.slug))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "Available model variants. When explicitly selecting a subagent model, use one exact slug from this list; omit it to inherit the parent model. Each slug encodes the indicated effort and context.\n{rows}\nDo not substitute a display name or upstream model ID for a listed slug."
    )
}

fn parent_requested_model_name(
    resolved: &ResolvedModel,
    requested: &inference_pb::InferenceRequestedModel,
    metadata: &RunMetadata,
) -> String {
    let parameters = resolved.selection.parameters();
    let slug = metadata
        .catalog
        .iter()
        .find(|entry| entry.id == resolved.selection.id())
        .and_then(|entry| {
            let parts = ModelVariantParts {
                context: parameters.context.clone()?,
                effort: parameters.reasoning.clone(),
                fast: parameters.fast == Some(true),
            };
            let slug = entry.axis.bake_slug(&entry.id, &parts);
            (entry.axis.parse_slug(&entry.id, &slug).as_ref() == Some(&parts)).then_some(slug)
        });
    // Managed local execution does not populate parentModelParameters. Preserve
    // the base identity only when no lossless variant slug can be constructed.
    slug.unwrap_or_else(|| requested.model_id.clone())
}

fn subagent_model_config(
    resolved: &ResolvedModel,
    requested: &inference_pb::InferenceRequestedModel,
    metadata: &RunMetadata,
) -> inference_pb::RunInferenceSubagentModelConfig {
    let models = advertised_models(resolved, metadata)
        .into_iter()
        .map(|model| model.policy)
        .collect();
    inference_pb::RunInferenceSubagentModelConfig {
        force_policy: "none".into(),
        force_model_id: None,
        parent_max_mode: false,
        models,
        overrides: metadata.subagent_model_overrides.clone(),
        task_tool_omitted: false,
        parent_requested_model_name: parent_requested_model_name(resolved, requested, metadata),
    }
}

#[cfg(test)]
#[path = "../tests/unit/local_loop/metadata.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/unit/model/metadata_run_ready.rs"]
mod run_ready_tests;
