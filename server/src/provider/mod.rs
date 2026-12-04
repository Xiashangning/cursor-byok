//! Defines the provider interface and exports provider implementations.
mod anthropic;
mod event;
pub(crate) mod headers;
mod http;
mod normalize;
mod openai_chat;
mod openai_responses;
mod recorder;
mod request_template;
mod router;

use std::pin::Pin;

use futures_util::Stream;
use tokio_util::sync::CancellationToken;

use crate::{model::ModelInvocation, Result};

pub use anthropic::AnthropicProvider;
pub use event::*;
pub use openai_chat::OpenAiChatProvider;
pub use openai_responses::OpenAiResponsesProvider;
pub use recorder::CallRecorder;
pub use router::ProviderRouter;

pub type ProviderStream = Pin<Box<dyn Stream<Item = Result<ModelEvent>> + Send>>;

/// One configured model the run-ready metadata may advertise to the runtime.
#[derive(Clone, Debug, PartialEq)]
pub struct CatalogModel {
    pub id: String,
    pub display_name: String,
    pub upstream_model_id: String,
    pub aliases: Vec<String>,
    pub max_output_tokens: Option<u64>,
    pub axis: crate::model::ModelVariantAxis,
    /// A configured Fast upstream variant exists; without it the catalog must
    /// not publish `-fast` slugs.
    pub supports_fast: bool,
}

pub trait Provider: Send + Sync {
    /// Configured and enabled plugin models. The local loop combines these
    /// with built-ins in ModelDirectory before resolution or publication.
    fn plugin_catalog<'a>(
        &'a self,
    ) -> futures_util::future::BoxFuture<'a, Result<Vec<crate::plugin::PluginModelDescriptor>>>
    {
        Box::pin(std::future::ready(Ok(Vec::new())))
    }

    fn stream(
        &self,
        invocation: ModelInvocation,
        cancellation: CancellationToken,
    ) -> ProviderStream;
}

/// JSON type name used in request-validation errors shared by every adapter.
fn json_type(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "boolean",
        serde_json::Value::Number(_) => "number",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(_) => "array",
        serde_json::Value::Object(_) => "object",
    }
}

/// OpenAI-style wire role names; Anthropic maps roles separately.
fn role_name(role: &crate::model::Role) -> &'static str {
    match role {
        crate::model::Role::System => "system",
        crate::model::Role::User => "user",
        crate::model::Role::Assistant => "assistant",
        crate::model::Role::Tool => "tool",
    }
}

fn map_sse_error(
    label: &str,
    error: eventsource_stream::EventStreamError<crate::Error>,
) -> crate::Error {
    match error {
        eventsource_stream::EventStreamError::Transport(error) => error,
        eventsource_stream::EventStreamError::Utf8(error) => {
            crate::Error::Provider(format!("{label} SSE UTF-8 error: {error}"))
        }
        eventsource_stream::EventStreamError::Parser(error) => {
            crate::Error::Provider(format!("{label} SSE parse error: {error}"))
        }
    }
}

fn provider_event_error(label: &str, value: &serde_json::Value) -> Option<crate::Error> {
    let kind = value.get("type").and_then(serde_json::Value::as_str);
    let direct_error = value.get("error").filter(|error| !error.is_null());
    if !matches!(kind, Some("error" | "response.failed")) && direct_error.is_none() {
        return None;
    }

    let message = value
        .get("message")
        .and_then(serde_json::Value::as_str)
        .or_else(|| {
            value
                .pointer("/error/message")
                .and_then(serde_json::Value::as_str)
        })
        .or_else(|| {
            value
                .pointer("/response/error/message")
                .and_then(serde_json::Value::as_str)
        })
        .or_else(|| direct_error.and_then(serde_json::Value::as_str))
        .or_else(|| {
            value
                .pointer("/response/error")
                .and_then(serde_json::Value::as_str)
        })
        .unwrap_or("provider returned an error event without a message");

    Some(crate::Error::Provider(format!("{label} error: {message}")))
}

