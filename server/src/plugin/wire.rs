//! Translates between core model types and the plugin SDK wire contract.
use base64::{engine::general_purpose::STANDARD, Engine};

use crate::{
    model::{
        ContentPart, ModelInvocation, ModelLatency, OpenAiPhase, ProjectedContent,
        ProjectedMessage, ProviderReplayState, Role, Usage,
    },
    provider::{FinishReason, ModelEvent},
    Error, Result,
};

/// 把一次核心模型调用投影成 SDK 的 LlmRequest。
pub fn llm_request(invocation: &ModelInvocation) -> Result<serde_json::Value> {
    let request = &invocation.request;
    let messages = request
        .history
        .iter()
        .map(wire_message)
        .collect::<Result<Vec<_>>>()?;
    Ok(serde_json::json!({
        "instructions": request.prompt.instructions,
        "messages": messages,
        "tools": request.prompt.tools.iter().map(|tool| serde_json::json!({
            "name": tool.name,
            "description": tool.description,
            "parameters": tool.provider_parameters(),
        })).collect::<Vec<_>>(),
        "reasoning": {
            "enabled": request.model.reasoning.enabled,
            "effort": request.model.reasoning.effort,
        },
        "latency": match request.model.latency {
            ModelLatency::Fast => "fast",
            _ => "standard",
        },
        "maxOutputTokens": request.model.max_output_tokens,
        "cacheKey": invocation.conversation_id,
    }))
}

fn wire_message(message: &ProjectedMessage) -> Result<serde_json::Value> {
    match &message.content {
        ProjectedContent::Parts(parts) => match message.role {
            Role::System | Role::User => Ok(serde_json::json!({
                "role": if message.role == Role::System { "system" } else { "user" },
                "content": wire_parts(parts),
            })),
            // 纯文本 assistant 历史消息投影成无工具调用的 assistant。
            Role::Assistant => Ok(serde_json::json!({
                "role": "assistant",
                "text": joined_text(parts),
                "thinking": "",
                "replayState": serde_json::Value::Null,
                "toolCalls": [],
            })),
            Role::Tool => Err(Error::Protocol(
                "tool messages must carry a tool result".into(),
            )),
        },
        ProjectedContent::Assistant {
            text,
            thinking,
            replay_state,
            calls,
            openai_phase,
            ..
        } => {
            let mut value = serde_json::json!({
                "role": "assistant",
                "text": text,
                "thinking": thinking,
                "replayState": replay_state.as_ref().map(|state| serde_json::json!({
                    "providerKind": state.provider_kind,
                    "value": state.value,
                })),
                "toolCalls": calls.iter().map(|call| serde_json::json!({
                    "index": call.index,
                    "callId": call.call_id,
                    "name": call.name,
                    "arguments": call.arguments,
                })).collect::<Vec<_>>(),
            });
            // Tri-state: Unset omits the field, Null preserves an explicit null
            // for the host round-trip, Value sends only a real phase.
            match openai_phase {
                OpenAiPhase::Unset => {}
                OpenAiPhase::Null => value["phase"] = serde_json::Value::Null,
                OpenAiPhase::Value(phase) => value["phase"] = serde_json::json!(phase),
            }
            Ok(value)
        }
        ProjectedContent::ToolResult(result) => Ok(serde_json::json!({
            "role": "tool",
            "callId": result.call_id,
            "name": result.name,
            "content": result.text_view(),
            "isError": result.is_error,
            "parts": wire_parts(&result.provider_parts),
        })),
    }
}

fn wire_parts(parts: &[ContentPart]) -> Vec<serde_json::Value> {
    parts
        .iter()
        .map(|part| match part {
            ContentPart::Text { text } => serde_json::json!({ "type": "text", "text": text }),
            ContentPart::Image { mime_type, data } => serde_json::json!({
                "type": "image",
                "mediaType": mime_type,
                "dataBase64": STANDARD.encode(data),
            }),
        })
        .collect()
}

fn joined_text(parts: &[ContentPart]) -> String {
    parts
        .iter()
        .filter_map(|part| match part {
            ContentPart::Text { text } => Some(text.as_str()),
            ContentPart::Image { .. } => None,
        })
        .collect()
}

/// 把插件发出的标准化事件解析为核心 ModelEvent。
pub fn model_event(value: &serde_json::Value) -> Result<ModelEvent> {
    let kind = value
        .get("type")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| Error::Protocol("plugin model event requires type".into()))?;
    let event = match kind {
        "text-start" => ModelEvent::TextStart,
        "text-delta" => ModelEvent::TextDelta(required_str(value, "text")?.to_owned()),
        "text-end" => ModelEvent::TextEnd,
        "thinking-start" => ModelEvent::ThinkingStart,
        "thinking-delta" => ModelEvent::ThinkingDelta(required_str(value, "text")?.to_owned()),
        "thinking-end" => ModelEvent::ThinkingEnd,
        "tool-call-start" => ModelEvent::ToolCallStart {
            index: required_index(value)?,
            call_id: required_non_empty_str(value, "callId")?.to_owned(),
            name: required_str(value, "name")?.to_owned(),
        },
        "tool-call-arguments-delta" => ModelEvent::ToolCallArgumentsDelta {
            index: required_index(value)?,
            delta: required_str(value, "delta")?.to_owned(),
        },
        "tool-call-end" => ModelEvent::ToolCallEnd {
            index: required_index(value)?,
        },
        "replay-state" => ModelEvent::ProviderReplayState(ProviderReplayState {
            provider_kind: required_str(value, "providerKind")?.to_owned(),
            value: value.get("value").cloned().unwrap_or_default(),
        }),
        "usage" => {
            let usage = value
                .get("usage")
                .ok_or_else(|| Error::Protocol("plugin usage event requires usage".into()))?;
            let tokens = |name: &str| usage.get(name).and_then(serde_json::Value::as_u64);
            let input_tokens = tokens("inputTokens");
            ModelEvent::Usage(Usage {
                input_tokens,
                context_input_tokens: input_tokens,
                output_tokens: tokens("outputTokens"),
                total_tokens: tokens("totalTokens"),
                cache_read_tokens: tokens("cacheReadTokens"),
                cache_write_tokens: tokens("cacheWriteTokens"),
                reasoning_tokens: tokens("reasoningTokens"),
            })
        }
        "done" => ModelEvent::Done(match required_str(value, "reason")? {
            "stop" => FinishReason::Stop,
            "length" => FinishReason::Length,
            "tool-use" => FinishReason::ToolUse,
            reason => {
                return Err(Error::Protocol(format!(
                    "unknown plugin finish reason: {reason}"
                )));
            }
        }),
        kind => {
            return Err(Error::Protocol(format!(
                "unknown plugin model event: {kind}"
            )));
        }
    };
    Ok(event)
}

fn required_str<'a>(value: &'a serde_json::Value, key: &str) -> Result<&'a str> {
    value
        .get(key)
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| Error::Protocol(format!("plugin model event requires string '{key}'")))
}

fn required_non_empty_str<'a>(value: &'a serde_json::Value, key: &str) -> Result<&'a str> {
    let result = required_str(value, key)?;
    if result.trim().is_empty() {
        return Err(Error::Protocol(format!(
            "plugin model event requires non-empty string '{key}'"
        )));
    }
    Ok(result)
}

fn required_index(value: &serde_json::Value) -> Result<usize> {
    value
        .get("index")
        .and_then(serde_json::Value::as_u64)
        .map(|index| index as usize)
        .ok_or_else(|| Error::Protocol("plugin model event requires index".into()))
}
