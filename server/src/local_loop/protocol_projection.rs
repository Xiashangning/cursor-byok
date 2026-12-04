//! Invocation-scoped Cursor checkpoint/request ↔ provider protocol projection.
//! Canonical history remains in the Node hosted session and Cursor checkpoint.
use std::collections::BTreeMap;

use serde_json::{json, Map, Value};

use crate::{
    cursor::protocol::proto::inference::aiserver::v1 as inference_pb,
    model::{
        AssistantPart, ContentPart, ModelRequest, ModelSpec, OpenAiPhase, ProjectedContent,
        ProjectedMessage, PromptSpec, ProviderReplayState, ReasoningPart, Role, ToolCallContent,
        ToolDefinition, ToolResultContent, ToolResultPart,
    },
    provider::ModelEvent,
    Error, Result,
};

const REPLAY_CHECKPOINT_FIELD: &str = "cursor_byok_replay_v1";

/// Maps one provider event to its live wire response. Accumulation and terminal
/// response construction stay in the invocation-local `StreamAccumulator`.
pub fn response_for_event(event: &ModelEvent) -> Option<inference_pb::InferenceStreamResponse> {
    use inference_pb::inference_stream_response::Response;
    let response = match event {
        ModelEvent::TextDelta(text) => Response::TextPart(inference_pb::InferenceTextStreamPart {
            text: text.clone(),
            is_final: false,
        }),
        ModelEvent::TextEnd => Response::TextPart(inference_pb::InferenceTextStreamPart {
            text: String::new(),
            is_final: true,
        }),
        ModelEvent::TextStart => return None,
        ModelEvent::ThinkingDelta(text) => {
            Response::ThinkingPart(inference_pb::InferenceThinkingStreamPart {
                text: text.clone(),
                is_final: false,
                ..Default::default()
            })
        }
        ModelEvent::ThinkingStart | ModelEvent::ThinkingEnd => return None,
        ModelEvent::ToolCallStart {
            index,
            call_id,
            name,
        } => Response::ToolCallPart(inference_pb::InferenceToolCallStreamPart {
            tool_call_id: call_id.clone(),
            tool_name: name.clone(),
            args: String::new(),
            is_complete: false,
            tool_index: i32::try_from(*index).ok(),
            call_signature: None,
        }),
        ModelEvent::ToolCallArgumentsDelta { index, delta } => {
            Response::ToolCallPart(inference_pb::InferenceToolCallStreamPart {
                tool_call_id: String::new(),
                tool_name: String::new(),
                args: delta.clone(),
                is_complete: false,
                tool_index: i32::try_from(*index).ok(),
                call_signature: None,
            })
        }
        ModelEvent::ToolCallEnd { .. } => return None,
        ModelEvent::Usage(usage) => {
            let prompt = usage
                .context_input_tokens
                .or(usage.input_tokens)
                .unwrap_or(0);
            let completion = usage.output_tokens.unwrap_or(0);
            Response::Usage(inference_pb::InferenceUsageInfo {
                prompt_tokens: i32::try_from(prompt).unwrap_or(i32::MAX),
                completion_tokens: i32::try_from(completion).unwrap_or(i32::MAX),
                total_tokens: Some(
                    i32::try_from(
                        usage
                            .total_tokens
                            .unwrap_or_else(|| prompt.saturating_add(completion)),
                    )
                    .unwrap_or(i32::MAX),
                ),
            })
        }
        ModelEvent::Start { .. }
        | ModelEvent::ResponseMetadata { .. }
        | ModelEvent::ProviderReplayState(_)
        | ModelEvent::Done(_) => return None,
    };
    Some(inference_pb::InferenceStreamResponse {
        response: Some(response),
        ..Default::default()
    })
}

/// Maps 3.27 `InferenceStreamRequest` messages to provider input. This mapping
/// is deterministic and does not retain history outside the returned request.
pub fn model_request(
    request: &inference_pb::InferenceStreamRequest,
    spec: &ModelSpec,
) -> Result<ModelRequest> {
    let mut instructions = Vec::new();
    let mut history = Vec::new();
    for message in &request.messages {
        let role = inference_pb::InferenceMessageRole::try_from(message.role)
            .unwrap_or(inference_pb::InferenceMessageRole::Unspecified);
        match role {
            inference_pb::InferenceMessageRole::System => {
                let text = message_text(message);
                if !text.is_empty() {
                    instructions.push(text);
                }
            }
            inference_pb::InferenceMessageRole::User => {
                history.push(ProjectedMessage {
                    message_id: String::new(),
                    role: Role::User,
                    content: ProjectedContent::Parts(content_parts(message)?),
                });
            }
            inference_pb::InferenceMessageRole::Assistant => {
                history.push(ProjectedMessage {
                    message_id: String::new(),
                    role: Role::Assistant,
                    content: assistant_content(message)?,
                });
            }
            inference_pb::InferenceMessageRole::Tool => {
                history.extend(tool_results(message)?);
            }
            inference_pb::InferenceMessageRole::Unspecified => {
                return Err(Error::Protocol(
                    "inference request carries an unspecified message role".into(),
                ));
            }
        }
    }
    let tools = request
        .tools
        .iter()
        .map(|tool| ToolDefinition {
            name: tool.name.clone(),
            description: tool.description.clone(),
            parameters: tool_parameters(tool.parameters.as_ref()),
            source: crate::model::ToolSource::DynamicMcp,
        })
        .collect();
    let mut model = spec.clone();
    if let Some(config) = request.model_config.as_ref() {
        if let Some(max_tokens) = config.max_tokens {
            if max_tokens <= 0 {
                return Err(Error::Protocol(
                    "inference model_config.max_tokens must be positive".into(),
                ));
            }
            model.max_output_tokens = Some(max_tokens as u64);
        }
    }
    let mut request = ModelRequest {
        prompt: PromptSpec {
            instructions: instructions.join("\n\n"),
            tools,
        },
        model,
        history,
    };
    crate::model::normalize_provider_tool_call_ids(&mut request.history)?;
    Ok(request)
}

