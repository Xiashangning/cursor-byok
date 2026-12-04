//! Implements the OpenAI Responses provider adapter.
use async_stream::try_stream;
use base64::{engine::general_purpose::STANDARD, Engine};
use futures_util::StreamExt;
use serde_json::{json, Map, Value};

use crate::{
    config::ProviderConfig,
    model::{
        ContentPart, ModelInvocation, ModelLatency, ProjectedContent, ProjectedMessage, Role, Usage,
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
struct ResponseToolState {
    call_id: Option<String>,
    name: Option<String>,
    arguments: String,
    emitted_arguments: usize,
    started: bool,
    ended: bool,
}

enum ResponseToolArguments<'a> {
    None,
    Delta(&'a str),
    Snapshot(&'a str),
}

pub struct OpenAiResponsesProvider {
    client: reqwest::Client,
    config: ProviderConfig,
    recorder: Option<CallRecorder>,
}

impl OpenAiResponsesProvider {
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

impl Provider for OpenAiResponsesProvider {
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
            let input = responses_input(&request.history)?;
            let mut body = json!({
                "model": request.model.model_id, "input": input, "stream": true,
                "instructions": request.prompt.instructions,
                "include": ["reasoning.encrypted_content"],
                // Full history is replayed on every turn and encrypted reasoning
                // is requested, so the documented stateless mode applies. The
                // default (true) would retain responses upstream for 30 days.
                "store": false
            });
            if !request.prompt.tools.is_empty() {
                body["tools"] = json!(request.prompt.tools.iter().map(|tool| json!({
                    "type":"function", "name":tool.name, "description":tool.description,
                    "parameters":tool.provider_parameters(), "strict":false
                })).collect::<Vec<_>>());
            }
            apply_model(&mut body, &request.model, config.max_output_tokens)?;
            merge_extra_params(&mut body, &request.model.extra_params)?;
            super::apply_request_overrides(&mut body, &request.model, super::FastTierField::ServiceTier);
            validate_effort_body(&body)?;
            super::validate_output_tokens(&body, "max_output_tokens", super::output_token_limit(request.model.max_output_tokens, config.max_output_tokens))?;
            apply_openai_prompt_cache_key(&mut body, &request.model.model_id, &conversation_id)?;
            let request_headers = recorded_headers(&config, &[("content-type", "application/json")]);
            let request = client.post(&config.request_url)
                .bearer_auth(&config.api_key).headers(config.custom_headers.clone()).json(&body);
            let source = http_stream(
                "OpenAI Responses",
                request,
                request_headers,
                body,
                cancellation.clone(),
                recorder.clone(),
            );
            futures_util::pin_mut!(source);
            let mut text_open = false;
            let mut texts = std::collections::BTreeMap::new();
            let mut text_index = None;
            let mut text_items = std::collections::BTreeSet::<Option<u64>>::new();
            let mut thinking_open = false;
            let mut thinking_index = None;
            let mut thinking_items = std::collections::BTreeSet::<Option<u64>>::new();
            let mut tools = std::collections::BTreeMap::<usize, ResponseToolState>::new();
            let mut replay_items = std::collections::BTreeMap::<usize, Value>::new();
            let mut response_metadata_sent = false;
            let mut saw_tool = false;
            let mut terminal_error: Option<Error> = None;
            loop {
                let event = source.next().await;
                let Some(event) = event else { break };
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
                        // Responses items close according to the adapter's
                        // interleaved output-index state, not transport state.
                        for event in close_response_blocks(
                            &mut text_open,
                            &mut thinking_open,
                            &mut tools,
                        ) {
                            yield event;
                        }
                        return;
                    }
                    HttpEvent::Sse { event, data } => (event, data),
                };
                if data == "[DONE]" { break; }
                let value: Value = match serde_json::from_str(&data) {
                    Ok(value) => value,
                    Err(error) => {
                        terminal_error = Some(error.into());
                        break;
                    }
                };
                if let Some(error) = provider_event_error("OpenAI Responses", &value) {
                    terminal_error = Some(error);
                    break;
                }
                if !response_metadata_sent {
                    if let Some(response) = value
                        .get("response")
                        .filter(|response| response.is_object())
                    {
                        let id = response.get("id").and_then(Value::as_str).unwrap_or_default();
                        let model = response.get("model").and_then(Value::as_str).unwrap_or_default();
                        let created = response
                            .get("created_at")
                            .and_then(Value::as_i64)
                            .unwrap_or_default();
                        if !id.is_empty() || !model.is_empty() || created != 0 {
                            response_metadata_sent = true;
                            yield ModelEvent::ResponseMetadata {
                                id: id.into(),
                                model: model.into(),
                                created_at: created,
                            };
                        }
                    }
                }
                let kind = value.get("type").and_then(Value::as_str).unwrap_or(&event_name);
                match kind {
                    "response.output_text.delta" | "response.refusal.delta" => {
                        if let Err(error) = validate_optional_output_index(&value) {
                            terminal_error = Some(error);
                            break;
                        }
                        let adopting = text_index.is_none();
                        let text = enter_response_text_item(&value, &mut text_index, &mut texts);
                        let key = text_index;
                        if adopting && key.is_some() { text_items.remove(&None); }
                        text_items.insert(key);
                        if thinking_items.is_empty() && thinking_open {
                            thinking_open = false;
                            yield ModelEvent::ThinkingEnd;
                        }
                        if !text_open { text_open = true; yield ModelEvent::TextStart; }
                        if let Some(delta) = value.get("delta").and_then(Value::as_str) {
                            text.push_str(delta);
                            yield ModelEvent::TextDelta(delta.into());
                        }
                    }
                    "response.output_text.done" | "response.refusal.done" => {
                        if let Err(error) = validate_optional_output_index(&value) {
                            terminal_error = Some(error);
                            break;
                        }
                        let adopting = text_index.is_none();
                        let text = enter_response_text_item(&value, &mut text_index, &mut texts);
                        let key = text_index;
                        if adopting && key.is_some() { text_items.remove(&None); }
                        text_items.remove(&key);
                        if let Some(final_text) = value.get("text").or_else(|| value.get("refusal")).and_then(Value::as_str) {
                            for event in reconcile_response_text(&mut text_open, text, final_text) { yield event; }
                        }
                        if text_items.is_empty() && text_open { text_open = false; yield ModelEvent::TextEnd; }
                    }
                    "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                        let adopting = thinking_index.is_none();
                        let key = match response_thinking_key(&value, &mut thinking_index) {
                            Ok(key) => key,
                            Err(error) => { terminal_error = Some(error); break; }
                        };
                        if adopting && key.is_some() { thinking_items.remove(&None); }
                        thinking_items.insert(key);
                        if !thinking_open { thinking_open = true; yield ModelEvent::ThinkingStart; }
                        if let Some(delta) = value.get("delta").and_then(Value::as_str) { yield ModelEvent::ThinkingDelta(delta.into()); }
                    }
                    "response.reasoning_summary_text.done" | "response.reasoning_text.done" => {
                        let adopting = thinking_index.is_none();
                        let key = match response_thinking_key(&value, &mut thinking_index) {
                            Ok(key) => key,
                            Err(error) => { terminal_error = Some(error); break; }
                        };
                        if adopting && key.is_some() { thinking_items.remove(&None); }
                        thinking_items.remove(&key);
                        if thinking_items.is_empty() && thinking_open {
                            thinking_open = false;
                            yield ModelEvent::ThinkingEnd;
                        }
                    }
                    "response.output_item.added" => {
                        let item = value.get("item").unwrap_or(&Value::Null);
                        if item.get("type").and_then(Value::as_str) == Some("function_call") {
                            let index = match required_u64(&value, "output_index") {
                                Ok(index) => index as usize,
                                Err(error) => { terminal_error = Some(error); break; }
                            };
                            saw_tool = true;
                            let arguments = item.get("arguments").and_then(Value::as_str)
                                .map_or(ResponseToolArguments::None, ResponseToolArguments::Snapshot);
                            match update_response_tool(index, item, arguments, false, &mut tools) {
                                Ok(events) => for event in events { yield event; },
                                Err(error) => { terminal_error = Some(error); break; }
                            }
                        }
                    }
                    "response.output_item.done" => {
                        let item = value.get("item").unwrap_or(&Value::Null);
                        match item.get("type").and_then(Value::as_str) {
                            Some("reasoning") => {
                                let index = match required_u64(&value, "output_index") {
                                    Ok(index) => index as usize,
                                    Err(error) => { terminal_error = Some(error); break; }
                                };
                                let key = Some(index as u64);
                                if thinking_index.is_none() { thinking_items.remove(&None); }
                                thinking_index = key;
                                thinking_items.remove(&key);
                                if thinking_items.is_empty() && thinking_open {
                                    thinking_open = false;
                                    yield ModelEvent::ThinkingEnd;
                                }
                                replay_items.insert(index, item.clone());
                            }
                            Some("message") => {
                                let index = match required_u64(&value, "output_index") {
                                    Ok(index) => index as usize,
                                    Err(error) => { terminal_error = Some(error); break; }
                                };
                                let replay = match response_message_replay(item) {
                                    Ok(replay) => replay,
                                    Err(error) => { terminal_error = Some(error); break; }
                                };
                                replay_items.insert(index, replay);
                                let adopting = text_index.is_none();
                                let text = enter_response_text_item(&value, &mut text_index, &mut texts);
                                let key = text_index;
                                if adopting && key.is_some() { text_items.remove(&None); }
                                text_items.remove(&key);
                                if let Some(final_text) = response_item_text(item) {
                                    for event in reconcile_response_text(&mut text_open, text, &final_text) { yield event; }
                                }
                                if text_items.is_empty() && text_open { text_open = false; yield ModelEvent::TextEnd; }
                            }
                            Some("function_call") => {
                                let index = match required_u64(&value, "output_index") {
                                    Ok(index) => index as usize,
                                    Err(error) => { terminal_error = Some(error); break; }
                                };
                                saw_tool = true;
                                let arguments = item
                                    .get("arguments")
                                    .and_then(Value::as_str)
                                    .map_or(ResponseToolArguments::None, ResponseToolArguments::Snapshot);
                                match update_response_tool(index, item, arguments, true, &mut tools) {
                                    Ok(events) => for event in events { yield event; },
                                    Err(error) => { terminal_error = Some(error); break; }
                                }
                            }
                            _ => {}
                        }
                    }
                    "response.function_call_arguments.delta" => {
                        let index = match required_u64(&value, "output_index") {
                            Ok(index) => index as usize,
                            Err(error) => { terminal_error = Some(error); break; }
                        };
                        if let Some(delta) = value.get("delta").and_then(Value::as_str) {
                            if !tools.contains_key(&index) {
                                terminal_error = Some(Error::Protocol(
                                    "OpenAI Responses function call arguments reference an unknown output index".into(),
                                ));
                                break;
                            }
                            saw_tool = true;
                            match update_response_tool(index, &Value::Null, ResponseToolArguments::Delta(delta), false, &mut tools) {
                                Ok(events) => for event in events { yield event; },
                                Err(error) => { terminal_error = Some(error); break; }
                            }
                        }
                    }
                    "response.function_call_arguments.done" => {
                        let index = match required_u64(&value, "output_index") {
                            Ok(index) => index as usize,
                            Err(error) => { terminal_error = Some(error); break; }
                        };
                        if !tools.contains_key(&index) {
                            terminal_error = Some(Error::Protocol(
                                "OpenAI Responses function call arguments reference an unknown output index".into(),
                            ));
                            break;
                        }
                        let snapshot = value
                            .get("arguments")
                            .and_then(Value::as_str)
                            .filter(|arguments| !arguments.is_empty());
                        // An empty/absent snapshot is not terminal: the official
                        // schema allows it and `output_item.done` may still carry
                        // the complete arguments. Only a non-empty snapshot closes
                        // the call here; the `ended` guard rejects later appends.
                        let done = snapshot.is_some();
                        let arguments = snapshot
                            .map_or(ResponseToolArguments::None, ResponseToolArguments::Snapshot);
                        match update_response_tool(index, &Value::Null, arguments, done, &mut tools) {
                            Ok(events) => for event in events { yield event; },
                            Err(error) => { terminal_error = Some(error); break; }
                        }
                    }
                    "response.completed" => {
                        if let Some(usage) = value.pointer("/response/usage") { yield ModelEvent::Usage(responses_usage(usage)); }
                        for event in close_response_blocks(&mut text_open, &mut thinking_open, &mut tools) {
                            yield event;
                        }
                        if tools.values().any(|tool| !tool.started) {
                            Err(Error::Provider("OpenAI Responses completed with incomplete tool metadata".into()))?;
                        }
                        capture_response_replay(&value, &mut replay_items)?;
                        if let Some(event) = responses_replay_event(std::mem::take(&mut replay_items)) {
                            yield event;
                        }
                        yield ModelEvent::Done(if saw_tool { FinishReason::ToolUse } else { FinishReason::Stop });
                        return;
                    }
                    "response.incomplete" => {
                        if let Some(usage) = value.pointer("/response/usage") { yield ModelEvent::Usage(responses_usage(usage)); }
                        for event in close_response_blocks(&mut text_open, &mut thinking_open, &mut tools) {
                            yield event;
                        }
                        let reason = value.pointer("/response/incomplete_details/reason").and_then(Value::as_str)
                            .ok_or_else(|| Error::Provider("OpenAI Responses incomplete response is missing reason".into()))?;
                        match reason {
                            "max_output_tokens" => {
                                capture_response_replay(&value, &mut replay_items)?;
                                if let Some(event) = responses_replay_event(std::mem::take(&mut replay_items)) {
                                    yield event;
                                }
                                yield ModelEvent::Done(FinishReason::Length);
                            }
                            "content_filter" => Err(Error::ProviderRefusal("OpenAI Responses content filter stopped the response".into()))?,
                            reason => Err(Error::Provider(format!("OpenAI Responses incomplete: {reason}")))?,
                        }
                        return;
                    }
                    _ => {}
                }
            }
            for event in close_response_blocks(&mut text_open, &mut thinking_open, &mut tools) {
                yield event;
            }
            Err(terminal_error.unwrap_or_else(|| Error::Provider("OpenAI Responses stream ended without response.completed or response.incomplete".into())))?;
        })
    }
}

