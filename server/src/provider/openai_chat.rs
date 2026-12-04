//! Implements the OpenAI Chat Completions provider adapter.
use std::collections::BTreeMap;

use async_stream::try_stream;
use base64::{engine::general_purpose::STANDARD, Engine};
use futures_util::StreamExt;
use serde_json::{json, Map, Value};

use crate::{
    config::ProviderConfig,
    model::{
        ContentPart, ModelInvocation, ModelLatency, ProjectedContent, ProjectedMessage,
        ToolCallContent, Usage,
    },
    Error, Result,
};

use super::{
    apply_openai_prompt_cache_key,
    http::{stream as http_stream, HttpEvent},
    merge_extra_params, provider_event_error,
    recorder::recorded_headers,
    CallRecorder, FinishReason, ModelEvent, Provider, ProviderStream,
};

#[derive(Default)]
struct ChatToolState {
    call_id: String,
    name: String,
    arguments: String,
    emitted_arguments: usize,
    started: bool,
    ended: bool,
}

pub struct OpenAiChatProvider {
    client: reqwest::Client,
    config: ProviderConfig,
    recorder: Option<CallRecorder>,
}

impl OpenAiChatProvider {
    pub fn new(client: reqwest::Client, config: ProviderConfig) -> Self {
        Self {
            client,
            config,
            recorder: None,
        }
    }

    pub fn with_recorder(mut self, recorder: Option<CallRecorder>) -> Self {
        self.recorder = recorder;
        self
    }
}

