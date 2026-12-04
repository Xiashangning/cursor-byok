//! Implements the Anthropic provider adapter.
use async_stream::try_stream;
use base64::{engine::general_purpose::STANDARD, Engine};
use futures_util::StreamExt;
use serde_json::{json, Value};

use crate::{
    config::ProviderConfig,
    model::{ContentPart, ModelInvocation, ProjectedContent, ProjectedMessage, Role, Usage},
    Error, Result,
};

use super::{
    http::{stream as http_stream, HttpEvent},
    merge_extra_params, provider_event_error,
    recorder::recorded_headers,
    CallRecorder, FinishReason, ModelEvent, Provider, ProviderStream,
};

pub struct AnthropicProvider {
    client: reqwest::Client,
    config: ProviderConfig,
    recorder: Option<CallRecorder>,
}

impl AnthropicProvider {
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

impl Provider for AnthropicProvider {
    fn stream(
        &self,
        invocation: ModelInvocation,
        cancellation: tokio_util::sync::CancellationToken,
    ) -> ProviderStream {
        let client = self.client.clone();
        let config = self.config.clone();
        let recorder = self.recorder.clone();
        Box::pin(try_stream! {
            let ModelInvocation { call_id, request, .. } = invocation;
            let messages = anthropic_messages(&request.history, &request.prompt.tools)?;
            let system = if request.prompt.instructions.is_empty() {
                Value::String(String::new())
            } else {
                json!([{
                    "type": "text",
                    "text": request.prompt.instructions,
                    "cache_control": {"type": "ephemeral"}
                }])
            };
            let max_tokens = super::output_token_limit(request.model.max_output_tokens, config.max_output_tokens)
                .or_else(|| request.model.extra_params.get("max_tokens").and_then(Value::as_u64))
                .ok_or_else(|| Error::Config("Anthropic requires a configured max output token count".into()))?;
            let mut body = json!({
                "model": request.model.model_id, "system": system, "messages": messages,
                "max_tokens": max_tokens, "stream": true
            });
            if !request.prompt.tools.is_empty() {
                let tool_count = request.prompt.tools.len();
                body["tools"] = json!(request.prompt.tools.iter().enumerate().map(|(index, tool)| {
                    let mut value = json!({
                        "name": tool.name, "description": tool.description, "input_schema": tool.provider_parameters()
                    });
                    if index + 1 == tool_count {
                        value["cache_control"] = json!({"type": "ephemeral"});
                    }
                    value
                }).collect::<Vec<_>>());
            }
            apply_model(&mut body, &request.model)?;
            merge_extra_params(&mut body, &request.model.extra_params)?;
            super::apply_request_overrides(&mut body, &request.model, super::FastTierField::Speed);
            validate_output_effort(&body)?;
            super::validate_output_tokens(&body, "max_tokens", Some(max_tokens))?;
            validate_thinking_budget(&body)?;
            // Fast mode on Claude Opus 5 / 4.8 is a research-preview beta and
            // requires this header; Opus 5.5 accepts it without one. Other
            // models reject `speed`, which is the documented outcome.
            let fast = body.get("speed").and_then(Value::as_str) == Some("fast");
            let request_headers = recorded_headers(
                &config,
                &[("content-type", "application/json"), ("anthropic-version", "2026-10-21")],
            );
            let request = {
                let request = client.post(&config.request_url)
                    .header("x-api-key", &config.api_key).header("anthropic-version", "2026-10-21");
                let request = if fast {
                    request.header("anthropic-beta", "fast-mode-2026-02-01")
                } else {
                    request
                };
                request.headers(config.custom_headers.clone()).json(&body)
            };
            let source = http_stream(
                "Anthropic",
                request,
                request_headers,
                body,
                cancellation.clone(),
                recorder.clone(),
            );
            futures_util::pin_mut!(source);
            let mut block_types = std::collections::BTreeMap::<usize, String>::new();
            let mut next_block_index = 0_usize;
            let mut complete_tool_inputs = std::collections::HashSet::new();
            let mut thinking_text = std::collections::HashMap::<usize, String>::new();
            let mut thinking_signatures = std::collections::HashMap::<usize, String>::new();
            let mut finish = None;
            let mut refused = false;
            let mut saw_tool = false;
            let mut response_metadata_sent = false;
            let mut final_usage = None::<Usage>;
            let mut terminal_usage = None::<Usage>;
            let terminal_error: Option<Error>;
            loop {
                let event = source.next().await;
                let Some(event) = event else {
                    terminal_error = Some(Error::Provider("Anthropic stream ended without message_stop".into()));
                    break;
                };
                let event = match event {
                    Ok(event) => event,
                    Err(error) => {
                        terminal_error = Some(error);
                        break;
                    }
                };
                let (event_name, data) = match event {
                    HttpEvent::ResponseReady => {
                        yield ModelEvent::Start { model_call_id: call_id.clone() };
                        continue;
                    }
                    HttpEvent::Cancelled => {
                        // Anthropic blocks are strictly sequential; the adapter
                        // closes only the blocks its protocol state has opened.
                        for event in close_anthropic_blocks(&mut block_types, &mut thinking_text, &mut thinking_signatures) {
                            yield event;
                        }
                        return;
                    }
                    HttpEvent::Sse { event, data } => (event, data),
                };
                let value: Value = match serde_json::from_str(&data) {
                    Ok(value) => value,
                    Err(error) => {
                        terminal_error = Some(error.into());
                        break;
                    }
                };
                if let Some(error) = provider_event_error("Anthropic", &value) {
                    terminal_error = Some(error);
                    break;
                }
                let data_kind = value.get("type").and_then(Value::as_str);
                let kind = match event_name.as_str() {
                    "" | "message" => data_kind.unwrap_or(event_name.as_str()),
                    kind => kind,
                };
                match kind {
                    "message_start" => {
                        if !response_metadata_sent {
                            let id = value
                                .pointer("/message/id")
                                .and_then(Value::as_str)
                                .unwrap_or_default();
                            let model = value
                                .pointer("/message/model")
                                .and_then(Value::as_str)
                                .unwrap_or_default();
                            if !id.is_empty() || !model.is_empty() {
                                response_metadata_sent = true;
                                yield ModelEvent::ResponseMetadata {
                                    id: id.into(),
                                    model: model.into(),
                                    created_at: 0,
                                };
                            }
                        }
                        if let Some(usage) = value.pointer("/message/usage") {
                            merge_usage(final_usage.get_or_insert_default(), anthropic_usage(usage));
                        }
                    }
                    "content_block_start" => {
                        let index = match required_u64(&value, "index") {
                            Ok(index) => index as usize,
                            Err(error) => { terminal_error = Some(error); break; }
                        };
                        let block = value.get("content_block").unwrap_or(&Value::Null);
                        let kind = match required_string(block, "type") {
                            Ok(kind) => kind,
                            Err(error) => { terminal_error = Some(error); break; }
                        };
                        if index != next_block_index || !block_types.is_empty() {
                            terminal_error = Some(Error::Protocol("Anthropic content blocks must start once in sequential order after the previous block closes".into()));
                            break;
                        }
                        next_block_index += 1;
                        match kind {
                            "text" => {
                                block_types.insert(index, kind.into());
                                yield ModelEvent::TextStart;
                                if let Some(text) = block.get("text").and_then(Value::as_str).filter(|text| !text.is_empty()) {
                                    yield ModelEvent::TextDelta(text.into());
                                }
                            }
                            "thinking" => {
                                let text = block.get("thinking").and_then(Value::as_str).unwrap_or_default();
                                thinking_text.insert(index, text.into());
                                thinking_signatures.insert(index, block.get("signature").and_then(Value::as_str).unwrap_or_default().into());
                                block_types.insert(index, kind.into());
                                yield ModelEvent::ThinkingStart;
                                if !text.is_empty() { yield ModelEvent::ThinkingDelta(text.into()); }
                            }
                            "redacted_thinking" => {
                                block_types.insert(index, kind.into());
                                let mut block = block.clone();
                                block["index"] = json!(index);
                                // Preserve the block's slot in the assistant part
                                // order even though it has no visible deltas.
                                yield ModelEvent::ThinkingStart;
                                yield ModelEvent::ProviderReplayState(
                                    crate::model::ProviderReplayState {
                                        provider_kind: "anthropic".into(),
                                        value: json!({"blocks": [block]}),
                                    },
                                );
                                yield ModelEvent::ThinkingEnd;
                            }
                            "tool_use" => {
                                let call_id = match required_string(block, "id") {
                                    Ok(call_id) => call_id,
                                    Err(error) => { terminal_error = Some(error); break; }
                                };
                                let name = match required_string(block, "name") {
                                    Ok(name) => name,
                                    Err(error) => { terminal_error = Some(error); break; }
                                };
                                saw_tool = true;
                                block_types.insert(index, kind.into());
                                yield ModelEvent::ToolCallStart {
                                    index,
                                    call_id: call_id.into(),
                                    name: name.into(),
                                };
                                if let Some(input) = block.get("input").filter(|input| input.as_object().is_some_and(|object| !object.is_empty())) {
                                    complete_tool_inputs.insert(index);
                                    yield ModelEvent::ToolCallArgumentsDelta { index, delta: input.to_string() };
                                }
                            }
                            _ => { block_types.insert(index, kind.into()); }
                        }
                    }
                    "content_block_delta" => {
                        let index = match required_u64(&value, "index") {
                            Ok(index) => index as usize,
                            Err(error) => { terminal_error = Some(error); break; }
                        };
                        let delta = value.get("delta").unwrap_or(&Value::Null);
                        let delta_kind = match required_string(delta, "type") {
                            Ok(kind) => kind,
                            Err(error) => { terminal_error = Some(error); break; }
                        };
                        let block_kind = match block_types.get(&index) {
                            Some(kind) => kind,
                            None => {
                                terminal_error = Some(Error::Protocol("Anthropic delta arrived before content_block_start".into()));
                                break;
                            }
                        };
                        if delta_kind == "input_json_delta" && complete_tool_inputs.contains(&index) {
                            terminal_error = Some(Error::Protocol("Anthropic emitted JSON deltas after a complete initial tool input".into()));
                            break;
                        }
                        let expected = match delta_kind {
                            "text_delta" => Some("text"),
                            "thinking_delta" | "signature_delta" => Some("thinking"),
                            "input_json_delta" => Some("tool_use"),
                            _ => None,
                        };
                        if expected.is_some_and(|expected| expected != block_kind) {
                            terminal_error = Some(Error::Protocol("Anthropic delta does not match its content block type".into()));
                            break;
                        }
                        match delta_kind {
                            "text_delta" => if let Some(text) = delta.get("text").and_then(Value::as_str) { yield ModelEvent::TextDelta(text.into()); },
                            "thinking_delta" => if let Some(text) = delta.get("thinking").and_then(Value::as_str) {
                                thinking_text.entry(index).or_default().push_str(text);
                                yield ModelEvent::ThinkingDelta(text.into());
                            },
                            "signature_delta" => if let Some(signature) = delta.get("signature").and_then(Value::as_str) {
                                thinking_signatures.entry(index).or_default().push_str(signature);
                            },
                            "input_json_delta" => if let Some(text) = delta.get("partial_json").and_then(Value::as_str) { yield ModelEvent::ToolCallArgumentsDelta { index, delta: text.into() }; },
                            _ => {}
                        }
                    }
                    "content_block_stop" => {
                        let index = match required_u64(&value, "index") {
                            Ok(index) => index as usize,
                            Err(error) => { terminal_error = Some(error); break; }
                        };
                        let kind = match block_types.remove(&index) {
                            Some(kind) => kind,
                            None => {
                                terminal_error = Some(Error::Protocol("Anthropic stopped an unknown or already closed content block".into()));
                                break;
                            }
                        };
                        for event in close_anthropic_block(index, &kind, &mut thinking_text, &mut thinking_signatures) {
                            yield event;
                        }
                    }
                    "message_delta" => {
                        if let Some(usage) = value.get("usage") {
                            merge_usage(final_usage.get_or_insert_default(), anthropic_usage(usage));
                        }
                        let stop_reason = value.pointer("/delta/stop_reason").and_then(Value::as_str);
                        if stop_reason == Some("model_context_window_exceeded") {
                            terminal_usage = final_usage;
                            terminal_error = Some(Error::Provider("Anthropic model_context_window_exceeded".into()));
                            break;
                        }
                        refused |= stop_reason == Some("refusal");
                        if refused && saw_tool {
                            terminal_usage = final_usage;
                            terminal_error = Some(Error::ProviderRefusal("Anthropic refused to execute tool calls".into()));
                            break;
                        }
                        finish = match stop_reason {
                            Some("tool_use") => Some(FinishReason::ToolUse),
                            Some("max_tokens") => Some(FinishReason::Length),
                            Some("end_turn" | "stop_sequence" | "pause_turn" | "refusal") => Some(FinishReason::Stop),
                            None => finish,
                            Some(_) => Some(if saw_tool { FinishReason::ToolUse } else { FinishReason::Stop }),
                        };
                    }
                    "message_stop" => {
                        for event in close_anthropic_blocks(&mut block_types, &mut thinking_text, &mut thinking_signatures) {
                            yield event;
                        }
                        if let Some(usage) = final_usage {
                            yield ModelEvent::Usage(usage);
                        }
                        let finish = match collapse_anthropic_finish(finish, saw_tool, refused) {
                            Ok(finish) => finish,
                            Err(error) => { terminal_error = Some(error); break; }
                        };
                        yield ModelEvent::Done(finish);
                        return;
                    }
                    _ => {}
                }
            }
            if let Some(error) = terminal_error {
                for event in close_anthropic_blocks(&mut block_types, &mut thinking_text, &mut thinking_signatures) {
                    yield event;
                }
                if let Some(usage) = terminal_usage {
                    yield ModelEvent::Usage(usage);
                }
                Err(error)?;
            }
            Err(Error::Provider("Anthropic stream ended without message_stop".into()))?;
        })
    }
}

/// Single close path for the Anthropic stream: every still-open content block
/// yields exactly one matching end. Used by `message_stop` and by every
/// terminal-error early return.
fn close_anthropic_blocks(
    block_types: &mut std::collections::BTreeMap<usize, String>,
    thinking_text: &mut std::collections::HashMap<usize, String>,
    thinking_signatures: &mut std::collections::HashMap<usize, String>,
) -> Vec<ModelEvent> {
    let mut events = Vec::new();
    for (index, kind) in std::mem::take(block_types) {
        events.extend(close_anthropic_block(
            index,
            &kind,
            thinking_text,
            thinking_signatures,
        ));
    }
    events
}

fn close_anthropic_block(
    index: usize,
    kind: &str,
    thinking_text: &mut std::collections::HashMap<usize, String>,
    thinking_signatures: &mut std::collections::HashMap<usize, String>,
) -> Vec<ModelEvent> {
    match kind {
        "text" => vec![ModelEvent::TextEnd],
        "thinking" => {
            let thinking = thinking_text.remove(&index).unwrap_or_default();
            let signature = thinking_signatures.remove(&index).unwrap_or_default();
            let block = json!({
                "index": index,
                "type": "thinking",
                "thinking": thinking,
                "signature": signature,
            });
            vec![
                ModelEvent::ThinkingEnd,
                ModelEvent::ProviderReplayState(crate::model::ProviderReplayState {
                    provider_kind: "anthropic".into(),
                    value: json!({"blocks": [block]}),
                }),
            ]
        }
        "tool_use" => vec![ModelEvent::ToolCallEnd { index }],
        _ => Vec::new(),
    }
}

/// Anthropic 要求 budget_tokens ≥1024 且严格小于 max_tokens。
const MIN_THINKING_BUDGET_TOKENS: u64 = 1024;

fn apply_model(body: &mut Value, model: &crate::model::ModelSpec) -> Result<()> {
    let object = body
        .as_object_mut()
        .ok_or_else(|| Error::Provider("Anthropic request body is not an object".into()))?;
    // Fast mode is a documented Messages API parameter (`speed: "fast"`);
    // unsupported models reject it instead of silently running at standard speed.
    // Latency is independent of reasoning, so a disabled reasoning axis keeps it.
    if model.latency == crate::model::ModelLatency::Fast {
        object.insert("speed".into(), json!("fast"));
    }
    if model.reasoning.explicitly_disabled {
        return Ok(());
    }
    if model.reasoning.enabled {
        if let Some(budget) = model.thinking_budget_tokens {
            // 显式预算优先于 effort 轴:固定 budget_tokens 时不再下发 output_config。
            object.insert(
                "thinking".into(),
                json!({"type":"enabled", "budget_tokens": budget, "display":"summarized"}),
            );
            validate_budget(budget, object.get("max_tokens").and_then(Value::as_u64))?;
            return Ok(());
        }
        object.insert(
            "thinking".into(),
            json!({"type":"adaptive", "display":"summarized"}),
        );
    }
    if let Some(effort) = model
        .reasoning
        .effort
        .as_deref()
        .filter(|_| model.reasoning.enabled)
    {
        // Anthropic documents low/medium/high/xhigh/max (higher levels are
        // model-dependent). `minimal` belongs to OpenAI's domain and must not
        // be sent as an invalid enum value.
        let effort = match effort {
            "low" | "medium" | "high" | "xhigh" | "max" => effort,
            "none" | "off" => return Ok(()),
            _ => {
                return Err(Error::Config(format!(
                    "unsupported Anthropic effort: {effort}; use one of {}",
                    crate::model::ANTHROPIC_EFFORT_OPTIONS.join(", ")
                )));
            }
        };
        object.insert("output_config".into(), json!({"effort":effort}));
    }
    Ok(())
}

/// Validates `output_config.effort` on the final body, just before sending. A
/// null `effort` inside an object is kept; a null `output_config` itself is
/// rejected rather than silently normalized.
fn validate_output_effort(body: &Value) -> Result<()> {
    let Some(output_config) = body.get("output_config") else {
        return Ok(());
    };
    let output_config = output_config.as_object().ok_or_else(|| {
        Error::Config(format!(
            "Anthropic output_config must be an object, got {}",
            super::json_type(output_config)
        ))
    })?;
    let Some(effort) = output_config.get("effort") else {
        return Ok(());
    };
    if effort.is_null() {
        return Ok(());
    }
    let effort = effort.as_str().ok_or_else(|| {
        Error::Config(format!(
            "Anthropic output_config.effort must be a string, got {}",
            super::json_type(effort)
        ))
    })?;
    if !crate::model::ANTHROPIC_EFFORT_OPTIONS.contains(&effort) {
        return Err(Error::Config(format!(
            "unsupported Anthropic effort: {effort}; use one of {}",
            crate::model::ANTHROPIC_EFFORT_OPTIONS.join(", ")
        )));
    }
    Ok(())
}

fn validate_thinking_budget(body: &Value) -> Result<()> {
    if body.pointer("/thinking/type").and_then(Value::as_str) != Some("enabled") {
        return Ok(());
    }
    let budget = body
        .pointer("/thinking/budget_tokens")
        .and_then(Value::as_u64)
        .ok_or_else(|| Error::Config("Anthropic thinking budget must be an integer".into()))?;
    validate_budget(budget, body.get("max_tokens").and_then(Value::as_u64))
}

fn validate_budget(budget: u64, max: Option<u64>) -> Result<()> {
    if budget < MIN_THINKING_BUDGET_TOKENS || budget >= max.unwrap_or_default() {
        return Err(Error::Config(
            "Anthropic thinking budget must be at least 1024 and less than max_tokens".into(),
        ));
    }
    Ok(())
}

fn merge_usage(total: &mut Usage, update: Usage) {
    merge_usage_field(&mut total.input_tokens, update.input_tokens);
    merge_usage_field(&mut total.context_input_tokens, update.context_input_tokens);
    merge_usage_field(&mut total.output_tokens, update.output_tokens);
    merge_usage_field(&mut total.total_tokens, update.total_tokens);
    merge_usage_field(&mut total.cache_read_tokens, update.cache_read_tokens);
    merge_usage_field(&mut total.cache_write_tokens, update.cache_write_tokens);
    merge_usage_field(&mut total.reasoning_tokens, update.reasoning_tokens);
    if let Some(request_tokens) = total
        .context_input_tokens
        .zip(total.output_tokens)
        .and_then(|(input, output)| input.checked_add(output))
    {
        total.total_tokens = Some(request_tokens);
    }
}

fn merge_usage_field(total: &mut Option<u64>, update: Option<u64>) {
    if let Some(update) = update {
        *total = Some(total.map_or(update, |current| current.max(update)));
    }
}

fn anthropic_messages(
    messages: &[ProjectedMessage],
    tools: &[crate::model::ToolDefinition],
) -> Result<Vec<Value>> {
    // Cursor compilation rejects dynamic tools colliding with a mode builtin.
    // Require its complete advertised definition too, not merely the name.
    let patch_advertised = tools
        .iter()
        .any(|tool| tool.name == "ApplyPatch" && tool.source == crate::model::ToolSource::Builtin);
    // A tool call is errored when its committed tool result is. One pass keeps
    // the assistant branch from rescanning history per call.
    let errored_call_ids: std::collections::HashSet<&str> = messages
        .iter()
        .filter_map(|message| match &message.content {
            ProjectedContent::ToolResult(result) if result.is_error => {
                Some(result.call_id.as_str())
            }
            _ => None,
        })
        .collect();
    let mut output = Vec::new();
    for message in messages {
        match &message.content {
            ProjectedContent::Parts(parts) => {
                let content = anthropic_parts(&message.role, parts)?;
                if !content.is_empty() {
                    push_anthropic(&mut output, anthropic_role(&message.role), content);
                }
            }
            ProjectedContent::ToolResult(result) => {
                let content = if result.provider_parts.is_empty() {
                    Value::String(result.text_view())
                } else {
                    Value::Array(anthropic_parts(&Role::User, &result.provider_parts)?)
                };
                // `is_error` is optional and defaults to false; only a failed
                // result carries the marker, so a successful result adds no
                // provider error metadata.
                let mut block = json!({
                    "type": "tool_result",
                    "tool_use_id": result.call_id,
                    "content": content,
                });
                if result.is_error {
                    block["is_error"] = json!(true);
                }
                push_anthropic(&mut output, "user", vec![block]);
            }
            ProjectedContent::Assistant {
                text,
                replay_state,
                calls,
                parts,
                reasoning,
                anthropic_native_content,
                ..
            } => {
                let native_blocks = anthropic_native_content
                    .as_deref()
                    .map(serde_json::from_str::<Value>)
                    .transpose()
                    .map_err(|error| {
                        Error::Protocol(format!(
                            "Anthropic native content is not valid JSON: {error}"
                        ))
                    })?
                    .and_then(|value| value.as_array().cloned());
                let content = if let Some(blocks) = native_blocks {
                    blocks
                } else if !parts.is_empty() {
                    let mut content = Vec::new();
                    for part in parts {
                        match part {
                            crate::model::AssistantPart::Reasoning(reasoning) => {
                                content.push(anthropic_reasoning_block(reasoning));
                            }
                            crate::model::AssistantPart::Text { text } => {
                                if !text.is_empty() {
                                    content.push(json!({"type": "text", "text": text}));
                                }
                            }
                            crate::model::AssistantPart::ToolCall(call) => {
                                content.push(anthropic_tool_use(
                                    call,
                                    patch_advertised,
                                    errored_call_ids.contains(call.call_id.as_str()),
                                )?);
                            }
                        }
                    }
                    content
                } else {
                    let mut content = Vec::new();
                    if let Some(blocks) = replay_state
                        .as_ref()
                        .filter(|state| state.provider_kind == "anthropic")
                        .and_then(|state| state.value.get("blocks"))
                        .and_then(Value::as_array)
                    {
                        content.extend(blocks.iter().cloned());
                    } else {
                        content.extend(reasoning.iter().map(anthropic_reasoning_block));
                    }
                    if !text.is_empty() {
                        content.push(json!({"type": "text", "text": text}));
                    }
                    content.extend(
                        calls
                            .iter()
                            .map(|call| {
                                anthropic_tool_use(
                                    call,
                                    patch_advertised,
                                    errored_call_ids.contains(call.call_id.as_str()),
                                )
                            })
                            .collect::<Result<Vec<_>>>()?,
                    );
                    content
                };
                if !content.is_empty() {
                    push_anthropic(&mut output, "assistant", content);
                }
            }
        }
    }
    Ok(output)
}

fn anthropic_reasoning_block(part: &crate::model::ReasoningPart) -> Value {
    if part.redacted {
        return json!({
            "type": "redacted_thinking",
            "data": part.redacted_data.clone().unwrap_or_default(),
        });
    }
    let mut block = json!({
        "type": "thinking",
        "thinking": part.text,
    });
    if let Some(signature) = &part.signature {
        block["signature"] = json!(signature);
    }
    block
}

fn anthropic_tool_use(
    call: &crate::model::ToolCallContent,
    patch_advertised: bool,
    errored: bool,
) -> Result<Value> {
    let input = match call.raw_arguments.as_deref() {
        Some(raw) if patch_advertised && call.name == "ApplyPatch" => {
            // Anthropic requires an object; this is a wire adapter, not a
            // change to the persisted execution text.
            json!({"patch": raw})
        }
        Some(raw) => match serde_json::from_str::<Value>(raw) {
            Ok(value @ Value::Object(_)) => value,
            _ if errored => json!({}),
            _ => return Err(unrepresentable_anthropic_input(call)),
        },
        None => match &call.arguments {
            Value::String(text) if patch_advertised && call.name == "ApplyPatch" => {
                json!({"patch": text})
            }
            Value::String(_) if errored => {
                // Non-AP tools reject nonobject parameters before exec.
                // Preserve their previous {} history input only for a
                // committed error, not as a blanket raw-text fallback.
                json!({})
            }
            value => value.clone(),
        },
    };
    if !input.is_object() {
        return Err(unrepresentable_anthropic_input(call));
    }
    Ok(json!({
        "type": "tool_use",
        "id": call.call_id,
        "name": call.name,
        "input": input,
    }))
}

fn unrepresentable_anthropic_input(call: &crate::model::ToolCallContent) -> Error {
    Error::ProviderStatus {
        status: axum::http::StatusCode::BAD_REQUEST,
        message: format!(
            "Anthropic cannot represent history tool arguments for tool {:?} (call_id {:?}): tool_use.input must be a JSON object",
            call.name, call.call_id
        ),
    }
}

fn anthropic_parts(role: &Role, parts: &[ContentPart]) -> Result<Vec<Value>> {
    parts
        .iter()
        .filter_map(|part| match part {
            ContentPart::Text { text } if text.is_empty() => None,
            ContentPart::Text { text } => Some(Ok(json!({"type":"text", "text":text}))),
            ContentPart::Image { mime_type, data } if *role == Role::User => Some(Ok(json!({
                "type":"image",
                "source":{
                    "type":"base64",
                    "media_type":mime_type,
                    "data":STANDARD.encode(data),
                },
            }))),
            ContentPart::Image { .. } => Some(Err(Error::Protocol(
                "Anthropic only accepts images in user messages".into(),
            ))),
        })
        .collect()
}

fn push_anthropic(output: &mut Vec<Value>, role: &str, mut content: Vec<Value>) {
    if let Some(last) = output
        .last_mut()
        .filter(|last| last.get("role").and_then(Value::as_str) == Some(role))
    {
        if let Some(existing) = last.get_mut("content").and_then(Value::as_array_mut) {
            existing.append(&mut content);
            return;
        }
    }
    output.push(json!({"role":role, "content":content}));
}

fn anthropic_role(role: &Role) -> &'static str {
    match role {
        Role::System => "user",
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::Tool => "user",
    }
}