/// One replay event per completed response; an empty map means the response
/// carried no replayable reasoning or message items.
fn responses_replay_event(items: std::collections::BTreeMap<usize, Value>) -> Option<ModelEvent> {
    if items.is_empty() {
        return None;
    }
    Some(ModelEvent::ProviderReplayState(
        crate::model::ProviderReplayState {
            provider_kind: "openai_responses".into(),
            value: json!({"items": items.into_values().collect::<Vec<_>>()}),
        },
    ))
}

fn capture_response_replay(
    value: &Value,
    items: &mut std::collections::BTreeMap<usize, Value>,
) -> Result<()> {
    if let Some(output) = value.pointer("/response/output").and_then(Value::as_array) {
        for (index, item) in output.iter().enumerate() {
            match item.get("type").and_then(Value::as_str) {
                Some("reasoning") => {
                    items.insert(index, item.clone());
                }
                Some("message") => {
                    items.insert(index, response_message_replay(item)?);
                }
                _ => {}
            }
        }
    }
    Ok(())
}

/// The supported EasyInputMessage schema accepts string assistant content and
/// phase="commentary"|"final_answer". Keep phases per output message, not in
/// the reasoning item or a new canonical shadow field.
fn response_message_input(item: &Value) -> Result<Value> {
    let text = item
        .get("content")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| response_item_text(item))
        .ok_or_else(|| Error::Protocol("Responses assistant replay is missing content".into()))?;
    let mut input = json!({"type":"message", "role":"assistant", "content":text});
    if let Some(phase) = item.get("phase").filter(|phase| !phase.is_null()) {
        if !matches!(phase.as_str(), Some("commentary" | "final_answer")) {
            return Err(Error::Protocol(
                "Responses assistant phase must be commentary or final_answer".into(),
            ));
        }
        input["phase"] = phase.clone();
    }
    Ok(input)
}