impl Provider for OpenAiChatProvider {
    fn stream(
        &self,
        invocation: ModelInvocation,
        cancellation: tokio_util::sync::CancellationToken,
    ) -> ProviderStream {
        let client = self.client.clone();
        let config = self.config.clone();
        let recorder = self.recorder.clone();
        Box::pin(try_stream! {
            let ModelInvocation { call_id, conversation_id, request, .. } = invocation;
            tracing::debug!(
                model = %request.model.model_id,
                call_id = %call_id,
                history_len = request.history.len(),
                tools_count = request.prompt.tools.len(),
                "OpenAI Chat provider stream started"
            );
            let messages = openai_chat_messages(&request.prompt.instructions, &request.history)?;
            let mut body = json!({
                "model": request.model.model_id,
                "messages": messages,
                "stream": true,
                "stream_options": {"include_usage": true}
            });
            if !request.prompt.tools.is_empty() {
                body["tools"] = json!(request.prompt.tools.iter().map(|tool| json!({"type":"function","function":{
                    "name": tool.name, "description": tool.description, "parameters": tool.provider_parameters()
                }})).collect::<Vec<_>>());
            }
            apply_model(&mut body, &request.model, config.max_output_tokens)?;
            merge_extra_params(&mut body, &request.model.extra_params)?;
            super::apply_request_overrides(&mut body, &request.model, super::FastTierField::ServiceTier);
            validate_effort_body(&body)?;
            let limit = super::output_token_limit(request.model.max_output_tokens, config.max_output_tokens);
            super::validate_output_tokens(&body, "max_completion_tokens", limit)?;
            super::validate_output_tokens(&body, "max_tokens", limit)?;
            body["stream_options"].as_object_mut()
                .ok_or_else(|| Error::Config("Chat stream_options must be an object".into()))?
                .insert("include_usage".into(), json!(true));
            apply_openai_prompt_cache_key(&mut body, &request.model.model_id, &conversation_id)?;
            let request_headers = recorded_headers(&config, &[("content-type", "application/json")]);
            let request = client.post(&config.request_url)
                .bearer_auth(&config.api_key).headers(config.custom_headers.clone()).json(&body);
            let source = http_stream(
                "OpenAI Chat",
                request,
                request_headers,
                body,
                cancellation.clone(),
                recorder.clone(),
            );
            futures_util::pin_mut!(source);
            let mut text_open = false;
            let mut thinking_open = false;
            let mut reasoning = String::new();
            let mut tools = BTreeMap::<usize, ChatToolState>::new();
            let mut final_usage = None;
            let mut finish = None;
            let mut terminal_usage = None;
            let mut terminal_error: Option<Error> = None;
            let mut response_metadata_sent = false;
            let mut loop_iteration: u64 = 0;
            'stream: loop {
                loop_iteration += 1;
                let event = source.next().await;
                let Some(event) = event else {
                    tracing::debug!(
                        iteration = loop_iteration,
                        "OpenAI Chat SSE stream ended"
                    );
                    break;
                };
                let event = match event {
                    Ok(event) => event,
                    Err(error) => {
                        tracing::debug!(iteration = loop_iteration, error = %error, "OpenAI Chat SSE event failed");
                        terminal_error = Some(error);
                        break;
                    }
                };
                let data = match event {
                    HttpEvent::ResponseReady => {
                        yield ModelEvent::Start { model_call_id: call_id.clone() };
                        continue;
                    }
                    HttpEvent::Cancelled => {
                        tracing::debug!(
                            iteration = loop_iteration,
                            tool_count = tools.len(),
                            "OpenAI Chat stream cancelled"
                        );
                        // The adapter owns protocol block closure; transport
                        // cancellation never synthesizes Done, usage, or results.
                        for event in close_chat_blocks(thinking_open, text_open, &mut tools) {
                            yield event;
                        }
                        return;
                    }
                    HttpEvent::Sse { data, .. } => data,
                };
                if data == "[DONE]" { break; }
                let value: Value = match serde_json::from_str(&data) {
                    Ok(value) => value,
                    Err(error) => {
                        terminal_error = Some(error.into());
                        break;
                    }
                };
                if let Some(error) = provider_event_error("OpenAI Chat", &value) {
                    terminal_error = Some(error);
                    break;
                }
                if !response_metadata_sent {
                    let id = value.get("id").and_then(Value::as_str).unwrap_or_default();
                    let model = value.get("model").and_then(Value::as_str).unwrap_or_default();
                    let created = value.get("created").and_then(Value::as_i64).unwrap_or_default();
                    if !id.is_empty() || !model.is_empty() || created != 0 {
                        response_metadata_sent = true;
                        yield ModelEvent::ResponseMetadata {
                            id: id.into(),
                            model: model.into(),
                            created_at: created,
                        };
                    }
                }
                if let Some(usage) = value.get("usage").filter(|value| !value.is_null()) {
                    final_usage = Some(openai_usage(usage));
                }
                let Some(choice) = value.get("choices").and_then(Value::as_array).and_then(|values| values.first()) else { continue; };
                let delta = choice.get("delta").unwrap_or(&Value::Null);
                if let Some(reasoning_delta) = delta.get("reasoning_content").and_then(Value::as_str).filter(|text| !text.is_empty())
                    .or_else(|| delta.get("reasoning").and_then(Value::as_str).filter(|text| !text.is_empty())) {
                    if !thinking_open { thinking_open = true; yield ModelEvent::ThinkingStart; }
                    reasoning.push_str(reasoning_delta);
                    yield ModelEvent::ThinkingDelta(reasoning_delta.into());
                }
                if let Some(content) = delta.get("content").and_then(Value::as_str).filter(|text| !text.is_empty())
                    .or_else(|| delta.get("refusal").and_then(Value::as_str).filter(|text| !text.is_empty())) {
                    if thinking_open { thinking_open = false; yield ModelEvent::ThinkingEnd; }
                    if !text_open { text_open = true; yield ModelEvent::TextStart; }
                    yield ModelEvent::TextDelta(content.into());
                }
                if let Some(tool_deltas) = delta.get("tool_calls").and_then(Value::as_array) {
                    for tool in tool_deltas {
                        let index = match tool.get("index").and_then(Value::as_u64) {
                            Some(index) => index as usize,
                            None => {
                                terminal_error = Some(Error::Protocol("OpenAI Chat tool delta is missing index".into()));
                                break 'stream;
                            }
                        };
                        let id = tool.get("id").and_then(Value::as_str);
                        let function = tool.get("function").unwrap_or(&Value::Null);
                        let name = function.get("name").and_then(Value::as_str);
                        let arguments = function.get("arguments").and_then(Value::as_str);
                        match update_chat_tool(index, id, name, arguments, &mut tools) {
                            Ok(events) => for event in events { yield event; },
                            Err(error) => {
                                terminal_error = Some(error);
                                break 'stream;
                            }
                        }
                    }
                }
                if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
                    if reason == "content_filter" {
                        // The refusal is terminal. Close every started block,
                        // then preserve the usage already observed on this or
                        // an earlier chunk before returning the refusal.
                        terminal_usage = final_usage;
                        terminal_error = Some(Error::ProviderRefusal(
                            "OpenAI Chat content filter stopped the response".into(),
                        ));
                        break;
                    }
                    finish = Some(map_finish(reason, !tools.is_empty()));
                }
            }
            if let Some(error) = terminal_error {
                for event in close_chat_blocks(thinking_open, text_open, &mut tools) {
                    yield event;
                }
                if let Some(usage) = terminal_usage { yield ModelEvent::Usage(usage); }
                Err(error)?;
            }
            for event in close_chat_blocks(thinking_open, text_open, &mut tools) {
                yield event;
            }
            for (index, tool) in tools.iter_mut() {
                if !tool.started {
                    if tool.name.is_empty() {
                        Err(Error::Provider("OpenAI Chat tool call is missing name".into()))?;
                    }
                    if tool.call_id.is_empty() {
                        Err(Error::Protocol("OpenAI Chat tool call is missing id".into()))?;
                    }
                    tool.started = true;
                    yield ModelEvent::ToolCallStart { index: *index, call_id: tool.call_id.clone(), name: tool.name.clone() };
                    if !tool.arguments.is_empty() {
                        tool.emitted_arguments = tool.arguments.len();
                        yield ModelEvent::ToolCallArgumentsDelta { index: *index, delta: tool.arguments.clone() };
                    }
                }
                if !tool.ended {
                    tool.ended = true;
                    yield ModelEvent::ToolCallEnd { index: *index };
                }
            }
            if let Some(usage) = final_usage { yield ModelEvent::Usage(usage); }
            if !reasoning.is_empty() {
                yield ModelEvent::ProviderReplayState(crate::model::ProviderReplayState {
                    provider_kind: "openai_chat".into(),
                    value: json!({"reasoning_content": reasoning}),
                });
            }
            let finish = finish
                .ok_or_else(|| Error::Provider("OpenAI Chat stream ended without finish_reason".into()))?;
            yield ModelEvent::Done(finish);
        })
    }
}