fn required_string<'a>(value: &'a Value, name: &str) -> Result<&'a str> {
    value
        .get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| Error::Provider(format!("Anthropic event is missing {name}")))
}

fn required_u64(value: &Value, name: &str) -> Result<u64> {
    value
        .get(name)
        .and_then(Value::as_u64)
        .ok_or_else(|| Error::Provider(format!("Anthropic event is missing {name}")))
}

fn anthropic_usage(value: &Value) -> Usage {
    let input_tokens = value.get("input_tokens").and_then(Value::as_u64);
    let cache_read_tokens = value.get("cache_read_input_tokens").and_then(Value::as_u64);
    let cache_write_tokens = value
        .get("cache_creation_input_tokens")
        .and_then(Value::as_u64);
    let context_input_tokens = input_tokens.map(|input| {
        input
            .saturating_add(cache_read_tokens.unwrap_or_default())
            .saturating_add(cache_write_tokens.unwrap_or_default())
    });
    Usage {
        input_tokens,
        context_input_tokens,
        output_tokens: value.get("output_tokens").and_then(Value::as_u64),
        total_tokens: value.get("total_tokens").and_then(Value::as_u64),
        cache_read_tokens,
        cache_write_tokens,
        reasoning_tokens: value
            .pointer("/output_tokens_details/thinking_tokens")
            .and_then(Value::as_u64),
    }
}

/// Collapses the reported stop reason against the blocks actually streamed.
/// Observed tool calls outrank an ordinary stop, because Anthropic reports
/// `end_turn` alongside `tool_use`. A refusal wins over both: tool blocks beside
/// a refusal must not run, so return a typed refusal instead of retrying.
fn collapse_anthropic_finish(
    finish: Option<FinishReason>,
    saw_tool: bool,
    refused: bool,
) -> Result<FinishReason> {
    Ok(match finish {
        Some(FinishReason::Length) => FinishReason::Length,
        _ if refused && saw_tool => {
            return Err(Error::ProviderRefusal(
                "Anthropic refused to execute tool calls".into(),
            ));
        }
        _ if refused => FinishReason::Stop,
        _ if saw_tool => FinishReason::ToolUse,
        Some(finish) => finish,
        None => FinishReason::Stop,
    })
}

#[cfg(test)]
#[path = "../tests/unit/provider/anthropic.rs"]
mod tests;
