//! Defines provider-independent model requests and streaming responses.
use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{Error, Result};

use super::{ModelSpec, ProjectedContent, ProjectedMessage, ToolDefinition};

const PROVIDER_TOOL_CALL_ID_MAX_CHARS: usize = 64;
const PROVIDER_TOOL_CALL_ID_HASH_CHARS: usize = 16;
const PROVIDER_TOOL_CALL_ID_PREFIX_CHARS: usize =
    PROVIDER_TOOL_CALL_ID_MAX_CHARS - PROVIDER_TOOL_CALL_ID_HASH_CHARS - 1;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct PromptSpec {
    pub instructions: String,
    pub tools: Vec<ToolDefinition>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ModelRequest {
    pub prompt: PromptSpec,
    pub model: ModelSpec,
    pub history: Vec<ProjectedMessage>,
}

/// One provider dispatch. `call_id` identifies the provider call row;
/// `invocation_id` is the canonical runtime invocation shared by every call
/// made for one wire invocation.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ModelInvocation {
    pub call_id: String,
    pub invocation_id: String,
    pub conversation_id: String,
    pub provider_call_index: u64,
    pub request: ModelRequest,
}

pub(crate) fn parse_token_count(value: &str) -> Option<u64> {
    let value = value.trim().to_ascii_lowercase();
    let (number, multiplier) = match value.chars().last()? {
        'k' => (&value[..value.len() - 1], 1_000),
        'm' => (&value[..value.len() - 1], 1_000_000),
        _ => (value.as_str(), 1),
    };
    number.parse::<u64>().ok()?.checked_mul(multiplier)
}

pub(crate) fn format_token_count(tokens: u64) -> String {
    if tokens >= 1_000_000 && tokens.is_multiple_of(1_000_000) {
        format!("{}M", tokens / 1_000_000)
    } else if tokens >= 1_000 && tokens.is_multiple_of(1_000) {
        format!("{}K", tokens / 1_000)
    } else {
        tokens.to_string()
    }
}

pub(crate) fn normalize_provider_tool_call_ids(history: &mut [ProjectedMessage]) -> Result<()> {
    let mut owners = HashMap::new();
    for message in history {
        match &mut message.content {
            ProjectedContent::Assistant { calls, parts, .. } => {
                for call in calls.iter_mut() {
                    let normalized = checked_provider_tool_call_id(&mut owners, &call.call_id)?;
                    call.call_id = normalized;
                }
                for part in parts.iter_mut() {
                    if let crate::model::AssistantPart::ToolCall(call) = part {
                        let normalized = checked_provider_tool_call_id(&mut owners, &call.call_id)?;
                        call.call_id = normalized;
                    }
                }
            }
            ProjectedContent::ToolResult(result) => {
                result.call_id = checked_provider_tool_call_id(&mut owners, &result.call_id)?;
            }
            ProjectedContent::Parts(_) => {}
        }
    }
    Ok(())
}

/// Maps one source id to its wire id and rejects a second, different source id
/// that would share the same wire id. `owners` lives for one request only: it
/// is a validation aid, not persisted state, and it never changes the mapping.
/// A call and its result keep one source id, so they legitimately reuse a wire
/// id instead of counting as a collision.
fn checked_provider_tool_call_id(
    owners: &mut HashMap<String, String>,
    call_id: &str,
) -> Result<String> {
    let normalized = provider_tool_call_id(call_id);
    match owners.get(&normalized) {
        Some(owner) if owner.as_str() != call_id => Err(Error::Protocol(
            "provider tool call ids collide after normalization".into(),
        )),
        Some(_) => Ok(normalized),
        None => {
            owners.insert(normalized.clone(), call_id.to_owned());
            Ok(normalized)
        }
    }
}

/// Returns an id accepted by provider tool-call wires. A provider-safe id is
/// returned unchanged; any other id keeps a readable prefix plus a hash of the
/// original, so ids sharing a prefix stay distinct and call/result pairs keep
/// mapping to the same value.
fn provider_tool_call_id(call_id: &str) -> String {
    if provider_tool_call_id_is_safe(call_id) {
        return call_id.to_owned();
    }
    let mut normalized = String::with_capacity(PROVIDER_TOOL_CALL_ID_MAX_CHARS);
    for character in call_id.chars().take(PROVIDER_TOOL_CALL_ID_PREFIX_CHARS) {
        normalized.push(if provider_tool_call_id_char_is_safe(character) {
            character
        } else {
            '_'
        });
    }
    normalized.push('_');
    normalized.push_str(&hex::encode(
        &Sha256::digest(call_id.as_bytes())[..PROVIDER_TOOL_CALL_ID_HASH_CHARS / 2],
    ));
    normalized
}

fn provider_tool_call_id_is_safe(call_id: &str) -> bool {
    !call_id.is_empty()
        && call_id.chars().count() <= PROVIDER_TOOL_CALL_ID_MAX_CHARS
        && call_id.chars().all(provider_tool_call_id_char_is_safe)
}

fn provider_tool_call_id_char_is_safe(character: char) -> bool {
    character.is_ascii_alphanumeric() || matches!(character, '_' | '-')
}