/// OpenAI Chat/Responses share one documented reasoning-effort domain. Only the
/// provider domain is checked, on the final body after extras and explicit
/// overrides, before the recorder and HTTP.
pub(super) fn validate_effort_value(effort: &str) -> Result<()> {
    if !crate::model::EFFORT_WHITELIST.contains(&effort) {
        return Err(Error::Config(format!(
            "unsupported OpenAI effort: {effort}; use one of {}",
            crate::model::EFFORT_WHITELIST.join(", ")
        )));
    }
    Ok(())
}

pub(super) fn validate_effort_body(body: &Value) -> Result<()> {
    let Some(value) = body.get("reasoning_effort") else {
        return Ok(());
    };
    // OpenAI declares `reasoning_effort: Optional[ReasoningEffort]`; an explicit
    // JSON null means "not set" and must be sent through, not rejected. Only a
    // non-null value outside the provider enum (or a non-string type) is invalid.
    if value.is_null() {
        return Ok(());
    }
    let Some(effort) = value.as_str() else {
        return Err(Error::Config(format!(
            "OpenAI reasoning_effort must be a string, got {}",
            super::json_type(value)
        )));
    };
    validate_effort_value(effort)
}

fn apply_model(
    body: &mut Value,
    model: &crate::model::ModelSpec,
    route_max_output_tokens: Option<u64>,
) -> Result<()> {
    let object = body
        .as_object_mut()
        .ok_or_else(|| Error::Provider("OpenAI Chat request body is not an object".into()))?;
    if let Some(max) = super::output_token_limit(model.max_output_tokens, route_max_output_tokens) {
        object.insert("max_completion_tokens".into(), json!(max));
    }
    if let Some(effort) = &model.reasoning.effort {
        object.insert("reasoning_effort".into(), json!(effort));
    }
    if model.latency == ModelLatency::Fast {
        object.insert("service_tier".into(), json!("fast"));
    }
    Ok(())
}