/// Applies model extra params as a patch on the generated request body.
/// Nested objects merge recursively so a custom `reasoning.summary` keeps the
/// generated `reasoning.effort`; a non-object value (including an explicit
/// null or an array) replaces the generated value as a leaf.
fn merge_extra_params(body: &mut serde_json::Value, extra: &serde_json::Value) -> Result<()> {
    let extra = extra
        .as_object()
        .ok_or_else(|| crate::Error::Config("model extra params must be an object".into()))?;
    let body = body
        .as_object_mut()
        .ok_or_else(|| crate::Error::Provider("provider request body must be an object".into()))?;
    for name in extra.keys() {
        if matches!(
            name.as_str(),
            "model"
                | "stream"
                | "messages"
                | "input"
                | "tools"
                | "system"
                | "instructions"
                | "prompt_cache_key"
        ) {
            return Err(crate::Error::Config(format!(
                "model extra params cannot replace {name}"
            )));
        }
    }
    merge_object(body, extra);
    Ok(())
}

fn merge_object(
    target: &mut serde_json::Map<String, serde_json::Value>,
    patch: &serde_json::Map<String, serde_json::Value>,
) {
    for (name, value) in patch {
        match (target.get_mut(name), value) {
            (Some(serde_json::Value::Object(generated)), serde_json::Value::Object(custom)) => {
                merge_object(generated, custom)
            }
            _ => {
                target.insert(name.clone(), value.clone());
            }
        }
    }
}

/// Field that carries the fast tier for one provider protocol. Only this field
/// is cleared when the resolved latency is Standard, so a same-named field with
/// different semantics (Anthropic `service_tier`) survives extras.
#[derive(Clone, Copy)]
enum FastTierField {
    ServiceTier,
    Speed,
}

impl FastTierField {
    fn remove(self, body: &mut serde_json::Map<String, serde_json::Value>) {
        body.remove(match self {
            Self::ServiceTier => "service_tier",
            Self::Speed => "speed",
        });
    }
}

fn apply_request_overrides(
    body: &mut serde_json::Value,
    model: &crate::model::ModelSpec,
    fast_tier: FastTierField,
) {
    let object = body
        .as_object_mut()
        .expect("provider request body is an object");
    if model.reasoning.explicitly_disabled {
        for field in ["reasoning", "reasoning_effort", "thinking"] {
            object.remove(field);
        }
        if let Some(config) = object
            .get_mut("output_config")
            .and_then(serde_json::Value::as_object_mut)
        {
            config.remove("effort");
        }
    }
    if model.latency == crate::model::ModelLatency::Standard {
        fast_tier.remove(object);
    }
}

fn output_token_limit(request: Option<u64>, configured: Option<u64>) -> Option<u64> {
    match (request, configured) {
        (Some(request), Some(configured)) => Some(request.min(configured)),
        (request, configured) => request.or(configured),
    }
}

fn validate_output_tokens(body: &serde_json::Value, field: &str, limit: Option<u64>) -> Result<()> {
    let Some(value) = body.get(field) else {
        return Ok(());
    };
    let tokens = value
        .as_u64()
        .filter(|tokens| *tokens > 0)
        .ok_or_else(|| crate::Error::Config(format!("{field} must be a positive integer")))?;
    if limit.is_some_and(|limit| tokens > limit) {
        return Err(crate::Error::Config(format!(
            "{field} exceeds the configured output limit"
        )));
    }
    Ok(())
}

/// OpenAI caches prompt prefixes and accepts a routing key so requests that
/// share a conversation reuse the same cache shard. The key is scoped to the
/// conversation, not a constant: a fixed value would send every conversation
/// through one bucket. Non-OpenAI-compatible endpoints never receive it.
fn apply_openai_prompt_cache_key(
    body: &mut serde_json::Value,
    model_id: &str,
    conversation_id: &str,
) -> Result<()> {
    if !model_id.to_ascii_lowercase().contains("gpt") {
        return Ok(());
    }
    body.as_object_mut()
        .ok_or_else(|| crate::Error::Provider("provider request body must be an object".into()))?
        .insert(
            "prompt_cache_key".into(),
            serde_json::Value::String(conversation_id.into()),
        );
    Ok(())
}

#[cfg(test)]
#[path = "../tests/unit/provider/mod.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/unit/provider/stream_phases.rs"]
mod stream_phase_tests;

#[cfg(test)]
#[path = "../tests/unit/provider/contract.rs"]
mod contract_tests;