/// Replay items also preserve the explicit-null phase so `response_info` can
/// carry the wire tri-state. Provider input is built by
/// `response_message_input`, which drops null again.
fn response_message_replay(item: &Value) -> Result<Value> {
    let mut replay = response_message_input(item)?;
    if item.get("phase").is_some_and(Value::is_null) {
        replay["phase"] = Value::Null;
    }
    Ok(replay)
}

fn response_item_text(item: &Value) -> Option<String> {
    let text = item
        .get("content")?
        .as_array()?
        .iter()
        .filter_map(|part| match part.get("type").and_then(Value::as_str) {
            Some("output_text") => part.get("text").and_then(Value::as_str),
            Some("refusal") => part.get("refusal").and_then(Value::as_str),
            _ => None,
        })
        .collect::<String>();
    Some(text)
}

/// Scopes the streamed text accumulator to one output item. Terminal reports
/// reconcile only against deltas of the same item; interleaved items and late
/// reports for an earlier item must still see their own baseline, or the whole
/// text replays as a delta.
fn enter_response_text_item<'a>(
    value: &Value,
    current: &mut Option<u64>,
    streamed: &'a mut std::collections::BTreeMap<Option<u64>, String>,
) -> &'a mut String {
    if let Some(index) = value.get("output_index").and_then(Value::as_u64) {
        // The first explicit index identifies any prefix that arrived unindexed.
        if current.is_none() {
            if let Some(prefix) = streamed.remove(&None) {
                streamed.insert(Some(index), prefix);
            }
        }
        *current = Some(index);
    }
    streamed.entry(*current).or_default()
}