fn openai_chat_messages(instructions: &str, messages: &[ProjectedMessage]) -> Result<Vec<Value>> {
    let mut output = Vec::with_capacity(messages.len() + usize::from(!instructions.is_empty()));
    if !instructions.is_empty() {
        output.push(json!({"role": "system", "content": instructions}));
    }
    let mut tool_images = Vec::new();
    for message in messages {
        if !matches!(message.content, ProjectedContent::ToolResult(_)) && !tool_images.is_empty() {
            output.push(
                json!({"role":"user", "content":chat_content(&std::mem::take(&mut tool_images))?}),
            );
        }
        let mut value = Map::new();
        value.insert(
            "role".into(),
            Value::String(super::role_name(&message.role).into()),
        );
        match &message.content {
            ProjectedContent::Parts(parts) => {
                value.insert("content".into(), chat_content(parts)?);
            }
            ProjectedContent::Assistant {
                text,
                replay_state,
                calls,
                parts,
                reasoning,
                ..
            } => {
                let replay_reasoning = replay_state
                    .as_ref()
                    .filter(|state| state.provider_kind == "openai_chat")
                    .and_then(|state| state.value.get("reasoning_content"))
                    .and_then(Value::as_str)
                    .filter(|reasoning| !reasoning.is_empty());
                let (text, reasoning_text, calls) =
                    chat_assistant_view(text, reasoning, calls, parts);
                let reasoning_text = replay_reasoning.map(str::to_owned).or(reasoning_text);

                // Chat Completions rejects an empty assistant content string. Tool-call
                // assistant messages use null content, while an assistant with no visible
                // content at all does not need to be sent.
                if text.is_empty() && calls.is_empty() && reasoning_text.is_none() {
                    continue;
                }
                value.insert(
                    "content".into(),
                    if text.is_empty() {
                        Value::Null
                    } else {
                        Value::String(text)
                    },
                );
                if let Some(reasoning) = reasoning_text {
                    value.insert("reasoning_content".into(), Value::String(reasoning));
                }
                if !calls.is_empty() {
                    value.insert(
                        "tool_calls".into(),
                        Value::Array(
                            calls
                                .iter()
                                .map(openai_tool_call)
                                .collect::<Result<Vec<_>>>()?,
                        ),
                    );
                }
            }
            ProjectedContent::ToolResult(result) => {
                value.insert(
                    "content".into(),
                    Value::String(if result.provider_parts.is_empty() {
                        result.text_view()
                    } else {
                        result
                            .provider_parts
                            .iter()
                            .filter_map(|part| match part {
                                ContentPart::Text { text } => Some(text.as_str()),
                                ContentPart::Image { .. } => None,
                            })
                            .collect()
                    }),
                );
                value.insert("tool_call_id".into(), Value::String(result.call_id.clone()));
                output.push(Value::Object(value));
                tool_images.extend(
                    result
                        .provider_parts
                        .iter()
                        .filter(|part| matches!(part, ContentPart::Image { .. }))
                        .cloned(),
                );
                continue;
            }
        }
        output.push(Value::Object(value));
    }
    if !tool_images.is_empty() {
        output.push(json!({"role":"user", "content":chat_content(&tool_images)?}));
    }
    Ok(output)
}

fn chat_content(parts: &[ContentPart]) -> Result<Value> {
    let mut text = String::new();
    let mut only_text = true;
    for part in parts {
        match part {
            ContentPart::Text { text: part } => text.push_str(part),
            ContentPart::Image { .. } => {
                only_text = false;
                break;
            }
        }
    }
    if only_text {
        return Ok(Value::String(text));
    }
    Ok(Value::Array(
        parts
            .iter()
            .map(|part| match part {
                ContentPart::Text { text } => Ok(json!({"type":"text", "text":text})),
                ContentPart::Image { mime_type, data } => Ok(json!({
                    "type":"image_url",
                    "image_url":{"url":format!(
                        "data:{mime_type};base64,{}",
                        STANDARD.encode(data)
                    )},
                })),
            })
            .collect::<Result<Vec<_>>>()?,
    ))
}

fn openai_tool_call(call: &ToolCallContent) -> Result<Value> {
    Ok(json!({
        "id": call.call_id,
        "type": "function",
        "function": {
            "name": call.name,
            "arguments": call.arguments_text()?,
        }
    }))
}

