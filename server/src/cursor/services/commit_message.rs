//! Generates Git commit messages for Cursor's SCM action.
//!
//! Cursor sends `aiserver.v1.AiService/WriteGitCommitMessage` with the staged
//! diffs. `CommitSettings.mode` is the only destination selector:
//! `direct` forwards the original RPC to the Cursor upstream, and `custom`
//! answers locally through an explicitly selected configured model (truncated
//! diffs + previous commits form the user message, the customizable commit
//! prompt is the system prompt, and the raw completion is cleaned before being
//! returned). A `custom` model may be built-in or provided by a plugin; both
//! resolve through the same model directory and execute through the same
//! provider router. TAB settings never participate in this decision.
use std::{sync::Arc, time::Duration};

use axum::{
    body::{to_bytes, Body},
    extract::{Extension, State},
    http::{header, HeaderValue, Request, Response, StatusCode},
};
use futures_util::StreamExt;
use prost::Message;
use tokio_util::sync::CancellationToken;

use crate::{
    api::cursor::proxy::{self, CursorProxy},
    cursor::{
        protocol::{connect, proto::localmock::aiserver::v1 as ai},
        transport::TransportRegistry,
    },
    model::{
        ContentPart, ModelInvocation, ModelRequest, ModelSpec, ProjectedContent, ProjectedMessage,
        PromptSpec, Role,
    },
    provider::{ModelEvent, Provider},
    store::{CommitMode, CommitSettings},
    Error, Result,
};

const DIFF_TOTAL_LIMIT: usize = 40_000;
const DIFF_SINGLE_LIMIT: usize = 16_000;
const PREVIOUS_COMMIT_LIMIT: usize = 12;
const PREVIOUS_COMMIT_SINGLE_LIMIT: usize = 1_000;
const PREVIOUS_COMMIT_TOTAL_LIMIT: usize = 4_000;
// Upper bound for the complete serialized JSON, in UTF-8 bytes.
const EXPLICIT_CONTEXT_LIMIT: usize = 20_000;
const GENERATION_TIMEOUT: Duration = Duration::from_secs(180);
const COMMIT_REQUEST_LIMIT: usize = 16 * 1024 * 1024;

pub async fn write_git_commit_message(
    State(registry): State<TransportRegistry>,
    Extension(upstream): Extension<CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let settings = registry.store().commit_settings().await?;
    match settings.mode {
        CommitMode::Direct => proxy::forward(Extension(upstream), request).await,
        CommitMode::Custom => generate_local(&registry, request, settings).await,
    }
}

async fn generate_local(
    registry: &TransportRegistry,
    request: Request<Body>,
    settings: CommitSettings,
) -> Result<Response<Body>> {
    let (parts, body) = request.into_parts();
    let connect_timeout_ms = connect::parse_timeout_ms(&parts.headers)?;
    tracing::info!(?connect_timeout_ms, "write git commit message received");
    let body = to_bytes(body, COMMIT_REQUEST_LIMIT)
        .await
        .map_err(|error| Error::Protocol(format!("cannot read request body: {error}")))?;
    let request: ai::WriteGitCommitMessageRequest = connect::decode_unary(&body)?;
    let diffs = truncate_diffs(&request.diffs, DIFF_TOTAL_LIMIT, DIFF_SINGLE_LIMIT);
    if diffs.is_empty() {
        return Err(Error::Protocol("diffs are required".into()));
    }
    let model_id = settings.model_id.trim();
    let selection = ensure_configured_model(registry, model_id).await?;
    let mut settings = settings;
    settings.model_id = selection.id().to_owned();
    let parameters = selection.parameters();
    if settings.parameters.context.is_none() {
        settings.parameters.context = parameters.context.clone();
    }
    if settings.parameters.reasoning.is_none() {
        settings.parameters.reasoning = parameters.reasoning.clone();
    }
    if settings.parameters.fast.is_none() {
        settings.parameters.fast = parameters.fast;
    }
    let invocation = build_invocation(
        &settings,
        &settings.model_id,
        build_user_content(&request, &diffs),
    );
    let provider = registry.provider();
    let generated = generate(
        provider,
        invocation,
        connect_timeout_ms.map(Duration::from_millis),
    )
    .await?;
    let commit_message = clean_generated_commit_message(&generated);
    if commit_message.is_empty() {
        return Err(Error::Provider("generated commit message is empty".into()));
    }
    let payload = ai::WriteGitCommitMessageResponse { commit_message }.encode_to_vec();
    let mut response = Response::new(Body::from(payload));
    *response.status_mut() = StatusCode::OK;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/proto"),
    );
    Ok(response)
}