fn assistant_content(message: &inference_pb::InferenceCoreMessage) -> Result<ProjectedContent> {
    let text = message_text(message);
    let mut reasoning = message
        .reasoning_parts
        .iter()
        .map(|part| ReasoningPart {
            text: part.text.clone(),
            signature: part.signature.clone(),
            redacted: part.is_redacted,
            redacted_data: part.redacted_data.clone(),
            model_name: part.model_name.clone(),
            lineage_tag: part.lineage_tag.clone(),
        })
        .collect::<Vec<_>>();
    let mut replay_state = None;
    for part in &mut reasoning {
        let Some(data) = part.redacted_data.as_deref() else {
            continue;
        };
        let Some((state, native)) = decode_replay_checkpoint(data) else {
            continue;
        };
        part.redacted_data = native;
        if replay_state.is_none() {
            replay_state = Some(state);
        }
    }
    let thinking = reasoning
        .iter()
        .filter(|part| !part.redacted)
        .map(|part| part.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let calls = message
        .tool_calls
        .iter()
        .enumerate()
        .map(|(index, call)| ToolCallContent {
            index,
            call_id: call.tool_call_id.clone(),
            name: call.tool_name.clone(),
            arguments: call
                .args
                .as_ref()
                .map(struct_value)
                .unwrap_or_else(|| Value::Object(Map::new())),
            raw_arguments: call.raw_tool_call_args.clone(),
        })
        .collect::<Vec<_>>();
    let parts = assistant_parts(message, &text, &reasoning, &calls)?;
    Ok(ProjectedContent::Assistant {
        text,
        thinking,
        replay_state,
        calls,
        parts,
        reasoning,
        provider_message_id: message.model_provider_message_id.clone(),
        openai_phase: match (message.openai_phase.clone(), message.openai_phase_null) {
            (Some(phase), _) => OpenAiPhase::Value(phase),
            (None, Some(true)) => OpenAiPhase::Null,
            _ => OpenAiPhase::Unset,
        },
        anthropic_native_content: message.anthropic_native_content.clone(),
        lineage_tag: message.lineage_tag.clone(),
    })
}

fn decode_replay_checkpoint(data: &str) -> Option<(ProviderReplayState, Option<String>)> {
    let value: Value = serde_json::from_str(data).ok()?;
    let envelope = value.get(REPLAY_CHECKPOINT_FIELD)?;
    let state = serde_json::from_value(envelope.get("state")?.clone()).ok()?;
    let native = match envelope.get("native") {
        Some(Value::String(native)) => Some(native.clone()),
        _ => None,
    };
    Some((state, native))
}

fn assistant_parts(
    message: &inference_pb::InferenceCoreMessage,
    text: &str,
    reasoning: &[ReasoningPart],
    calls: &[ToolCallContent],
) -> Result<Vec<AssistantPart>> {
    if message.assistant_part_order.is_empty() {
        return Ok(Vec::new());
    }
    let text_parts = if message.assistant_text_parts.is_empty() {
        if text.is_empty() {
            Vec::new()
        } else {
            vec![text.to_owned()]
        }
    } else {
        message.assistant_text_parts.clone()
    };
    if text_parts.join("") != text {
        return Err(Error::Protocol(
            "assistant_text_parts do not join to the assistant text".into(),
        ));
    }
    let mut reasoning_index = 0;
    let mut text_index = 0;
    let mut call_index = 0;
    let mut parts = Vec::with_capacity(message.assistant_part_order.len());
    for kind in &message.assistant_part_order {
        let kind = inference_pb::InferenceAssistantPartKind::try_from(*kind)
            .unwrap_or(inference_pb::InferenceAssistantPartKind::Unspecified);
        match kind {
            inference_pb::InferenceAssistantPartKind::Reasoning => {
                let part = reasoning.get(reasoning_index).ok_or_else(|| {
                    Error::Protocol(
                        "assistant_part_order has more reasoning parts than the message".into(),
                    )
                })?;
                reasoning_index += 1;
                parts.push(AssistantPart::Reasoning(part.clone()));
            }
            inference_pb::InferenceAssistantPartKind::Text => {
                let part = text_parts.get(text_index).ok_or_else(|| {
                    Error::Protocol(
                        "assistant_part_order has more text parts than the message".into(),
                    )
                })?;
                text_index += 1;
                parts.push(AssistantPart::Text { text: part.clone() });
            }
            inference_pb::InferenceAssistantPartKind::ToolCall => {
                let call = calls.get(call_index).ok_or_else(|| {
                    Error::Protocol(
                        "assistant_part_order has more tool calls than the message".into(),
                    )
                })?;
                call_index += 1;
                parts.push(AssistantPart::ToolCall(call.clone()));
            }
            inference_pb::InferenceAssistantPartKind::Unspecified => {
                return Err(Error::Protocol(
                    "assistant_part_order carries an unspecified part kind".into(),
                ));
            }
        }
    }
    if reasoning_index != reasoning.len()
        || text_index != text_parts.len()
        || call_index != calls.len()
    {
        return Err(Error::Protocol(
            "assistant_part_order does not cover every message part".into(),
        ));
    }
    Ok(parts)
}

fn tool_results(message: &inference_pb::InferenceCoreMessage) -> Result<Vec<ProjectedMessage>> {
    let content = match message.content.as_ref() {
        Some(inference_pb::inference_core_message::Content::ToolContent(content)) => {
            content.clone()
        }
        _ => Default::default(),
    };
    if content.parts.is_empty() {
        return Err(Error::Protocol(
            "inference tool message carries no tool result parts".into(),
        ));
    }
    content
        .parts
        .into_iter()
        .map(|part| {
            let mut parts = Vec::new();
            let mut provider_parts = Vec::new();
            let mut is_error = part.is_error || part.cursor_tool_call_is_error.unwrap_or(false);
            let use_result_content = part.experimental_content.is_empty();
            if let Some(result) = part.result.as_ref() {
                let rendered = rendered_tool_result(result);
                if let Some(rendered) = rendered {
                    is_error |= rendered.is_error;
                    if use_result_content {
                        parts.extend(rendered.parts);
                        provider_parts.extend(rendered.provider_parts);
                    }
                } else if use_result_content {
                    let text = match prost_json(result) {
                        Value::String(text) => text,
                        other => other.to_string(),
                    };
                    if !text.is_empty() {
                        parts.push(ToolResultPart::Text { text: text.clone() });
                        provider_parts.push(ContentPart::Text { text });
                    }
                }
            }
            for experimental in &part.experimental_content {
                match &experimental.part {
                    Some(inference_pb::inference_content_part::Part::Text(text)) => {
                        if !text.text.is_empty() {
                            parts.push(ToolResultPart::Text {
                                text: text.text.clone(),
                            });
                            provider_parts.push(ContentPart::Text {
                                text: text.text.clone(),
                            });
                        }
                    }
                    Some(inference_pb::inference_content_part::Part::Image(image)) => {
                        let mut content = content_image(image)?;
                        provider_parts.push(content.clone());
                        if let ContentPart::Image { data, mime_type } = &mut content {
                            parts.push(ToolResultPart::image_data(
                                std::mem::take(data),
                                std::mem::take(mime_type),
                            ));
                        }
                    }
                    Some(inference_pb::inference_content_part::Part::File(_)) | None => {}
                }
            }
            Ok(ProjectedMessage {
                message_id: String::new(),
                role: Role::Tool,
                content: ProjectedContent::ToolResult(ToolResultContent {
                    call_id: part.tool_call_id,
                    name: part.tool_name,
                    parts,
                    is_error,
                    provider_parts,
                }),
            })
        })
        .collect::<Result<Vec<_>>>()
}

struct RenderedToolResult {
    parts: Vec<ToolResultPart>,
    provider_parts: Vec<ContentPart>,
    is_error: bool,
}

fn rendered_tool_result(value: &prost_types::Value) -> Option<RenderedToolResult> {
    let value = prost_json(value);
    if let Value::String(text) = &value {
        let (parts, provider_parts) = if text.is_empty() {
            (Vec::new(), Vec::new())
        } else {
            (
                vec![ToolResultPart::text(text)],
                vec![ContentPart::Text { text: text.clone() }],
            )
        };
        return Some(RenderedToolResult {
            parts,
            provider_parts,
            is_error: false,
        });
    }
    let object = value.as_object()?;
    let content = object.get("content")?;
    let mut parts = Vec::new();
    let mut provider_parts = Vec::new();
    match content {
        Value::String(text) if !text.is_empty() => {
            parts.push(ToolResultPart::text(text));
            provider_parts.push(ContentPart::Text { text: text.clone() });
        }
        Value::Array(items) => {
            for item in items {
                let Some(item) = item.as_object() else {
                    continue;
                };
                match item.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        let Some(text) = item.get("text").and_then(Value::as_str) else {
                            continue;
                        };
                        if text.is_empty() {
                            continue;
                        }
                        parts.push(ToolResultPart::text(text));
                        provider_parts.push(ContentPart::Text { text: text.into() });
                    }
                    Some("image") => {
                        let Some(data) = item.get("data").and_then(Value::as_str) else {
                            continue;
                        };
                        let Some((mime_type, data)) = decode_rendered_image(
                            data,
                            item.get("mimeType").and_then(Value::as_str),
                        ) else {
                            continue;
                        };
                        parts.push(ToolResultPart::image_data(data.clone(), mime_type.clone()));
                        provider_parts.push(ContentPart::Image { mime_type, data });
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
    if parts.is_empty() {
        return None;
    }
    Some(RenderedToolResult {
        parts,
        provider_parts,
        is_error: object
            .get("isError")
            .or_else(|| object.get("is_error"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

fn decode_rendered_image(data: &str, mime_type: Option<&str>) -> Option<(String, Vec<u8>)> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    if let Some((header, payload)) = data
        .strip_prefix("data:")
        .and_then(|value| value.split_once(','))
    {
        let mime = header.strip_suffix(";base64").unwrap_or(header);
        return STANDARD
            .decode(payload)
            .ok()
            .map(|bytes| (mime.into(), bytes));
    }
    STANDARD.decode(data).ok().map(|bytes| {
        (
            mime_type.unwrap_or("application/octet-stream").into(),
            bytes,
        )
    })
}

fn content_parts(message: &inference_pb::InferenceCoreMessage) -> Result<Vec<ContentPart>> {
    let mut parts = Vec::new();
    match message.content.as_ref() {
        Some(inference_pb::inference_core_message::Content::Text(text)) => {
            if !text.is_empty() {
                parts.push(ContentPart::Text { text: text.clone() });
            }
        }
        Some(inference_pb::inference_core_message::Content::Parts(content)) => {
            for part in &content.parts {
                match &part.part {
                    Some(inference_pb::inference_content_part::Part::Text(text)) => {
                        if !text.text.is_empty() {
                            parts.push(ContentPart::Text {
                                text: text.text.clone(),
                            });
                        }
                    }
                    Some(inference_pb::inference_content_part::Part::Image(image)) => {
                        parts.push(content_image(image)?);
                    }
                    Some(inference_pb::inference_content_part::Part::File(_)) | None => {}
                }
            }
        }
        _ => {}
    }
    Ok(parts)
}

fn content_image(image: &inference_pb::InferenceImagePart) -> Result<ContentPart> {
    if image.data.starts_with("http://") || image.data.starts_with("https://") {
        return Err(Error::Protocol(
            "inference image must be base64 or a data URL; remote URLs are unsupported".into(),
        ));
    }
    let (mime_type, data) = if image.data.starts_with("data:") {
        parse_data_url(&image.data)?
    } else {
        use base64::{engine::general_purpose::STANDARD, Engine};
        let mime_type = image
            .mime_type
            .as_deref()
            .filter(|mime| mime.starts_with("image/"))
            .ok_or_else(|| {
                Error::Protocol("raw inference image requires an image MIME type".into())
            })?;
        let data = STANDARD.decode(&image.data).map_err(|error| {
            Error::Protocol(format!("inference image base64 is invalid: {error}"))
        })?;
        (mime_type.to_owned(), data)
    };
    Ok(ContentPart::Image {
        mime_type: image.mime_type.clone().unwrap_or(mime_type),
        data,
    })
}

fn parse_data_url(value: &str) -> Result<(String, Vec<u8>)> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let rest = value
        .strip_prefix("data:")
        .ok_or_else(|| Error::Protocol("inference image part is not a data URL".into()))?;
    let (header, data) = rest
        .split_once(',')
        .ok_or_else(|| Error::Protocol("inference image data URL has no payload".into()))?;
    let header = header
        .strip_suffix(";base64")
        .ok_or_else(|| Error::Protocol("inference image data URL is not base64".into()))?;
    let mime_type = if header.is_empty() {
        "application/octet-stream".to_owned()
    } else {
        header.to_owned()
    };
    let data = STANDARD.decode(data).map_err(|error| {
        Error::Protocol(format!("inference image data URL is invalid: {error}"))
    })?;
    Ok((mime_type, data))
}

fn message_text(message: &inference_pb::InferenceCoreMessage) -> String {
    match message.content.as_ref() {
        Some(inference_pb::inference_core_message::Content::Text(text)) => text.clone(),
        Some(inference_pb::inference_core_message::Content::Parts(parts)) => parts
            .parts
            .iter()
            .filter_map(|part| match part.part.as_ref() {
                Some(inference_pb::inference_content_part::Part::Text(text)) => {
                    Some(text.text.clone())
                }
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

fn struct_value(value: &prost_types::Struct) -> Value {
    let mut object = Map::new();
    for (key, value) in &value.fields {
        object.insert(key.clone(), prost_value(value));
    }
    Value::Object(object)
}

fn tool_parameters(parameters: Option<&prost_types::Struct>) -> Value {
    let wrapper = parameters
        .map(struct_value)
        .unwrap_or_else(|| Value::Object(Map::new()));
    let mut schema = match wrapper.get("jsonSchema") {
        Some(schema) => schema.clone(),
        None => wrapper,
    };
    if let Value::Object(object) = &mut schema {
        object.entry("type").or_insert_with(|| json!("object"));
    }
    schema
}

fn prost_value(value: &prost_types::Value) -> Value {
    match value.kind.as_ref() {
        Some(prost_types::value::Kind::NullValue(_)) | None => Value::Null,
        Some(prost_types::value::Kind::NumberValue(number)) => json!(number),
        Some(prost_types::value::Kind::StringValue(text)) => Value::String(text.clone()),
        Some(prost_types::value::Kind::BoolValue(value)) => Value::Bool(*value),
        Some(prost_types::value::Kind::StructValue(value)) => struct_value(value),
        Some(prost_types::value::Kind::ListValue(list)) => {
            Value::Array(list.values.iter().map(prost_value).collect())
        }
    }
}

fn prost_json(value: &prost_types::Value) -> Value {
    prost_value(value)
}

#[derive(Clone, Default)]
pub struct ToolAccumulator {
    pub call_id: String,
    pub name: String,
    pub arguments: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PartOrder {
    Reasoning,
    Text,
    ToolCall,
}

/// Provider-event state for exactly one invocation. It never becomes run state
/// or a second canonical conversation history.
#[derive(Default)]
pub struct StreamAccumulator {
    text: String,
    text_parts: Vec<String>,
    current_text: Option<String>,
    reasoning: Vec<ReasoningPart>,
    reasoning_blocks: BTreeMap<usize, ReasoningPart>,
    current_thinking: Option<String>,
    order: Vec<PartOrder>,
    calls: Vec<ToolCallContent>,
    tools: BTreeMap<usize, ToolAccumulator>,
    response_id: String,
    response_model: String,
    response_created_at: i64,
    provider_kind: Option<String>,
    openai_phase: OpenAiPhase,
    dispatch_at: Option<std::time::Instant>,
    first_output: bool,
}

impl StreamAccumulator {
    fn note_response(&mut self, event: &ModelEvent) {
        if let ModelEvent::ResponseMetadata {
            id,
            model,
            created_at,
        } = event
        {
            self.response_id = id.clone();
            self.response_model = model.clone();
            self.response_created_at = *created_at;
        }
    }

    fn note_tool(&mut self, index: usize) -> &mut ToolAccumulator {
        self.tools.entry(index).or_default()
    }

    pub fn tool(&self, index: usize) -> Option<&ToolAccumulator> {
        self.tools.get(&index)
    }

    pub fn apply_event(&mut self, event: &ModelEvent) {
        match event {
            ModelEvent::Start { .. } => {
                self.dispatch_at.get_or_insert_with(std::time::Instant::now);
            }
            ModelEvent::ResponseMetadata { .. } => self.note_response(event),
            ModelEvent::TextStart => {
                if let Some(previous) = self.current_text.take() {
                    self.text_parts.push(previous);
                }
                self.current_text = Some(String::new());
                self.order.push(PartOrder::Text);
            }
            ModelEvent::TextDelta(text) => {
                self.text.push_str(text);
                if let Some(current) = self.current_text.as_mut() {
                    current.push_str(text);
                }
            }
            ModelEvent::TextEnd => {
                if let Some(text) = self.current_text.take() {
                    self.text_parts.push(text);
                }
            }
            ModelEvent::ThinkingStart => {
                self.current_thinking = Some(String::new());
                self.order.push(PartOrder::Reasoning);
            }
            ModelEvent::ThinkingDelta(text) => {
                if let Some(thinking) = self.current_thinking.as_mut() {
                    thinking.push_str(text);
                }
            }
            ModelEvent::ThinkingEnd => {
                let thinking = self.current_thinking.take().unwrap_or_default();
                if !thinking.is_empty() {
                    self.reasoning.push(ReasoningPart {
                        text: thinking,
                        ..Default::default()
                    });
                }
            }
            ModelEvent::ToolCallStart {
                index,
                call_id,
                name,
            } => {
                let tool = self.note_tool(*index);
                tool.call_id = call_id.clone();
                tool.name = name.clone();
                self.order.push(PartOrder::ToolCall);
            }
            ModelEvent::ToolCallArgumentsDelta { index, delta } => {
                self.note_tool(*index).arguments.push_str(delta);
            }
            ModelEvent::ToolCallEnd { index } => {
                if let Some(tool) = self.tools.get(index).cloned() {
                    self.calls.push(ToolCallContent {
                        index: *index,
                        call_id: tool.call_id,
                        name: tool.name,
                        arguments: parse_tool_arguments(&tool.arguments),
                        raw_arguments: Some(tool.arguments),
                    });
                }
            }
            ModelEvent::Usage(_) | ModelEvent::Done(_) => {}
            ModelEvent::ProviderReplayState(replay) => {
                replay_frames(replay, self);
                self.align_reasoning_order();
                self.note_replay_checkpoint(replay);
            }
        }
    }

    fn note_replay_checkpoint(&mut self, replay: &ProviderReplayState) {
        if !matches!(
            replay.provider_kind.as_str(),
            "openai_responses" | "openai_chat"
        ) {
            return;
        }
        let existing = self
            .reasoning
            .iter_mut()
            .find(|part| part.redacted && part.redacted_data.is_some());
        let native = existing
            .as_ref()
            .and_then(|part| part.redacted_data.clone());
        let encoded = json!({
            (REPLAY_CHECKPOINT_FIELD): {
                "state": replay,
                "native": native,
            }
        })
        .to_string();
        if let Some(part) = existing {
            part.redacted_data = Some(encoded);
        } else {
            self.reasoning.push(ReasoningPart {
                redacted: true,
                redacted_data: Some(encoded),
                ..Default::default()
            });
            self.align_reasoning_order();
        }
    }

    fn align_reasoning_order(&mut self) {
        let final_count = self.reasoning.len();
        let current = self
            .order
            .iter()
            .filter(|kind| **kind == PartOrder::Reasoning)
            .count();
        if current < final_count {
            for _ in 0..(final_count - current) {
                self.order.insert(0, PartOrder::Reasoning);
            }
        } else if current > final_count {
            let mut remaining = current - final_count;
            self.order.retain(|kind| {
                if *kind == PartOrder::Reasoning && remaining > 0 {
                    remaining -= 1;
                    false
                } else {
                    true
                }
            });
        }
    }

    fn order_is_complete(&self) -> bool {
        let count = |wanted: PartOrder| self.order.iter().filter(|kind| **kind == wanted).count();
        !self.order.is_empty()
            && count(PartOrder::Reasoning) == self.reasoning.len()
            && count(PartOrder::Text) == self.text_parts.len()
            && count(PartOrder::ToolCall) == self.calls.len()
    }

    pub fn stamp(
        &mut self,
        mut response: inference_pb::InferenceStreamResponse,
        started: std::time::Instant,
    ) -> inference_pb::InferenceStreamResponse {
        if !self.first_output && response_is_content(&response) {
            self.first_output = true;
            if let Some(dispatch_at) = self.dispatch_at {
                response.first_output_timing =
                    first_output_timing(started, dispatch_at, std::time::Instant::now());
            }
        }
        response
    }
}

pub fn first_output_timing(
    started: std::time::Instant,
    dispatch_at: std::time::Instant,
    first_output_at: std::time::Instant,
) -> Option<inference_pb::InferenceFirstOutputTiming> {
    let dispatch_ms = dispatch_at.saturating_duration_since(started).as_secs_f64() * 1000.0;
    let first_output_ms = first_output_at
        .saturating_duration_since(started)
        .as_secs_f64()
        * 1000.0;
    if first_output_ms <= dispatch_ms {
        return None;
    }
    Some(inference_pb::InferenceFirstOutputTiming {
        provider_ttft_ms: first_output_at
            .saturating_duration_since(dispatch_at)
            .as_secs_f64()
            * 1000.0,
        server_first_output_ms: first_output_ms,
        server_dispatch_ms: dispatch_ms,
    })
}

fn response_is_content(response: &inference_pb::InferenceStreamResponse) -> bool {
    matches!(
        response.response.as_ref(),
        Some(
            inference_pb::inference_stream_response::Response::TextPart(_)
                | inference_pb::inference_stream_response::Response::ThinkingPart(_)
                | inference_pb::inference_stream_response::Response::ToolCallPart(_)
        )
    )
}

fn replay_payload(replay: &ProviderReplayState) -> Option<&Value> {
    match replay.value.get("route") {
        Some(_) => replay.value.get("payload"),
        None => Some(&replay.value),
    }
}

fn responses_phase(item: &Value) -> OpenAiPhase {
    match item.get("phase") {
        Some(Value::Null) => OpenAiPhase::Null,
        Some(Value::String(phase)) if matches!(phase.as_str(), "commentary" | "final_answer") => {
            OpenAiPhase::Value(phase.clone())
        }
        _ => OpenAiPhase::Unset,
    }
}

fn replay_frames(replay: &ProviderReplayState, state: &mut StreamAccumulator) {
    let Some(value) = replay_payload(replay) else {
        return;
    };
    match replay.provider_kind.as_str() {
        "anthropic" => {
            let Some(blocks) = value.get("blocks").and_then(Value::as_array) else {
                return;
            };
            for block in blocks {
                let index = block
                    .get("index")
                    .and_then(Value::as_u64)
                    .map(|index| index as usize)
                    .unwrap_or_else(|| state.reasoning_blocks.len());
                let part = match block.get("type").and_then(Value::as_str) {
                    Some("thinking") => Some(ReasoningPart {
                        text: block
                            .get("thinking")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        signature: block
                            .get("signature")
                            .and_then(Value::as_str)
                            .filter(|signature| !signature.is_empty())
                            .map(str::to_owned),
                        ..Default::default()
                    }),
                    Some("redacted_thinking") => Some(ReasoningPart {
                        redacted: true,
                        redacted_data: block.get("data").and_then(Value::as_str).map(str::to_owned),
                        ..Default::default()
                    }),
                    _ => None,
                };
                if let Some(part) = part {
                    state.reasoning_blocks.insert(index, part);
                }
            }
            if !state.reasoning_blocks.is_empty() {
                state.reasoning = state.reasoning_blocks.values().cloned().collect();
            }
            state.provider_kind = Some("anthropic".into());
        }
        "openai_responses" => {
            let Some(items) = value.get("items").and_then(Value::as_array) else {
                return;
            };
            state.provider_kind = Some("openai_responses".into());
            let messages = items
                .iter()
                .filter(|item| item.get("type").and_then(Value::as_str) == Some("message"))
                .collect::<Vec<_>>();
            if let [message] = messages.as_slice() {
                state.openai_phase = responses_phase(message);
            }
            let reasoning_items = items
                .iter()
                .filter(|item| item.get("type").and_then(Value::as_str) == Some("reasoning"))
                .collect::<Vec<_>>();
            if reasoning_items.is_empty() {
                return;
            }
            for (index, item) in reasoning_items.iter().enumerate() {
                let data = item.to_string();
                if let Some(part) = state.reasoning.get_mut(index) {
                    part.redacted = true;
                    part.redacted_data = Some(data);
                } else {
                    state.reasoning.push(ReasoningPart {
                        redacted: true,
                        redacted_data: Some(data),
                        ..Default::default()
                    });
                }
            }
        }
        "openai_chat" => {
            state.provider_kind = Some("openai_chat".into());
        }
        _ => {}
    }
}

pub fn replay_responses(
    replay: &ProviderReplayState,
) -> Vec<inference_pb::InferenceStreamResponse> {
    let mut responses = Vec::new();
    let Some(value) = replay_payload(replay) else {
        return responses;
    };
    match replay.provider_kind.as_str() {
        "anthropic" => {
            let Some(blocks) = value.get("blocks").and_then(Value::as_array) else {
                return responses;
            };
            for block in blocks {
                let kind = block.get("type").and_then(Value::as_str);
                let part = match kind {
                    Some("thinking") => {
                        let signature = block
                            .get("signature")
                            .and_then(Value::as_str)
                            .filter(|signature| !signature.is_empty())
                            .map(str::to_owned);
                        if signature.is_none() {
                            continue;
                        }
                        inference_pb::InferenceThinkingStreamPart {
                            text: String::new(),
                            signature,
                            is_final: true,
                            ..Default::default()
                        }
                    }
                    Some("redacted_thinking") => inference_pb::InferenceThinkingStreamPart {
                        text: String::new(),
                        redacted_data: block.get("data").and_then(Value::as_str).map(str::to_owned),
                        is_final: true,
                        ..Default::default()
                    },
                    _ => continue,
                };
                responses.push(inference_pb::InferenceStreamResponse {
                    response: Some(
                        inference_pb::inference_stream_response::Response::ThinkingPart(part),
                    ),
                    ..Default::default()
                });
            }
        }
        "openai_responses" => {
            let Some(items) = value.get("items").and_then(Value::as_array) else {
                return responses;
            };
            for item in items {
                if item.get("type").and_then(Value::as_str) != Some("reasoning") {
                    continue;
                }
                responses.push(inference_pb::InferenceStreamResponse {
                    response: Some(
                        inference_pb::inference_stream_response::Response::ThinkingPart(
                            inference_pb::InferenceThinkingStreamPart {
                                text: String::new(),
                                redacted_data: Some(item.to_string()),
                                is_final: true,
                                ..Default::default()
                            },
                        ),
                    ),
                    ..Default::default()
                });
            }
        }
        _ => {}
    }
    responses
}

pub fn response_info(
    state: &StreamAccumulator,
    model: &ModelSpec,
) -> inference_pb::InferenceStreamResponse {
    let order_complete = state.order_is_complete();
    let (assistant_part_order, assistant_text_parts) = if order_complete {
        (
            state
                .order
                .iter()
                .map(|kind| match kind {
                    PartOrder::Reasoning => {
                        inference_pb::InferenceAssistantPartKind::Reasoning as i32
                    }
                    PartOrder::Text => inference_pb::InferenceAssistantPartKind::Text as i32,
                    PartOrder::ToolCall => {
                        inference_pb::InferenceAssistantPartKind::ToolCall as i32
                    }
                })
                .collect(),
            state.text_parts.clone(),
        )
    } else {
        (Vec::new(), Vec::new())
    };
    let anthropic_native_content = state
        .provider_kind
        .as_deref()
        .filter(|kind| *kind == "anthropic")
        .and_then(|_| anthropic_native_content(state, order_complete));
    let (openai_phase, openai_phase_null) = match &state.openai_phase {
        OpenAiPhase::Value(phase) => (Some(phase.clone()), None),
        OpenAiPhase::Null => (None, Some(true)),
        OpenAiPhase::Unset => (None, None),
    };
    let message = inference_pb::InferenceResponseMessage {
        id: state.response_id.clone(),
        role: inference_pb::InferenceMessageRole::Assistant as i32,
        content: if state.text.is_empty() {
            None
        } else {
            Some(state.text.clone())
        },
        tool_calls: state
            .calls
            .iter()
            .map(|call| inference_pb::InferenceToolCall {
                tool_call_id: call.call_id.clone(),
                tool_name: call.name.clone(),
                args: call.arguments.as_object().map(json_object_to_struct),
                raw_tool_call_args: call.raw_arguments.clone(),
            })
            .collect(),
        reasoning_parts: state.reasoning.iter().map(reasoning_part).collect(),
        model_provider_message_id: (!state.response_id.is_empty())
            .then(|| state.response_id.clone()),
        assistant_part_order,
        assistant_text_parts,
        anthropic_native_content,
        openai_phase,
        openai_phase_null,
        lineage_tag: None,
        ..Default::default()
    };
    let has_message =
        !state.text.is_empty() || !state.calls.is_empty() || !state.reasoning.is_empty();
    inference_pb::InferenceStreamResponse {
        response: Some(
            inference_pb::inference_stream_response::Response::ResponseInfo(
                inference_pb::InferenceResponseInfo {
                    id: state.response_id.clone(),
                    model: if state.response_model.is_empty() {
                        model.model_id.clone()
                    } else {
                        state.response_model.clone()
                    },
                    created_at: state.response_created_at,
                    messages: if has_message {
                        vec![message]
                    } else {
                        Vec::new()
                    },
                    error_message: None,
                    inference_extra_data: None,
                    supports_self_summary: None,
                    early_compaction_context_token_threshold: None,
                    self_summary_flavor: None,
                },
            ),
        ),
        ..Default::default()
    }
}

fn anthropic_native_content(state: &StreamAccumulator, ordered: bool) -> Option<String> {
    let mut blocks = Vec::new();
    if ordered {
        let mut reasoning = 0;
        let mut text = 0;
        let mut calls = 0;
        for kind in &state.order {
            match kind {
                PartOrder::Reasoning => {
                    if let Some(part) = state.reasoning.get(reasoning) {
                        blocks.push(native_reasoning(part));
                        reasoning += 1;
                    }
                }
                PartOrder::Text => {
                    if let Some(value) = state.text_parts.get(text) {
                        blocks.push(json!({"type": "text", "text": value}));
                        text += 1;
                    }
                }
                PartOrder::ToolCall => {
                    if let Some(call) = state.calls.get(calls) {
                        blocks.push(native_tool(call));
                        calls += 1;
                    }
                }
            }
        }
    } else {
        blocks.extend(state.reasoning.iter().map(native_reasoning));
        blocks.extend(
            state
                .text_parts
                .iter()
                .map(|text| json!({"type": "text", "text": text})),
        );
        blocks.extend(state.calls.iter().map(native_tool));
    }
    if blocks.is_empty() {
        None
    } else {
        serde_json::to_string(&blocks).ok()
    }
}

fn native_reasoning(part: &ReasoningPart) -> Value {
    if part.redacted {
        return json!({
            "type": "redacted_thinking",
            "data": part.redacted_data.clone().unwrap_or_default(),
        });
    }
    let mut block = json!({"type": "thinking", "thinking": part.text});
    if let Some(signature) = &part.signature {
        block["signature"] = json!(signature);
    }
    block
}

fn native_tool(call: &ToolCallContent) -> Value {
    let input = if let Some(object) = call.arguments.as_object() {
        Value::Object(object.clone())
    } else if let Some(raw) = call.raw_arguments.as_deref() {
        if call.name == "ApplyPatch" {
            json!({"patch": raw})
        } else {
            serde_json::from_str::<Value>(raw)
                .ok()
                .filter(Value::is_object)
                .unwrap_or_else(|| Value::Object(Map::new()))
        }
    } else {
        Value::Object(Map::new())
    };
    json!({
        "type": "tool_use",
        "id": call.call_id,
        "name": call.name,
        "input": input,
    })
}

fn reasoning_part(part: &ReasoningPart) -> inference_pb::InferenceReasoningPart {
    inference_pb::InferenceReasoningPart {
        is_redacted: part.redacted,
        text: part.text.clone(),
        signature: part.signature.clone(),
        redacted_data: part.redacted_data.clone(),
        model_name: part.model_name.clone(),
        lineage_tag: part.lineage_tag.clone(),
    }
}

fn json_object_to_struct(object: &Map<String, Value>) -> prost_types::Struct {
    let mut value = prost_types::Struct::default();
    for (key, child) in object {
        value.fields.insert(key.clone(), json_value(child));
    }
    value
}

fn json_value(value: &Value) -> prost_types::Value {
    match value {
        Value::Null => prost_types::Value {
            kind: Some(prost_types::value::Kind::NullValue(0)),
        },
        Value::Bool(value) => prost_types::Value {
            kind: Some(prost_types::value::Kind::BoolValue(*value)),
        },
        Value::Number(value) => prost_types::Value {
            kind: Some(prost_types::value::Kind::NumberValue(
                value.as_f64().unwrap_or_default(),
            )),
        },
        Value::String(value) => prost_types::Value {
            kind: Some(prost_types::value::Kind::StringValue(value.clone())),
        },
        Value::Array(values) => prost_types::Value {
            kind: Some(prost_types::value::Kind::ListValue(
                prost_types::ListValue {
                    values: values.iter().map(json_value).collect(),
                },
            )),
        },
        Value::Object(object) => {
            let mut value = prost_types::Value {
                kind: Some(prost_types::value::Kind::StructValue(
                    prost_types::Struct::default(),
                )),
            };
            if let Some(prost_types::value::Kind::StructValue(object_value)) = value.kind.as_mut() {
                for (key, child) in object {
                    object_value.fields.insert(key.clone(), json_value(child));
                }
            }
            value
        }
    }
}

fn parse_tool_arguments(arguments: &str) -> Value {
    if arguments.is_empty() {
        return Value::Object(Map::new());
    }
    serde_json::from_str(arguments).unwrap_or_else(|_| Value::String(arguments.to_owned()))
}

pub fn extended_usage(
    usage: crate::model::Usage,
    model: &ModelSpec,
) -> inference_pb::InferenceExtendedUsageInfo {
    let cache_read = usage.cache_read_tokens.unwrap_or(0);
    let cache_write = usage.cache_write_tokens.unwrap_or(0);
    let prompt = usage
        .context_input_tokens
        .or(usage.input_tokens)
        .unwrap_or(0);
    let fresh_input = prompt.saturating_sub(cache_read.saturating_add(cache_write));
    inference_pb::InferenceExtendedUsageInfo {
        input_tokens: i32::try_from(fresh_input).unwrap_or(i32::MAX),
        output_tokens: i32::try_from(usage.output_tokens.unwrap_or(0)).unwrap_or(i32::MAX),
        cache_read_tokens: i32::try_from(cache_read).unwrap_or(i32::MAX),
        cache_write_tokens: i32::try_from(cache_write).unwrap_or(i32::MAX),
        max_tokens: model
            .context_window_tokens
            .and_then(|tokens| i32::try_from(tokens).ok())
            .unwrap_or(0),
        reasoning_tokens: usage
            .reasoning_tokens
            .and_then(|tokens| i32::try_from(tokens).ok()),
    }
}