/// Chat Completions has one text field and one reasoning field, so ordered
/// parts are flattened into that provider shape; tool calls keep their order.
fn chat_assistant_view(
    text: &str,
    reasoning: &[crate::model::ReasoningPart],
    calls: &[ToolCallContent],
    parts: &[crate::model::AssistantPart],
) -> (String, Option<String>, Vec<ToolCallContent>) {
    if parts.is_empty() {
        let reasoning = reasoning
            .iter()
            .filter(|part| !part.redacted)
            .map(|part| part.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        return (
            text.to_owned(),
            (!reasoning.is_empty()).then_some(reasoning),
            calls.to_vec(),
        );
    }
    let mut view = String::new();
    let mut thinking = Vec::new();
    let mut calls = Vec::new();
    for part in parts {
        match part {
            crate::model::AssistantPart::Text { text } => view.push_str(text),
            crate::model::AssistantPart::Reasoning(part) if !part.redacted => {
                if !part.text.is_empty() {
                    thinking.push(part.text.as_str());
                }
            }
            crate::model::AssistantPart::Reasoning(_) => {}
            crate::model::AssistantPart::ToolCall(call) => calls.push(call.clone()),
        }
    }
    let thinking = thinking.join("\n");
    (view, (!thinking.is_empty()).then_some(thinking), calls)
}

fn map_finish(value: &str, has_tools: bool) -> FinishReason {
    match value {
        "tool_calls" | "function_call" => FinishReason::ToolUse,
        "length" => FinishReason::Length,
        "content_filter" => FinishReason::Stop,
        // Observed tool calls outrank ordinary or unknown stop labels because
        // OpenAI-compatible servers commonly emit tools with `stop`.
        _ if has_tools => FinishReason::ToolUse,
        _ => FinishReason::Stop,
    }
}

/// Single close path for the Chat stream: every started text, thinking, or
/// tool block yields exactly one matching end. Used both by the normal finish
/// and by every terminal-error early return.
fn close_chat_blocks(
    thinking_open: bool,
    text_open: bool,
    tools: &mut BTreeMap<usize, ChatToolState>,
) -> Vec<ModelEvent> {
    let mut events = Vec::new();
    if thinking_open {
        events.push(ModelEvent::ThinkingEnd);
    }
    if text_open {
        events.push(ModelEvent::TextEnd);
    }
    for (index, tool) in tools
        .iter_mut()
        .filter(|(_, tool)| tool.started && !tool.ended)
    {
        tool.ended = true;
        events.push(ModelEvent::ToolCallEnd { index: *index });
    }
    events
}

fn update_chat_tool(
    index: usize,
    call_id: Option<&str>,
    name: Option<&str>,
    arguments: Option<&str>,
    tools: &mut BTreeMap<usize, ChatToolState>,
) -> Result<Vec<ModelEvent>> {
    let tool = tools.entry(index).or_default();
    if let Some(call_id) = call_id {
        set_chat_identity(&mut tool.call_id, call_id)?;
    }
    if let Some(name) = name {
        set_chat_identity(&mut tool.name, name)?;
    }
    if let Some(arguments) = arguments {
        tool.arguments.push_str(arguments);
    }

    let mut events = Vec::new();
    if !tool.started && !tool.call_id.is_empty() && !tool.name.is_empty() {
        tool.started = true;
        events.push(ModelEvent::ToolCallStart {
            index,
            call_id: tool.call_id.clone(),
            name: tool.name.clone(),
        });
    }
    if tool.started && tool.emitted_arguments < tool.arguments.len() {
        let delta = tool.arguments[tool.emitted_arguments..].to_string();
        tool.emitted_arguments = tool.arguments.len();
        events.push(ModelEvent::ToolCallArgumentsDelta { index, delta });
    }
    Ok(events)
}

fn set_chat_identity(target: &mut String, value: &str) -> Result<()> {
    if target.is_empty() {
        *target = value.into();
    } else if target != value {
        return Err(Error::Protocol(
            "OpenAI Chat changed the id or name of an existing tool index".into(),
        ));
    }
    Ok(())
}

pub(crate) fn openai_usage(value: &Value) -> Usage {
    let input_tokens = value.get("prompt_tokens").and_then(Value::as_u64);
    Usage {
        input_tokens,
        context_input_tokens: input_tokens,
        output_tokens: value.get("completion_tokens").and_then(Value::as_u64),
        total_tokens: value.get("total_tokens").and_then(Value::as_u64),
        cache_read_tokens: value
            .pointer("/prompt_tokens_details/cached_tokens")
            .and_then(Value::as_u64),
        cache_write_tokens: value
            .pointer("/prompt_tokens_details/cache_write_tokens")
            .and_then(Value::as_u64),
        reasoning_tokens: value
            .pointer("/completion_tokens_details/reasoning_tokens")
            .and_then(Value::as_u64),
    }
}

#[cfg(test)]
#[path = "../tests/unit/provider/openai_chat.rs"]
mod tests;