/// Resolves the `custom` destination through the same directory the provider
/// router uses: built-in configurations plus the plugin models that are
/// currently configured and enabled. `PluginRegistry::configured_models()`
/// already drops unconfigured providers, disabled accounts and explicitly
/// disabled models; a plugin descriptor's own `enabled` flag is always true and
/// is never consulted as an availability signal.
///
/// The check is repeated at request time so a selection that became disabled or
/// was deleted after it was saved fails closed instead of silently routing
/// somewhere else.
async fn ensure_configured_model(
    registry: &TransportRegistry,
    model_id: &str,
) -> Result<crate::model::ModelSelection> {
    let models = registry.store().models().await?;
    let plugin_models = match registry.plugins() {
        Some(plugins) => plugins.configured_models().await?,
        None => Vec::new(),
    };
    let directory = crate::model::ModelDirectory::new(&models, &plugin_models)?;
    crate::store::resolve_commit_model(&directory, model_id)
}

fn build_invocation(
    settings: &CommitSettings,
    model_id: &str,
    user_content: String,
) -> ModelInvocation {
    let call_id = uuid::Uuid::new_v4().to_string();
    let invocation_id = uuid::Uuid::new_v4().to_string();
    let conversation_id = uuid::Uuid::new_v4().to_string();
    let mut model = ModelSpec::new(model_id);
    // Let the provider apply its configured output limit; Commit must not
    // replace a smaller model budget with its own fixed token count.
    settings.parameters.apply_to(&mut model);
    ModelInvocation {
        call_id: call_id.clone(),
        invocation_id,
        conversation_id,
        provider_call_index: 0,
        request: ModelRequest {
            prompt: PromptSpec {
                instructions: settings.effective_prompt().to_owned(),
                tools: Vec::new(),
            },
            model,
            history: vec![ProjectedMessage {
                message_id: "commit-message".into(),
                role: Role::User,
                content: ProjectedContent::Parts(vec![ContentPart::Text { text: user_content }]),
            }],
        },
    }
}

async fn generate(
    provider: Arc<dyn Provider>,
    invocation: ModelInvocation,
    client_timeout: Option<Duration>,
) -> Result<String> {
    if client_timeout.is_some_and(|timeout| timeout.is_zero()) {
        return Err(Error::Protocol(
            "connect-timeout-ms must be positive".into(),
        ));
    }
    let timeout = client_timeout
        .map(|timeout| timeout - (timeout / 10).min(Duration::from_millis(700)))
        .unwrap_or(GENERATION_TIMEOUT)
        .min(GENERATION_TIMEOUT);
    let cancellation = CancellationToken::new();
    let _cancel_on_drop = cancellation.clone().drop_guard();
    let stream = provider.stream(invocation, cancellation);
    tokio::time::timeout(timeout, async {
        futures_util::pin_mut!(stream);
        let mut accumulated = String::new();
        while let Some(event) = stream.next().await {
            match event? {
                ModelEvent::TextDelta(delta) => accumulated.push_str(&delta),
                ModelEvent::ToolCallStart { .. }
                | ModelEvent::ToolCallArgumentsDelta { .. }
                | ModelEvent::ToolCallEnd { .. } => {
                    return Err(Error::Provider(
                        "commit message generation must not invoke tools".into(),
                    ));
                }
                ModelEvent::Done(crate::provider::FinishReason::Stop) => {
                    if accumulated.trim().is_empty() {
                        return Err(Error::Provider("generated commit message is empty".into()));
                    }
                    return Ok(accumulated);
                }
                ModelEvent::Done(reason) => {
                    return Err(Error::Provider(format!(
                        "commit message generation ended without a complete response: {reason:?}"
                    )));
                }
                _ => {}
            }
        }
        Err(Error::Provider(
            "provider stream ended without Done during commit message generation".into(),
        ))
    })
    .await
    .map_err(|_| Error::Provider("commit message generation timed out".into()))?
}

fn build_user_content(request: &ai::WriteGitCommitMessageRequest, diffs: &[String]) -> String {
    let mut sections = vec!["Generate a Git commit message for the following changes.".to_owned()];
    let previous =
        truncate_previous_commits(&request.previous_commit_messages, PREVIOUS_COMMIT_LIMIT);
    if !previous.is_empty() {
        sections.push(format!("Recent commit messages:\n{}", previous.join("\n")));
    }
    if let Some(context) = &request.explicit_context {
        let context_json = explicit_context_json(context);
        if !context_json.is_empty() {
            sections.push(format!("Explicit context:\n{context_json}"));
        }
    }
    let diff_sections: Vec<String> = diffs
        .iter()
        .enumerate()
        .map(|(index, diff)| format!("--- Diff {} ---\n{}", index + 1, diff))
        .collect();
    sections.push(format!("Diffs:\n{}", diff_sections.join("\n\n")));
    sections.join("\n\n")
}