fn reconcile_response_text(
    open: &mut bool,
    streamed: &mut String,
    final_text: &str,
) -> Vec<ModelEvent> {
    let mut events = Vec::new();
    if final_text.starts_with(streamed.as_str()) && final_text.len() > streamed.len() {
        if !*open {
            *open = true;
            events.push(ModelEvent::TextStart);
        }
        let suffix = &final_text[streamed.len()..];
        streamed.push_str(suffix);
        events.push(ModelEvent::TextDelta(suffix.into()));
    }
    events
}

/// Single close path for the Responses stream: every started text, thinking,
/// or tool block yields exactly one matching end. Shared by `response.completed`,
/// `response.incomplete`, EOF, and every terminal-error early return.
fn close_response_blocks(
    text_open: &mut bool,
    thinking_open: &mut bool,
    tools: &mut std::collections::BTreeMap<usize, ResponseToolState>,
) -> Vec<ModelEvent> {
    let mut events = Vec::new();
    if *thinking_open {
        *thinking_open = false;
        events.push(ModelEvent::ThinkingEnd);
    }
    if *text_open {
        *text_open = false;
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

fn update_response_tool(
    index: usize,
    item: &Value,
    arguments: ResponseToolArguments<'_>,
    done: bool,
    tools: &mut std::collections::BTreeMap<usize, ResponseToolState>,
) -> Result<Vec<ModelEvent>> {
    let tool = tools.entry(index).or_default();
    if let Some(call_id) = item.get("call_id").and_then(Value::as_str) {
        set_response_tool_identity(&mut tool.call_id, call_id)?;
    }
    if let Some(name) = item.get("name").and_then(Value::as_str) {
        set_response_tool_identity(&mut tool.name, name)?;
    }
    if tool.ended {
        // `arguments.done` or `output_item.done` already closed this call.
        // A duplicate terminal report is idempotent, but new arguments would
        // emit a delta after `ToolCallEnd`; reject them instead.
        let continued = match &arguments {
            ResponseToolArguments::None => false,
            ResponseToolArguments::Delta(delta) => !delta.is_empty(),
            ResponseToolArguments::Snapshot(snapshot) => {
                snapshot.starts_with(&tool.arguments) && snapshot.len() > tool.arguments.len()
            }
        };
        if continued {
            return Err(Error::Protocol(
                "OpenAI Responses function call arguments continued after the call ended".into(),
            ));
        }
    }
    match arguments {
        ResponseToolArguments::None => {}
        ResponseToolArguments::Delta(delta) => tool.arguments.push_str(delta),
        ResponseToolArguments::Snapshot(snapshot) if snapshot == tool.arguments => {}
        ResponseToolArguments::Snapshot(snapshot) if snapshot.starts_with(&tool.arguments) => {
            tool.arguments.push_str(&snapshot[tool.arguments.len()..]);
        }
        ResponseToolArguments::Snapshot(_) => {
            return Err(Error::Provider(
                "OpenAI Responses final tool arguments do not match streamed arguments".into(),
            ));
        }
    }

    let mut events = Vec::new();
    if !tool.started {
        if let (Some(call_id), Some(name)) = (&tool.call_id, &tool.name) {
            tool.started = true;
            events.push(ModelEvent::ToolCallStart {
                index,
                call_id: call_id.clone(),
                name: name.clone(),
            });
        }
    }
    if tool.started && tool.emitted_arguments < tool.arguments.len() {
        let delta = tool.arguments[tool.emitted_arguments..].to_string();
        tool.emitted_arguments = tool.arguments.len();
        events.push(ModelEvent::ToolCallArgumentsDelta { index, delta });
    }
    if done && !tool.ended {
        if !tool.started {
            return Err(Error::Provider(
                "OpenAI Responses function call is missing call_id or name".into(),
            ));
        }
        tool.ended = true;
        events.push(ModelEvent::ToolCallEnd { index });
    }
    Ok(events)
}

fn set_response_tool_identity(target: &mut Option<String>, value: &str) -> Result<()> {
    match target {
        Some(existing) if existing != value => Err(Error::Protocol(
            "OpenAI Responses changed the call_id or name of an existing output index".into(),
        )),
        Some(_) => Ok(()),
        None => {
            *target = Some(value.into());
            Ok(())
        }
    }
}

fn validate_optional_output_index(value: &Value) -> Result<()> {
    match value.get("output_index") {
        None | Some(Value::Null) => Ok(()),
        Some(index) if index.as_u64().is_some() => Ok(()),
        Some(_) => Err(Error::Protocol(
            "OpenAI Responses event has an invalid output_index".into(),
        )),
    }
}

fn response_thinking_key(value: &Value, current: &mut Option<u64>) -> Result<Option<u64>> {
    match value.get("output_index") {
        None | Some(Value::Null) => Ok(*current),
        Some(index) => {
            let index = index.as_u64().ok_or_else(|| {
                Error::Protocol("OpenAI Responses event has an invalid output_index".into())
            })?;
            *current = Some(index);
            Ok(Some(index))
        }
    }
}

fn validate_effort_body(body: &Value) -> Result<()> {
    let Some(reasoning) = body.get("reasoning") else {
        return Ok(());
    };
    // `reasoning` and `reasoning.effort` are Optional in the Responses API.
    // Explicit null is the documented "not set" value; retain it in the body.
    if reasoning.is_null() {
        return Ok(());
    }
    let Some(object) = reasoning.as_object() else {
        return Err(Error::Config(format!(
            "OpenAI reasoning must be an object, got {}",
            super::json_type(reasoning)
        )));
    };
    let Some(value) = object.get("effort") else {
        return Ok(());
    };
    if value.is_null() {
        return Ok(());
    }
    let Some(effort) = value.as_str() else {
        return Err(Error::Config(format!(
            "OpenAI reasoning.effort must be a string, got {}",
            super::json_type(value)
        )));
    };
    super::openai_chat::validate_effort_value(effort)
}

fn apply_model(
    body: &mut Value,
    model: &crate::model::ModelSpec,
    route_max_output_tokens: Option<u64>,
) -> Result<()> {
    let object = body
        .as_object_mut()
        .ok_or_else(|| Error::Provider("OpenAI Responses request body is not an object".into()))?;
    if let Some(max) = super::output_token_limit(model.max_output_tokens, route_max_output_tokens) {
        object.insert("max_output_tokens".into(), json!(max));
    }
    if model.reasoning.enabled || model.reasoning.effort.is_some() {
        let mut reasoning = Map::new();
        reasoning.insert("summary".into(), json!("auto"));
        if let Some(effort) = &model.reasoning.effort {
            reasoning.insert("effort".into(), json!(effort));
        }
        object.insert("reasoning".into(), Value::Object(reasoning));
    }
    if model.latency == ModelLatency::Fast {
        object.insert("service_tier".into(), json!("fast"));
    }
    Ok(())
}

fn responses_input(messages: &[ProjectedMessage]) -> Result<Vec<Value>> {
    let mut input = Vec::new();
    for message in messages {
        match &message.content {
            ProjectedContent::Parts(parts) => {
                push_responses_parts(&mut input, &message.role, parts)?
            }
            ProjectedContent::ToolResult(result) => {
                let output = if result.provider_parts.is_empty() {
                    Value::String(result.text_view())
                } else {
                    Value::Array(responses_content(&result.provider_parts, "input_text")?)
                };
                input.push(json!({
                    "type": "function_call_output",
                    "call_id": result.call_id,
                    "output": output,
                }));
            }
            ProjectedContent::Assistant {
                text,
                replay_state,
                calls,
                parts,
                reasoning,
                openai_phase,
                ..
            } => {
                if !parts.is_empty() {
                    for part in parts {
                        match part {
                            crate::model::AssistantPart::Text { text } => {
                                push_responses_text(&mut input, &message.role, text, openai_phase);
                            }
                            crate::model::AssistantPart::Reasoning(reasoning) => {
                                if let Some(item) = responses_reasoning_input(reasoning)? {
                                    input.push(item);
                                }
                            }
                            crate::model::AssistantPart::ToolCall(call) => {
                                input.push(json!({
                                    "type": "function_call",
                                    "call_id": call.call_id,
                                    "name": call.name,
                                    "arguments": call.arguments_text()?,
                                }));
                            }
                        }
                    }
                    continue;
                }
                let mut replay_has_messages = false;
                let mut replay_present = false;
                if let Some(state) = replay_state
                    .as_ref()
                    .filter(|state| state.provider_kind == "openai_responses")
                {
                    replay_present = true;
                    let items = state
                        .value
                        .get("items")
                        .and_then(Value::as_array)
                        .ok_or_else(|| {
                            Error::Protocol("OpenAI Responses replay state is missing items".into())
                        })?;
                    replay_has_messages = items
                        .iter()
                        .any(|item| item.get("type").and_then(Value::as_str) == Some("message"));
                    input.extend(
                        items
                            .iter()
                            .map(response_replay_input)
                            .collect::<Result<Vec<_>>>()?,
                    );
                }
                // The runtime omits `assistant_part_order` for bucketed
                // assistant content, so `parts` stays empty while the redacted
                // reasoning item still arrives in `reasoning`. Replay state is
                // the other carrier; never emit both.
                if !replay_present {
                    for reasoning in reasoning {
                        if let Some(item) = responses_reasoning_input(reasoning)? {
                            input.push(item);
                        }
                    }
                }
                if !replay_has_messages {
                    push_responses_text(&mut input, &message.role, text, openai_phase);
                }
                for call in calls {
                    input.push(json!({
                        "type": "function_call",
                        "call_id": call.call_id,
                        "name": call.name,
                        "arguments": call.arguments_text()?,
                    }));
                }
            }
        }
    }
    Ok(input)
}

/// Redacted reasoning carries an opaque Responses item. A plain thinking part
/// without that opaque item cannot be replayed as a Responses reasoning item,
/// so it is omitted instead of being invented.
fn responses_reasoning_input(reasoning: &crate::model::ReasoningPart) -> Result<Option<Value>> {
    if !reasoning.redacted {
        return Ok(None);
    }
    let Some(data) = reasoning.redacted_data.as_deref() else {
        return Ok(None);
    };
    let Ok(item) = serde_json::from_str::<Value>(data) else {
        // Foreign provider private state is not a Responses item; model-switch
        // clearing owns removal, and an unparsable value is not invented here.
        return Ok(None);
    };
    if item.get("type").and_then(Value::as_str) != Some("reasoning") {
        return Ok(None);
    }
    Ok(Some(response_replay_input(&item)?))
}

fn response_replay_input(item: &Value) -> Result<Value> {
    if item.get("type").and_then(Value::as_str) == Some("message") {
        return response_message_input(item);
    }
    let source = item
        .as_object()
        .filter(|object| object.get("type").and_then(Value::as_str) == Some("reasoning"))
        .ok_or_else(|| {
            Error::Protocol("OpenAI Responses replay state contains a non-reasoning item".into())
        })?;
    let mut projected = Map::new();
    projected.insert("type".into(), json!("reasoning"));
    for field in ["id", "summary", "content", "encrypted_content"] {
        if let Some(value) = source.get(field) {
            projected.insert(field.into(), value.clone());
        }
    }
    Ok(Value::Object(projected))
}

fn push_responses_parts(input: &mut Vec<Value>, role: &Role, parts: &[ContentPart]) -> Result<()> {
    let content = responses_content(parts, "input_text")?;
    if !content.is_empty() {
        input.push(json!({
            "type":"message",
            "role":super::role_name(role),
            "content":content,
        }));
    }
    Ok(())
}

fn responses_content(parts: &[ContentPart], text_type: &str) -> Result<Vec<Value>> {
    parts
        .iter()
        .filter_map(|part| match part {
            ContentPart::Text { text } if text.is_empty() => None,
            ContentPart::Text { text } => Some(Ok(json!({"type":text_type, "text":text}))),
            ContentPart::Image { mime_type, data } => Some(Ok(json!({
                "type":"input_image",
                "detail":"auto",
                "image_url":format!("data:{mime_type};base64,{}", STANDARD.encode(data)),
            }))),
        })
        .collect()
}

fn push_responses_text(
    input: &mut Vec<Value>,
    role: &Role,
    text: &str,
    phase: &crate::model::OpenAiPhase,
) {
    if text.is_empty() {
        return;
    }
    let mut message = json!({
        "type": "message",
        "role": super::role_name(role),
        "content": text,
    });
    if let Some(value) = phase.value() {
        message["phase"] = json!(value);
    }
    input.push(message);
}

fn required_u64(value: &Value, name: &str) -> Result<u64> {
    value
        .get(name)
        .and_then(Value::as_u64)
        .ok_or_else(|| Error::Provider(format!("OpenAI Responses event is missing {name}")))
}

fn responses_usage(value: &Value) -> Usage {
    let input_tokens = value.get("input_tokens").and_then(Value::as_u64);
    Usage {
        input_tokens,
        context_input_tokens: input_tokens,
        output_tokens: value.get("output_tokens").and_then(Value::as_u64),
        total_tokens: value.get("total_tokens").and_then(Value::as_u64),
        cache_read_tokens: value
            .pointer("/input_tokens_details/cached_tokens")
            .and_then(Value::as_u64),
        cache_write_tokens: value
            .pointer("/input_tokens_details/cache_write_tokens")
            .and_then(Value::as_u64),
        reasoning_tokens: value
            .pointer("/output_tokens_details/reasoning_tokens")
            .and_then(Value::as_u64),
    }
}

#[cfg(test)]
#[path = "../tests/unit/provider/openai_responses.rs"]
mod tests;