fn explicit_context_json(context: &ai::ExplicitContext) -> String {
    let context_text = context.context.trim();
    let repo_context = context
        .repo_context
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if context_text.is_empty() && repo_context.is_none() {
        return String::new();
    }
    let mut fields = serde_json::Map::new();
    let mut values = Vec::new();
    if !context_text.is_empty() {
        values.push(("context", context_text));
    }
    if let Some(repo_context) = repo_context {
        values.push(("repo_context", repo_context));
    }
    for (key, _) in &values {
        fields.insert((*key).into(), serde_json::Value::String(String::new()));
    }
    let mut remaining =
        EXPLICIT_CONTEXT_LIMIT - serde_json::Value::Object(fields.clone()).to_string().len();
    let count = values.len();
    for (index, (key, value)) in values.into_iter().enumerate() {
        let budget = remaining / (count - index);
        let encoded = serde_json::to_string(value).expect("strings serialize");
        let value = if encoded.len() - 2 <= budget {
            value.to_owned()
        } else {
            let mut prefix = String::new();
            let mut used = "[truncated]".len();
            for character in value.chars() {
                let character = character.to_string();
                let cost = serde_json::to_string(&character)
                    .expect("strings serialize")
                    .len()
                    - 2;
                if used + cost > budget {
                    break;
                }
                prefix.push_str(&character);
                used += cost;
            }
            prefix.push_str("[truncated]");
            prefix
        };
        remaining -= serde_json::to_string(&value)
            .expect("strings serialize")
            .len()
            - 2;
        fields.insert(key.into(), serde_json::Value::String(value));
    }
    serde_json::Value::Object(fields).to_string()
}

fn truncate_diffs(input: &[String], total_limit: usize, single_limit: usize) -> Vec<String> {
    let mut result = Vec::new();
    let mut remaining = total_limit;
    for raw in input {
        let diff = raw.trim();
        if diff.is_empty() || remaining == 0 {
            continue;
        }
        let truncated = truncate_text(diff, remaining.min(single_limit));
        if truncated.is_empty() {
            continue;
        }
        remaining = remaining.saturating_sub(truncated.chars().count());
        result.push(truncated);
    }
    result
}

fn truncate_previous_commits(input: &[String], limit: usize) -> Vec<String> {
    let mut result = Vec::new();
    let mut remaining = PREVIOUS_COMMIT_TOTAL_LIMIT;
    for raw in input {
        let value = raw.trim();
        if value.is_empty() {
            continue;
        }
        let separator = usize::from(!result.is_empty());
        let available = remaining
            .saturating_sub(separator)
            .min(PREVIOUS_COMMIT_SINGLE_LIMIT);
        if result.len() >= limit || available <= 2 {
            break;
        }
        let line = format!("- {}", truncate_text(value, available - 2));
        remaining -= separator + line.chars().count();
        result.push(line);
    }
    result
}

fn truncate_text(value: &str, limit: usize) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() || limit == 0 {
        return String::new();
    }
    if trimmed.chars().count() <= limit {
        return trimmed.to_owned();
    }
    const NOTICE: &str = "\n...[truncated]";
    if limit < NOTICE.len() {
        return "…".into();
    }
    let truncated: String = trimmed.chars().take(limit - NOTICE.len()).collect();
    format!("{truncated}{NOTICE}")
}

fn clean_generated_commit_message(value: &str) -> String {
    let mut result = strip_code_fence(value.trim());
    const PREFIXES: [&str; 3] = ["commit message:", "git commit message:", "message:"];
    loop {
        let lower = result.trim().to_ascii_lowercase();
        let Some(prefix) = PREFIXES.iter().find(|prefix| lower.starts_with(*prefix)) else {
            break;
        };
        result = result.trim()[prefix.len()..].to_owned();
    }
    let result = result.trim().to_owned();
    if result.lines().all(|line| line.trim().is_empty()) {
        String::new()
    } else {
        result
    }
}

fn strip_code_fence(value: &str) -> String {
    let trimmed = value.trim();
    if !trimmed.starts_with("```") {
        return trimmed.to_owned();
    }
    let mut lines = trimmed.lines();
    if lines.next().is_none() {
        return trimmed.to_owned();
    }
    let mut body: Vec<&str> = lines.collect();
    if body
        .last()
        .is_some_and(|line| line.trim_start().starts_with("```"))
    {
        body.pop();
    }
    body.join("\n").trim().to_owned()
}

#[cfg(test)]
#[path = "../../tests/unit/cursor/services/commit_message.rs"]
mod tests;
