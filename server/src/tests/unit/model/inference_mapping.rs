//! Request/response ownership and invocation lifecycle tests.

use super::*;
use crate::local_loop::protocol_projection::{
    extended_usage, first_output_timing, model_request, replay_responses, response_for_event,
    response_info, StreamAccumulator,
};
use crate::model::{
    AssistantPart, ContentPart, ModelConfigInput, ModelSelection, ModelType, OpenAiPhase,
    ProjectedContent, ProviderReplayState, SelectionParameters, ToolResultPart, ToolSource, Usage,
    OPENAI_RESPONSES_ENDPOINT,
};
use crate::{
    network::NetworkClients,
    plugin::{PluginRegistry, PluginRuntime},
    provider::ProviderRouter,
};

fn text(value: &str) -> inference_pb::inference_core_message::Content {
    inference_pb::inference_core_message::Content::Text(value.into())
}

fn core(
    role: inference_pb::InferenceMessageRole,
    content: inference_pb::inference_core_message::Content,
) -> inference_pb::InferenceCoreMessage {
    inference_pb::InferenceCoreMessage {
        role: role as i32,
        content: Some(content),
        ..Default::default()
    }
}

fn data_url(mime: &str, bytes: &[u8]) -> String {
    use base64::{engine::general_purpose::STANDARD, Engine};
    format!("data:{mime};base64,{}", STANDARD.encode(bytes))
}

fn struct_value(value: serde_json::Value) -> prost_types::Struct {
    let mut out = prost_types::Struct::default();
    for (key, value) in value.as_object().unwrap() {
        out.fields.insert(key.clone(), json_input(value));
    }
    out
}

fn json_input(value: &serde_json::Value) -> prost_types::Value {
    match value {
        serde_json::Value::String(text) => prost_types::Value {
            kind: Some(prost_types::value::Kind::StringValue(text.clone())),
        },
        serde_json::Value::Bool(value) => prost_types::Value {
            kind: Some(prost_types::value::Kind::BoolValue(*value)),
        },
        serde_json::Value::Number(value) => prost_types::Value {
            kind: Some(prost_types::value::Kind::NumberValue(
                value.as_f64().unwrap(),
            )),
        },
        serde_json::Value::Null => prost_types::Value {
            kind: Some(prost_types::value::Kind::NullValue(0)),
        },
        serde_json::Value::Object(object) => {
            let mut value = prost_types::Value {
                kind: Some(prost_types::value::Kind::StructValue(
                    prost_types::Struct::default(),
                )),
            };
            if let Some(prost_types::value::Kind::StructValue(object_value)) = value.kind.as_mut() {
                for (key, child) in object {
                    object_value.fields.insert(key.clone(), json_input(child));
                }
            }
            value
        }
        serde_json::Value::Array(values) => prost_types::Value {
            kind: Some(prost_types::value::Kind::ListValue(
                prost_types::ListValue {
                    values: values.iter().map(json_input).collect(),
                },
            )),
        },
    }
}

fn full_request() -> inference_pb::InferenceStreamRequest {
    let assistant = inference_pb::InferenceCoreMessage {
        role: inference_pb::InferenceMessageRole::Assistant as i32,
        content: Some(text("answering")),
        tool_calls: vec![
            inference_pb::InferenceToolCall {
                tool_call_id: "call-1".into(),
                tool_name: "Read".into(),
                args: Some(struct_value(serde_json::json!({"path": "a.rs"}))),
                raw_tool_call_args: None,
            },
            inference_pb::InferenceToolCall {
                tool_call_id: "call-2".into(),
                tool_name: "ApplyPatch".into(),
                args: None,
                raw_tool_call_args: Some("*** Begin Patch\n*** End Patch".into()),
            },
        ],
        reasoning_parts: vec![inference_pb::InferenceReasoningPart {
            text: "plan".into(),
            signature: Some("sig".into()),
            ..Default::default()
        }],
        model_provider_message_id: Some("provider-message".into()),
        openai_phase: Some("commentary".into()),
        assistant_part_order: vec![
            inference_pb::InferenceAssistantPartKind::Reasoning as i32,
            inference_pb::InferenceAssistantPartKind::Text as i32,
            inference_pb::InferenceAssistantPartKind::ToolCall as i32,
            inference_pb::InferenceAssistantPartKind::ToolCall as i32,
        ],
        anthropic_native_content: Some("[{\"type\":\"text\",\"text\":\"native\"}]".into()),
        lineage_tag: Some("lineage".into()),
        ..Default::default()
    };
    let user = inference_pb::InferenceCoreMessage {
        role: inference_pb::InferenceMessageRole::User as i32,
        content: Some(inference_pb::inference_core_message::Content::Parts(
            inference_pb::InferenceContentParts {
                parts: vec![
                    inference_pb::InferenceContentPart {
                        part: Some(inference_pb::inference_content_part::Part::Text(
                            inference_pb::InferenceTextPart {
                                text: "look".into(),
                                provider_options: None,
                            },
                        )),
                    },
                    inference_pb::InferenceContentPart {
                        part: Some(inference_pb::inference_content_part::Part::Image(
                            inference_pb::InferenceImagePart {
                                data: data_url("image/png", &[1, 2, 3]),
                                mime_type: None,
                                provider_options: None,
                            },
                        )),
                    },
                ],
            },
        )),
        ..Default::default()
    };
    let tool = inference_pb::InferenceCoreMessage {
        role: inference_pb::InferenceMessageRole::Tool as i32,
        content: Some(inference_pb::inference_core_message::Content::ToolContent(
            inference_pb::InferenceToolResultContent {
                parts: vec![
                    inference_pb::InferenceToolResultPart {
                        tool_call_id: "call-1".into(),
                        tool_name: "Read".into(),
                        result: Some(prost_types::Value {
                            kind: Some(prost_types::value::Kind::StringValue("contents".into())),
                        }),
                        is_error: false,
                        experimental_content: Vec::new(),
                        provider_options: None,
                        cursor_tool_call_is_error: None,
                    },
                    inference_pb::InferenceToolResultPart {
                        tool_call_id: "call-2".into(),
                        tool_name: "ApplyPatch".into(),
                        result: None,
                        is_error: false,
                        experimental_content: vec![inference_pb::InferenceContentPart {
                            part: Some(inference_pb::inference_content_part::Part::Image(
                                inference_pb::InferenceImagePart {
                                    data: data_url("image/jpeg", &[4, 5]),
                                    mime_type: None,
                                    provider_options: None,
                                },
                            )),
                        }],
                        provider_options: None,
                        cursor_tool_call_is_error: Some(true),
                    },
                ],
            },
        )),
        ..Default::default()
    };
    inference_pb::InferenceStreamRequest {
        messages: vec![
            core(
                inference_pb::InferenceMessageRole::System,
                text("system rules"),
            ),
            user,
            assistant,
            tool,
        ],
        tools: (0..11)
            .map(|index| inference_pb::InferenceAgentTool {
                name: format!("Tool{index}"),
                description: format!("tool {index}"),
                parameters: Some(struct_value(serde_json::json!({
                    "jsonSchema": {
                        "type": "object",
                        "properties": {"path": {"type": "string"}},
                        "required": ["path"],
                    },
                }))),
                custom_tool_format: None,
            })
            .chain(std::iter::once(inference_pb::InferenceAgentTool {
                name: "Shell".into(),
                description: "run a command".into(),
                parameters: Some(struct_value(serde_json::json!({
                    "jsonSchema": {
                        "type": "object",
                        "properties": {
                            "command": {"type": "string"},
                            "sandbox": {"type": "boolean"},
                        },
                        "additionalProperties": false,
                    },
                }))),
                custom_tool_format: None,
            }))
            .collect(),
        provider_defined_tools: vec![inference_pb::InferenceNamedProviderDefinedTool {
            name: "web_search".into(),
            id: "id".into(),
            r#type: "web_search_preview".into(),
            options: None,
        }],
        model_config: Some(inference_pb::InferenceModelConfig {
            max_tokens: Some(1234),
            temperature: Some(0.2),
            ..Default::default()
        }),
        model_id: Some("byok-model".into()),
        invocation_id: Some("wire-1".into()),
        conversation_id: Some("session".into()),
        accepted_unadvertised_tool_names: vec!["Hidden".into()],
        ..Default::default()
    }
}

#[test]
fn maps_every_request_field_that_reaches_a_provider() {
    let spec = ModelSpec::new("byok-model");
    let mapped = model_request(&full_request(), &spec).unwrap();
    assert_eq!(mapped.prompt.instructions, "system rules");
    assert_eq!(mapped.model.model_id, "byok-model");
    assert_eq!(mapped.model.max_output_tokens, Some(1234));
    assert_eq!(mapped.prompt.tools.len(), 12);
    let shell = mapped
        .prompt
        .tools
        .iter()
        .find(|tool| tool.name == "Shell")
        .unwrap();
    assert_eq!(shell.source, ToolSource::DynamicMcp);
    assert_eq!(shell.parameters["additionalProperties"], false);
    assert_eq!(shell.parameters["properties"]["sandbox"]["type"], "boolean");
    assert!(mapped
        .prompt
        .tools
        .iter()
        .all(|tool| tool.description.starts_with("tool ") || tool.description == "run a command"));

    assert_eq!(mapped.history.len(), 4);
    let ProjectedContent::Parts(user) = &mapped.history[0].content else {
        panic!("user parts");
    };
    assert!(matches!(&user[0], ContentPart::Text { text } if text == "look"));
    assert!(matches!(
        &user[1],
        ContentPart::Image { mime_type, data } if mime_type == "image/png" && data == &[1, 2, 3]
    ));

    let ProjectedContent::Assistant {
        text,
        thinking,
        calls,
        parts,
        reasoning,
        provider_message_id,
        openai_phase,
        anthropic_native_content,
        lineage_tag,
        ..
    } = &mapped.history[1].content
    else {
        panic!("assistant");
    };
    assert_eq!(text, "answering");
    assert_eq!(thinking, "plan");
    assert_eq!(reasoning[0].signature.as_deref(), Some("sig"));
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].call_id, "call-1");
    assert_eq!(calls[0].name, "Read");
    assert_eq!(calls[0].arguments["path"], "a.rs");
    assert_eq!(
        calls[1].raw_arguments.as_deref(),
        Some("*** Begin Patch\n*** End Patch")
    );
    assert_eq!(provider_message_id.as_deref(), Some("provider-message"));
    assert_eq!(openai_phase, &OpenAiPhase::Value("commentary".into()));
    assert_eq!(
        anthropic_native_content.as_deref(),
        Some("[{\"type\":\"text\",\"text\":\"native\"}]")
    );
    assert_eq!(lineage_tag.as_deref(), Some("lineage"));
    assert!(matches!(
        parts.as_slice(),
        [
            AssistantPart::Reasoning(_),
            AssistantPart::Text { text },
            AssistantPart::ToolCall(_),
            AssistantPart::ToolCall(_),
        ] if text == "answering"
    ));

    let ProjectedContent::ToolResult(first) = &mapped.history[2].content else {
        panic!("first tool result");
    };
    assert_eq!(first.call_id, "call-1");
    assert_eq!(first.text_view(), "contents");
    assert!(!first.is_error);
    let ProjectedContent::ToolResult(second) = &mapped.history[3].content else {
        panic!("second tool result");
    };
    assert_eq!(second.call_id, "call-2");
    assert!(second.is_error);
    assert!(matches!(&second.parts[0], ToolResultPart::Image { .. }));
    assert!(matches!(
        &second.provider_parts[0],
        ContentPart::Image { mime_type, data } if mime_type == "image/jpeg" && data == &[4, 5]
    ));
}

#[test]
fn rejects_assistant_order_that_does_not_cover_the_message() {
    let mut request = full_request();
    request.messages[2].assistant_part_order =
        vec![inference_pb::InferenceAssistantPartKind::Text as i32];
    let error = model_request(&request, &ModelSpec::new("byok-model")).unwrap_err();
    assert!(error.to_string().contains("assistant_part_order"));
}

#[test]
fn rejects_remote_image_urls_and_ignores_file_parts() {
    let mut request = full_request();
    request.messages[1].content = Some(inference_pb::inference_core_message::Content::Parts(
        inference_pb::InferenceContentParts {
            parts: vec![inference_pb::InferenceContentPart {
                part: Some(inference_pb::inference_content_part::Part::Image(
                    inference_pb::InferenceImagePart {
                        data: "https://example.invalid/a.png".into(),
                        mime_type: None,
                        provider_options: None,
                    },
                )),
            }],
        },
    ));
    assert!(model_request(&request, &ModelSpec::new("byok-model"))
        .unwrap_err()
        .to_string()
        .contains("data URL"));

    let mut request = full_request();
    request.messages[1].content = Some(inference_pb::inference_core_message::Content::Parts(
        inference_pb::InferenceContentParts {
            parts: vec![inference_pb::InferenceContentPart {
                part: Some(inference_pb::inference_content_part::Part::File(
                    inference_pb::InferenceFilePart {
                        data: "data".into(),
                        media_type: "text/plain".into(),
                        filename: Some("a.txt".into()),
                        provider_options: None,
                    },
                )),
            }],
        },
    ));
    let mapped = model_request(&request, &ModelSpec::new("byok-model")).unwrap();
    assert!(matches!(
        &mapped.history[0].content,
        ProjectedContent::Parts(parts) if parts.is_empty()
    ));
}

#[test]
fn custom_tool_format_is_explicitly_ignored() {
    let mut request = full_request();
    request.tools[0].custom_tool_format = Some(inference_pb::InferenceCustomToolFormat {
        r#type: "grammar".into(),
        definition: "root ::= \"x\"".into(),
        syntax: "gbnf".into(),
    });
    let spec = ModelSpec::new("byok-model");
    let mapped = model_request(&request, &spec).unwrap();
    let plain = model_request(&full_request(), &spec).unwrap();
    assert_eq!(
        serde_json::to_vec(&mapped.prompt.tools).unwrap(),
        serde_json::to_vec(&plain.prompt.tools).unwrap(),
        "custom_tool_format has no direct-provider representation and must not change tools"
    );
    assert_eq!(mapped.prompt.tools[0].name, "Tool0");
    assert_eq!(mapped.prompt.tools[0].parameters["type"], "object");
}

#[test]
fn daemon_tool_parameters_unwrap_the_ai_sdk_schema() {
    let mut request = full_request();
    request.tools = vec![
        inference_pb::InferenceAgentTool {
            name: "Shell".into(),
            description: "wrapped".into(),
            parameters: Some(struct_value(serde_json::json!({
                "jsonSchema": {"properties": {"command": {"type": "string"}}},
            }))),
            custom_tool_format: None,
        },
        inference_pb::InferenceAgentTool {
            name: "Read".into(),
            description: "already a schema".into(),
            parameters: Some(struct_value(serde_json::json!({
                "type": "object",
                "properties": {"path": {"type": "string"}},
            }))),
            custom_tool_format: None,
        },
        inference_pb::InferenceAgentTool {
            name: "NoArgs".into(),
            description: "no parameters".into(),
            parameters: None,
            custom_tool_format: None,
        },
    ];
    let mapped = model_request(&request, &ModelSpec::new("byok-model")).unwrap();
    let tools = &mapped.prompt.tools;
    assert_eq!(
        tools[0].parameters,
        serde_json::json!({
            "type": "object",
            "properties": {"command": {"type": "string"}},
        }),
        "the AI SDK schema object must not leak as the function parameters"
    );
    assert_eq!(
        tools[1].parameters,
        serde_json::json!({
            "type": "object",
            "properties": {"path": {"type": "string"}},
        })
    );
    assert_eq!(tools[2].parameters, serde_json::json!({"type": "object"}));
}

#[test]
fn provider_request_bytes_and_appended_prefix_are_stable() {
    let request = full_request();
    let spec = ModelSpec::new("byok-model");
    let first = model_request(&request, &spec).unwrap();
    let second = model_request(&request, &spec).unwrap();
    assert_eq!(
        serde_json::to_vec(&first).unwrap(),
        serde_json::to_vec(&second).unwrap()
    );

    let mut ignored = request.clone();
    ignored.conversation_group_id = Some("group".into());
    ignored.automation_id = Some("automation".into());
    ignored.parent_request_id = Some("parent".into());
    ignored.root_parent_request_id = Some("root".into());
    ignored.parent_agent_tool_call_id = Some("tool".into());
    ignored.subagent_type = Some("explore".into());
    ignored.turn_unit_id = Some("turn".into());
    ignored.turn_unit_type = Some("type".into());
    ignored.originating_flow = Some("flow".into());
    ignored.routing_reason = Some("reason".into());
    ignored.summarized_message_count = Some(7);
    ignored.is_simulated_msg = Some(true);
    ignored.simulated_msg_reason = Some(2);
    ignored.parent_conversation_call = Some(true);
    ignored.system_static_prefix_length = Some(42);
    ignored.compaction_epoch = Some(3);
    ignored.accepted_unadvertised_tool_names = vec!["Hidden".into()];
    ignored.inference_reason = Some(inference_pb::InferenceReason::GeminiVideoSubagent as i32);
    assert_eq!(
        serde_json::to_vec(&model_request(&ignored, &spec).unwrap()).unwrap(),
        serde_json::to_vec(&first).unwrap(),
        "ignored wire fields must not change the provider request"
    );

    let mut appended = request;
    appended.messages.push(core(
        inference_pb::InferenceMessageRole::User,
        text("next turn"),
    ));
    let next = model_request(&appended, &spec).unwrap();
    assert_eq!(
        &next.history[..first.history.len()],
        first.history.as_slice(),
        "previous provider history is an exact prefix"
    );
    assert_eq!(next.prompt.instructions, first.prompt.instructions);
    assert_eq!(
        serde_json::to_vec(&next.prompt.tools).unwrap(),
        serde_json::to_vec(&first.prompt.tools).unwrap()
    );
}

#[test]
fn maps_response_events_and_extended_usage() {
    assert!(matches!(
        response_for_event(&ModelEvent::TextDelta("hi".into())).unwrap().response,
        Some(inference_pb::inference_stream_response::Response::TextPart(part))
            if part.text == "hi" && !part.is_final
    ));
    assert!(response_for_event(&ModelEvent::TextStart).is_none());
    assert!(matches!(
        response_for_event(&ModelEvent::TextEnd).unwrap().response,
        Some(inference_pb::inference_stream_response::Response::TextPart(part)) if part.is_final
    ));
    assert!(response_for_event(&ModelEvent::ThinkingEnd).is_none());
    assert!(response_for_event(&ModelEvent::ToolCallEnd { index: 0 }).is_none());
    let thinking = response_for_event(&ModelEvent::ThinkingDelta("why".into())).unwrap();
    assert!(matches!(
        thinking.response,
        Some(inference_pb::inference_stream_response::Response::ThinkingPart(part))
            if part.text == "why"
                && part.signature.is_none()
                && part.model_name.is_none()
                && part.is_already_summarized.is_none()
    ));
    let call = response_for_event(&ModelEvent::ToolCallStart {
        index: 0,
        call_id: "call-1".into(),
        name: "Read".into(),
    })
    .unwrap();
    assert!(matches!(
        call.response,
        Some(inference_pb::inference_stream_response::Response::ToolCallPart(part))
            if part.tool_call_id == "call-1" && part.tool_name == "Read"
    ));
    let delta = response_for_event(&ModelEvent::ToolCallArgumentsDelta {
        index: 0,
        delta: "{\"path\"".into(),
    })
    .unwrap();
    assert!(matches!(
        delta.response,
        Some(inference_pb::inference_stream_response::Response::ToolCallPart(part))
            if part.args == "{\"path\""
    ));
    assert!(response_for_event(&ModelEvent::Done(crate::provider::FinishReason::Stop)).is_none());
    let usage = response_for_event(&ModelEvent::Usage(Usage {
        input_tokens: Some(100),
        context_input_tokens: Some(100),
        output_tokens: Some(20),
        total_tokens: Some(120),
        cache_read_tokens: Some(30),
        cache_write_tokens: Some(10),
        reasoning_tokens: Some(5),
    }))
    .unwrap();
    assert!(matches!(
        usage.response,
        Some(inference_pb::inference_stream_response::Response::Usage(info))
            if info.prompt_tokens == 100 && info.completion_tokens == 20 && info.total_tokens == Some(120)
    ));
    let mut spec = ModelSpec::new("model");
    spec.max_output_tokens = Some(4096);
    spec.context_window_tokens = Some(200_000);
    let extended = extended_usage(
        Usage {
            input_tokens: Some(100),
            context_input_tokens: Some(100),
            output_tokens: Some(20),
            total_tokens: Some(120),
            cache_read_tokens: Some(30),
            cache_write_tokens: Some(10),
            reasoning_tokens: Some(5),
        },
        &spec,
    );
    assert_eq!(extended.input_tokens, 60);
    assert_eq!(extended.output_tokens, 20);
    assert_eq!(extended.cache_read_tokens, 30);
    assert_eq!(extended.cache_write_tokens, 10);
    assert_eq!(extended.reasoning_tokens, Some(5));
    assert_eq!(
        extended.max_tokens, 200_000,
        "the runtime uses this value as the context window for compaction"
    );
    // The output limit is a separate provider-body concern; it must not leak
    // into the context-window field.
    assert_eq!(spec.max_output_tokens, Some(4096));
    let without_context = extended_usage(Usage::default(), &ModelSpec::new("model"));
    assert_eq!(without_context.max_tokens, 0);
}

#[test]
fn first_output_timing_is_measured_or_omitted() {
    let started = std::time::Instant::now();
    let dispatch = started + std::time::Duration::from_millis(5);
    let first = started + std::time::Duration::from_millis(12);
    let timing = first_output_timing(started, dispatch, first).expect("timing");
    assert!((timing.server_dispatch_ms - 5.0).abs() < 0.001);
    assert!((timing.provider_ttft_ms - 7.0).abs() < 0.001);
    assert!((timing.server_first_output_ms - 12.0).abs() < 0.001);
    assert!(first_output_timing(started, dispatch, dispatch).is_none());
    assert!(first_output_timing(started, dispatch, started).is_none());
}

#[test]
fn maps_stream_errors_to_wire_categories() {
    fn class(error: &Error) -> (String, i32, bool, bool) {
        let response = error_response(error);
        let Some(inference_pb::inference_stream_response::Response::Error(error)) =
            response.response
        else {
            panic!("error response");
        };
        (
            error.code,
            error.error_type,
            error.is_input_token_limit_error,
            error.is_output_token_limit_error,
        )
    }
    fn status(code: u16, message: &str) -> Error {
        Error::ProviderStatus {
            status: axum::http::StatusCode::from_u16(code).unwrap(),
            message: message.into(),
        }
    }
    let input = inference_pb::InferenceStreamErrorType::InputTokenLimit as i32;
    let output = inference_pb::InferenceStreamErrorType::OutputTokenLimit as i32;

    assert_eq!(
        class(&status(429, "slow down")),
        (
            "rate-limit".into(),
            inference_pb::InferenceStreamErrorType::RateLimit as i32,
            false,
            false
        )
    );
    for message in [
        "maximum context length is 128000 tokens",
        "prompt is too long: 208310 tokens > 200000 maximum",
        "Your input exceeds the context window of this model",
        "input token limit exceeded",
    ] {
        assert_eq!(
            class(&status(400, message)),
            ("input-token-limit".into(), input, true, false),
            "{message}"
        );
    }
    assert_eq!(
        class(&status(413, "request entity too large")),
        ("input-token-limit".into(), input, true, false)
    );
    for message in [
        "invalid tool schema",
        "Unrecognized request argument supplied: max_tokens",
        "max_tokens must be positive",
    ] {
        assert_eq!(
            class(&status(400, message)),
            (
                "provider-error".into(),
                inference_pb::InferenceStreamErrorType::Unknown as i32,
                false,
                false
            ),
            "a generic 400 that mentions max_tokens is not an output limit: {message}"
        );
    }
    for message in [
        "max_tokens: 100000 > 64000, which is the maximum allowed number of output tokens",
        "You requested 5000 tokens but the model supports at most 4096; exceeded max output tokens",
        "max_tokens is too large: 5000. This model supports at most 4096 completion tokens",
    ] {
        assert_eq!(
            class(&status(400, message)),
            ("output-token-limit".into(), output, false, true),
            "{message}"
        );
    }
    for (code, message, expected, kind) in [
        (
            401,
            "bad key",
            "authentication",
            inference_pb::InferenceStreamErrorType::Authentication,
        ),
        (
            403,
            "no access",
            "permission",
            inference_pb::InferenceStreamErrorType::Permission,
        ),
        (
            502,
            "bad gateway",
            "overloaded",
            inference_pb::InferenceStreamErrorType::Overloaded,
        ),
    ] {
        let (wire, actual, input_limit, output_limit) = class(&status(code, message));
        assert_eq!(wire, expected);
        assert_eq!(actual, kind as i32);
        assert!(!input_limit && !output_limit);
    }
    // SSE error events carry no HTTP status; the provider message decides.
    assert_eq!(
        class(&Error::Provider("Anthropic error: Overloaded".into())),
        (
            "overloaded".into(),
            inference_pb::InferenceStreamErrorType::Overloaded as i32,
            false,
            false
        )
    );
    assert_eq!(
        class(&Error::Provider(
            "Anthropic error: rate_limit_error: Number of requests has exceeded your rate limit"
                .into()
        )),
        (
            "rate-limit".into(),
            inference_pb::InferenceStreamErrorType::RateLimit as i32,
            false,
            false
        )
    );
    assert_eq!(
        class(&Error::ProviderRefusal("filtered".into())),
        (
            "content-filter".into(),
            inference_pb::InferenceStreamErrorType::ContentFilter as i32,
            false,
            false
        )
    );
    assert_eq!(
        class(&Error::Cancelled),
        (
            "cancelled".into(),
            inference_pb::InferenceStreamErrorType::Unknown as i32,
            false,
            false
        )
    );
}

#[test]
fn response_info_carries_the_complete_assistant_message() {
    let mut state = StreamAccumulator::default();
    for event in [
        ModelEvent::ResponseMetadata {
            id: "resp-1".into(),
            model: "upstream".into(),
            created_at: 123,
        },
        ModelEvent::ThinkingStart,
        ModelEvent::ThinkingDelta("think".into()),
        ModelEvent::ThinkingEnd,
        ModelEvent::TextStart,
        ModelEvent::TextDelta("answer".into()),
        ModelEvent::TextEnd,
        ModelEvent::ToolCallStart {
            index: 0,
            call_id: "call-1".into(),
            name: "Read".into(),
        },
        ModelEvent::ToolCallArgumentsDelta {
            index: 0,
            delta: "{\"path\":\"a.rs\"}".into(),
        },
        ModelEvent::ToolCallEnd { index: 0 },
        ModelEvent::ProviderReplayState(ProviderReplayState {
            provider_kind: "anthropic".into(),
            value: serde_json::json!({"blocks": [
                {"index": 0, "type": "thinking", "thinking": "think", "signature": "sig"}
            ]}),
        }),
    ] {
        state.apply_event(&event);
    }
    let response = response_info(&state, &ModelSpec::new("byok-model"));
    let Some(inference_pb::inference_stream_response::Response::ResponseInfo(info)) =
        response.response
    else {
        panic!("response info");
    };
    assert_eq!(info.id, "resp-1");
    assert_eq!(info.model, "upstream");
    assert_eq!(info.created_at, 123);
    assert_eq!(info.messages.len(), 1);
    assert!(info.error_message.is_none());
    assert!(info.inference_extra_data.is_none());
    assert!(info.supports_self_summary.is_none());
    assert!(info.early_compaction_context_token_threshold.is_none());
    assert!(info.self_summary_flavor.is_none());
    let message = &info.messages[0];
    assert_eq!(
        message.role,
        inference_pb::InferenceMessageRole::Assistant as i32
    );
    assert!(message.tool_result.is_none());
    assert_eq!(message.content.as_deref(), Some("answer"));
    assert_eq!(message.tool_calls[0].tool_call_id, "call-1");
    assert_eq!(
        message.tool_calls[0].raw_tool_call_args.as_deref(),
        Some("{\"path\":\"a.rs\"}")
    );
    assert_eq!(
        message.tool_calls[0]
            .args
            .as_ref()
            .unwrap()
            .fields
            .get("path")
            .and_then(|value| match value.kind.as_ref() {
                Some(prost_types::value::Kind::StringValue(text)) => Some(text.as_str()),
                _ => None,
            }),
        Some("a.rs")
    );
    assert_eq!(message.reasoning_parts[0].signature.as_deref(), Some("sig"));
    assert_eq!(message.model_provider_message_id.as_deref(), Some("resp-1"));
    assert_eq!(
        message.assistant_part_order,
        vec![
            inference_pb::InferenceAssistantPartKind::Reasoning as i32,
            inference_pb::InferenceAssistantPartKind::Text as i32,
            inference_pb::InferenceAssistantPartKind::ToolCall as i32,
        ]
    );
    assert_eq!(message.assistant_text_parts, vec!["answer"]);
    let native: Vec<serde_json::Value> =
        serde_json::from_str(message.anthropic_native_content.as_deref().unwrap()).unwrap();
    assert_eq!(native[0]["type"], "thinking");
    assert_eq!(native[0]["signature"], "sig");
    assert_eq!(native[1]["type"], "text");
    assert_eq!(native[2]["type"], "tool_use");
    assert!(message.openai_phase.is_none());
    assert!(message.lineage_tag.is_none());
}

#[test]
fn response_info_preserves_interleaved_part_order() {
    let mut state = StreamAccumulator::default();
    for event in [
        ModelEvent::ThinkingStart,
        ModelEvent::ThinkingDelta("first".into()),
        ModelEvent::ThinkingEnd,
        ModelEvent::TextStart,
        ModelEvent::TextDelta("answer".into()),
        ModelEvent::TextEnd,
        ModelEvent::ToolCallStart {
            index: 0,
            call_id: "call-1".into(),
            name: "Read".into(),
        },
        ModelEvent::ToolCallEnd { index: 0 },
        ModelEvent::ThinkingStart,
        ModelEvent::ThinkingDelta("second".into()),
        ModelEvent::ThinkingEnd,
        ModelEvent::ProviderReplayState(ProviderReplayState {
            provider_kind: "anthropic".into(),
            value: serde_json::json!({"blocks": [
                {"index": 0, "type": "thinking", "thinking": "first", "signature": "sig-first"},
                {"index": 1, "type": "thinking", "thinking": "second", "signature": "sig-second"}
            ]}),
        }),
    ] {
        state.apply_event(&event);
    }
    let response = response_info(&state, &ModelSpec::new("claude"));
    let Some(inference_pb::inference_stream_response::Response::ResponseInfo(info)) =
        response.response
    else {
        panic!("response info");
    };
    let message = &info.messages[0];
    assert_eq!(
        message.assistant_part_order,
        vec![
            inference_pb::InferenceAssistantPartKind::Reasoning as i32,
            inference_pb::InferenceAssistantPartKind::Text as i32,
            inference_pb::InferenceAssistantPartKind::ToolCall as i32,
            inference_pb::InferenceAssistantPartKind::Reasoning as i32,
        ]
    );
    assert_eq!(message.assistant_text_parts, vec!["answer"]);
    let native: Vec<serde_json::Value> =
        serde_json::from_str(message.anthropic_native_content.as_deref().unwrap()).unwrap();
    assert_eq!(native.len(), 4);
    assert_eq!(native[0]["type"], "thinking");
    assert_eq!(native[1]["type"], "text");
    assert_eq!(native[2]["type"], "tool_use");
    assert_eq!(native[3]["type"], "thinking");
    assert_eq!(native[3]["signature"], "sig-second");
}

#[test]
fn wrapped_anthropic_replay_preserves_each_thinking_block_once() {
    let replay = ProviderReplayState {
        provider_kind: "anthropic".into(),
        // The live ProviderRouter wraps replay state with its persistence route.
        value: serde_json::json!({"route": "scope", "payload": {"blocks": [
            {"index": 0, "type": "thinking", "thinking": "A", "signature": "sigA"},
            {"index": 1, "type": "thinking", "thinking": "B", "signature": "sigB"},
            {"index": 2, "type": "redacted_thinking", "data": "opaque"},
        ]}}),
    };
    let mut state = StreamAccumulator::default();
    for event in [
        ModelEvent::ThinkingStart,
        ModelEvent::ThinkingDelta("A".into()),
        ModelEvent::ThinkingEnd,
        ModelEvent::ThinkingStart,
        ModelEvent::ThinkingDelta("B".into()),
        ModelEvent::ThinkingEnd,
        ModelEvent::ProviderReplayState(replay.clone()),
    ] {
        state.apply_event(&event);
    }

    let responses = replay_responses(&replay);
    assert_eq!(responses.len(), 3);
    assert!(matches!(
        responses[0].response,
        Some(inference_pb::inference_stream_response::Response::ThinkingPart(ref part))
            if part.signature.as_deref() == Some("sigA") && part.text.is_empty()
    ));
    assert!(matches!(
        responses[1].response,
        Some(inference_pb::inference_stream_response::Response::ThinkingPart(ref part))
            if part.signature.as_deref() == Some("sigB")
    ));
    assert!(matches!(
        responses[2].response,
        Some(inference_pb::inference_stream_response::Response::ThinkingPart(ref part))
            if part.redacted_data.as_deref() == Some("opaque")
    ));
    let info = response_info(&state, &ModelSpec::new("claude"));
    let Some(inference_pb::inference_stream_response::Response::ResponseInfo(info)) = info.response
    else {
        panic!("response info");
    };
    assert_eq!(info.messages[0].reasoning_parts.len(), 3);
    assert_eq!(
        info.messages[0].reasoning_parts[1].signature.as_deref(),
        Some("sigB")
    );
    assert!(info.messages[0].reasoning_parts[2].is_redacted);
}

#[test]
fn wrapped_responses_reasoning_reaches_response_info_with_text() {
    let replay = ProviderReplayState {
        provider_kind: "openai_responses".into(),
        value: serde_json::json!({"route": "scope", "payload": {"items": [
            {"type": "reasoning", "encrypted_content": "encrypted"},
            {"type": "message", "content": "ignored"},
        ]}}),
    };
    let mut state = StreamAccumulator::default();
    for event in [
        ModelEvent::TextStart,
        ModelEvent::TextDelta("answer".into()),
        ModelEvent::TextEnd,
        ModelEvent::ProviderReplayState(replay.clone()),
    ] {
        state.apply_event(&event);
    }
    let info = response_info(&state, &ModelSpec::new("gpt-5"));
    let Some(inference_pb::inference_stream_response::Response::ResponseInfo(info)) = info.response
    else {
        panic!("response info");
    };
    assert_eq!(info.messages[0].content.as_deref(), Some("answer"));
    assert_eq!(info.messages[0].reasoning_parts.len(), 1);
    assert!(info.messages[0].reasoning_parts[0].is_redacted);
    let responses = replay_responses(&replay);
    assert_eq!(responses.len(), 1);
}

#[test]
fn plugin_replay_survives_checkpoint_round_trip() {
    for replay in [
        ProviderReplayState {
            provider_kind: "openai_responses".into(),
            value: serde_json::json!({
                "route": "route-a",
                "payload": {"items": [{"type": "reasoning", "id": "rs-plugin", "encrypted_content": "enc-plugin"}]}
            }),
        },
        ProviderReplayState {
            provider_kind: "openai_chat".into(),
            value: serde_json::json!({
                "route": "route-a",
                "payload": {"reasoning_content": "plugin reasoning"}
            }),
        },
    ] {
        let mut state = StreamAccumulator::default();
        state.apply_event(&ModelEvent::ProviderReplayState(replay.clone()));
        let response = response_info(&state, &ModelSpec::new("plugin-model"));
        let Some(inference_pb::inference_stream_response::Response::ResponseInfo(info)) =
            response.response
        else {
            panic!("response info")
        };
        let message = info.messages.first().expect("checkpoint assistant message");
        let request = inference_pb::InferenceStreamRequest {
            messages: vec![inference_pb::InferenceCoreMessage {
                role: inference_pb::InferenceMessageRole::Assistant as i32,
                content: message
                    .content
                    .as_deref()
                    .map(|text| inference_pb::inference_core_message::Content::Text(text.into())),
                tool_calls: message.tool_calls.clone(),
                reasoning_parts: message.reasoning_parts.clone(),
                model_provider_message_id: message.model_provider_message_id.clone(),
                openai_phase: message.openai_phase.clone(),
                openai_phase_null: message.openai_phase_null,
                assistant_part_order: message.assistant_part_order.clone(),
                assistant_text_parts: message.assistant_text_parts.clone(),
                anthropic_native_content: message.anthropic_native_content.clone(),
                lineage_tag: message.lineage_tag.clone(),
                ..Default::default()
            }],
            ..Default::default()
        };

        let mapped = model_request(&request, &ModelSpec::new("plugin-model")).unwrap();
        let ProjectedContent::Assistant { replay_state, .. } = &mapped.history[0].content else {
            panic!("assistant history")
        };
        assert_eq!(replay_state.as_ref(), Some(&replay));
    }
}

#[test]
fn wrapped_responses_phase_is_mapped_only_when_attributable() {
    fn project(items: serde_json::Value) -> (OpenAiPhase, OpenAiPhase) {
        let replay = ProviderReplayState {
            provider_kind: "openai_responses".into(),
            value: serde_json::json!({"route": "scope", "payload": {"items": items}}),
        };
        let mut state = StreamAccumulator::default();
        for event in [
            ModelEvent::TextStart,
            ModelEvent::TextDelta("answer".into()),
            ModelEvent::TextEnd,
            ModelEvent::ProviderReplayState(replay),
        ] {
            state.apply_event(&event);
        }
        let info = response_info(&state, &ModelSpec::new("gpt-5"));
        let Some(inference_pb::inference_stream_response::Response::ResponseInfo(info)) =
            info.response
        else {
            panic!("response info");
        };
        let message = info.messages[0].clone();
        let request = inference_pb::InferenceStreamRequest {
            messages: vec![inference_pb::InferenceCoreMessage {
                role: inference_pb::InferenceMessageRole::Assistant as i32,
                content: message
                    .content
                    .as_deref()
                    .map(|text| inference_pb::inference_core_message::Content::Text(text.into())),
                reasoning_parts: message.reasoning_parts.clone(),
                openai_phase: message.openai_phase.clone(),
                openai_phase_null: message.openai_phase_null,
                ..Default::default()
            }],
            ..Default::default()
        };
        let mapped = model_request(&request, &ModelSpec::new("plugin-model")).unwrap();
        let ProjectedContent::Assistant { openai_phase, .. } = &mapped.history[0].content else {
            panic!("assistant history");
        };
        let proto_phase = match message.openai_phase {
            Some(phase) => OpenAiPhase::Value(phase),
            None if message.openai_phase_null == Some(true) => OpenAiPhase::Null,
            None => OpenAiPhase::Unset,
        };
        assert_eq!(
            openai_phase, &proto_phase,
            "canonical replay and checkpoint projection must agree"
        );
        (proto_phase, openai_phase.clone())
    }

    assert_eq!(
        project(serde_json::json!([
            {"type": "reasoning", "encrypted_content": "encrypted"},
            {"type": "message", "role": "assistant", "phase": "commentary", "content": "answer"},
        ]))
        .0,
        OpenAiPhase::Value("commentary".into())
    );
    assert_eq!(
        project(serde_json::json!([
            {"type": "message", "role": "assistant", "phase": null, "content": "answer"},
        ]))
        .0,
        OpenAiPhase::Null
    );
    assert_eq!(
        project(serde_json::json!([
            {"type": "message", "role": "assistant", "content": "answer"},
        ]))
        .0,
        OpenAiPhase::Unset
    );

    // One merged assistant message cannot carry two provider phases.
    assert_eq!(
        project(serde_json::json!([
            {"type": "message", "role": "assistant", "phase": "commentary", "content": "answer"},
            {"type": "message", "role": "assistant", "phase": "final_answer", "content": "answer"},
        ]))
        .0,
        OpenAiPhase::Unset
    );
}

#[test]
fn content_part_provider_options_are_explicitly_ignored() {
    let plain = model_request(&full_request(), &ModelSpec::new("byok-model")).unwrap();
    let mut with_options = full_request();
    if let Some(inference_pb::inference_core_message::Content::Parts(parts)) =
        with_options.messages[1].content.as_mut()
    {
        for part in &mut parts.parts {
            match part.part.as_mut() {
                Some(inference_pb::inference_content_part::Part::Text(text)) => {
                    text.provider_options = Some(Default::default());
                }
                Some(inference_pb::inference_content_part::Part::Image(image)) => {
                    image.provider_options = Some(Default::default());
                }
                Some(inference_pb::inference_content_part::Part::File(file)) => {
                    file.provider_options = Some(Default::default());
                }
                None => {}
            }
        }
    }
    if let Some(inference_pb::inference_core_message::Content::ToolContent(content)) =
        with_options.messages[3].content.as_mut()
    {
        for part in &mut content.parts {
            part.provider_options = Some(Default::default());
        }
    }
    let mapped = model_request(&with_options, &ModelSpec::new("byok-model")).unwrap();
    assert_eq!(
        serde_json::to_vec(&mapped).unwrap(),
        serde_json::to_vec(&plain).unwrap(),
        "provider_options have no direct-provider mapping and must not change the request"
    );
}

#[tokio::test]
async fn unsupported_agent_mode_is_rejected_before_provider_dispatch() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct RecordingSink {
        frames: std::sync::Mutex<Vec<Vec<u8>>>,
    }
    impl FrameSink for RecordingSink {
        fn id(&self) -> &str {
            "test-lifecycle"
        }
        fn send<'a>(
            &'a self,
            frame: OutboundFrame,
        ) -> futures_util::future::BoxFuture<'a, std::result::Result<(), ipc::Error>> {
            Box::pin(async move {
                self.frames.lock().expect("frames").push(frame.encode()?);
                Ok(())
            })
        }
    }
    struct CountingProvider {
        streams: AtomicUsize,
    }
    impl Provider for CountingProvider {
        fn stream(
            &self,
            _invocation: ModelInvocation,
            _cancellation: CancellationToken,
        ) -> crate::provider::ProviderStream {
            self.streams.fetch_add(1, Ordering::SeqCst);
            Box::pin(futures_util::stream::empty())
        }
    }

    let directory = tempfile::tempdir().unwrap();
    let store = crate::store::Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("store.db").display()
    ))
    .await
    .unwrap();
    let provider = Arc::new(CountingProvider {
        streams: AtomicUsize::new(0),
    });
    let service = InferenceService::new(store.clone(), provider.clone());
    let request = inference_pb::RunInferenceRunRequest {
        conversation_id: "session".into(),
        agent_mode: Some("project".into()),
        ..Default::default()
    };
    let outbound = OutboundFrame::from_node(FrameType::InferenceRunRequest, "test-lifecycle")
        .value("correlation_id", json!(1))
        .string("inference_run_id", "run-1")
        .string("session_id", "session")
        .string("request_id", "request-1")
        .binary(request.encode_to_vec())
        .value(
            "model_selection",
            json!({"kind": "local", "id": "model", "parameters": {}}),
        )
        .string("model_config_fingerprint", "0".repeat(64));
    let frame = ipc::decode_frame(&outbound.encode().unwrap(), ipc::Direction::NodeToRust)
        .expect("decode run request");
    let sink = Arc::new(RecordingSink {
        frames: std::sync::Mutex::new(Vec::new()),
    });
    service
        .handle_run_request(&frame, sink.clone(), Some(&Default::default()))
        .await
        .unwrap();
    assert_eq!(provider.streams.load(Ordering::SeqCst), 0);
    assert!(store.llm_calls(10).await.unwrap().is_empty());
    let frames = sink.frames.lock().unwrap();
    assert_eq!(frames.len(), 1);
    let error = ipc::decode_frame(&frames[0], ipc::Direction::RustToNode).unwrap();
    assert_eq!(error.kind(), FrameType::Error);
    assert_eq!(error.string("code"), Some("unsupported-agent-mode"));
}

#[tokio::test]
async fn concurrent_invocations_are_isolated_and_finish_cancels_all() {
    let run = Arc::new(RunRecord::test());
    let first = run.admit_invoke("wire-a", 1).await.unwrap();
    let second = run.admit_invoke("wire-b", 2).await.unwrap();
    assert_eq!(run.cancel_invocation("wire-a").await, Some("cancelled"));
    assert!(first.cancel.is_cancelled());
    assert!(!second.cancel.is_cancelled());
    assert!(run.suppress("wire-a").await);
    assert!(!run.suppress("wire-b").await);
    let (status, cancelled) = run.finish().await;
    assert_eq!(status, "finished");
    assert_eq!(cancelled, vec!["wire-b".to_owned()]);
    assert!(second.cancel.is_cancelled());
    assert!(run.suppress("wire-b").await);
    assert_eq!(
        run.admit_invoke("wire-c", 3).await.unwrap_err(),
        "invocation-finished"
    );
    assert_eq!(
        run.finish().await,
        ("already_finished", vec!["wire-b".to_owned()])
    );
    let state = run.state.lock().await;
    assert!(state.invocations.is_empty());
    assert_eq!(state.cancelled.len(), 2);
}

#[test]
fn agent_modes_and_requested_model_variants_are_validated() {
    for mode in metadata::WIRE_AGENT_MODES {
        metadata::validate_agent_mode(Some(mode)).unwrap();
    }
    metadata::validate_agent_mode(None).unwrap();
    metadata::validate_agent_mode(Some("")).unwrap();
    metadata::validate_agent_mode(Some("unspecified")).unwrap();
    for mode in ["project", "custom", "spec", "chat", "triage"] {
        assert!(metadata::validate_agent_mode(Some(mode))
            .unwrap_err()
            .to_string()
            .contains("unsupported-agent-mode"));
    }
    assert!(requested_model_matches("abcdef12", "abcdef12"));
    assert!(requested_model_matches("abcdef12-200k", "abcdef12"));
    assert!(requested_model_matches(
        "abcdef12[context=200k]",
        "abcdef12"
    ));
    assert!(!requested_model_matches("abcdef13", "abcdef12"));
    assert!(!requested_model_matches("abcdef12x", "abcdef12"));
}

#[test]
fn selection_parameters_are_reexported_for_run_ready() {
    let selection = ModelSelection::Local {
        id: "model".into(),
        parameters: SelectionParameters {
            context: Some("200k".into()),
            reasoning: Some("high".into()),
            fast: Some(true),
        },
    };
    assert_eq!(selection.id(), "model");
    assert_eq!(selection.parameters().reasoning.as_deref(), Some("high"));
}

// Service-level evidence: the real `InferenceService` admission and
// `stream_invocation` loop drive a real `ProviderRouter` against a local SSE
// server. Only frame delivery is captured by a test sink.

#[derive(Default)]
struct ServiceSink {
    frames: std::sync::Mutex<Vec<Vec<u8>>>,
}

impl FrameSink for ServiceSink {
    fn id(&self) -> &str {
        "service-lifecycle"
    }

    fn send<'a>(
        &'a self,
        frame: OutboundFrame,
    ) -> futures_util::future::BoxFuture<'a, std::result::Result<(), ipc::Error>> {
        Box::pin(async move {
            self.frames.lock().expect("frames").push(frame.encode()?);
            Ok(())
        })
    }
}

struct ServiceHarness {
    _directory: tempfile::TempDir,
    store: Store,
    service: Arc<InferenceService>,
    model_hash: String,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for ServiceHarness {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn service_model_input(model_type: ModelType, address: std::net::SocketAddr) -> ModelConfigInput {
    let anthropic = matches!(&model_type, ModelType::Anthropic);
    ModelConfigInput {
        sort_order: 0,
        display_name: "Service Model".into(),
        group_name: None,
        model_type,
        base_url: format!("http://{address}"),
        use_full_url: true,
        api_key: "test-key".into(),
        tooltip_data: "service".into(),
        model_id: if anthropic { "claude" } else { "gpt-5" }.into(),
        fast_model_id: String::new(),
        default_context: None,
        default_effort: None,
        effort_options: Vec::new(),
        context_options: Vec::new(),
        openai_endpoint: if anthropic {
            String::new()
        } else {
            OPENAI_RESPONSES_ENDPOINT.into()
        },
        openai_extra_params_enabled: false,
        openai_extra_params: json!({}),
        custom_headers_enabled: false,
        custom_headers: json!({}),
        anthropic_extra_params_enabled: false,
        anthropic_extra_params: json!({}),
        context_window_tokens: Some(200_000),
        max_completion_tokens: Some(4096),
        anthropic_max_tokens: Some(4096),
        thinking_budget_tokens: None,
        supports_images: false,
    }
}

async fn service_harness(app: axum::Router, model_type: ModelType) -> ServiceHarness {
    let directory = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let store = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("service.db").display()
    ))
    .await
    .unwrap();
    let model = store
        .create_model(&service_model_input(model_type, address))
        .await
        .unwrap();
    let runtime = PluginRuntime::at(directory.path().join("plugins/runtime")).unwrap();
    let plugins = PluginRegistry::at(
        store.clone(),
        runtime,
        "test".into(),
        directory.path().to_path_buf(),
    )
    .unwrap();
    let router = ProviderRouter::new(
        store.clone(),
        plugins,
        NetworkClients::new(store.clone()),
        Duration::from_secs(10),
        Duration::from_secs(10),
    );
    let service = Arc::new(InferenceService::new(store.clone(), Arc::new(router)));
    ServiceHarness {
        _directory: directory,
        store,
        service,
        model_hash: model.model_hash,
        server,
    }
}

async fn start_run(harness: &ServiceHarness, sink: &Arc<ServiceSink>) {
    let selection = ModelSelection::Local {
        id: harness.model_hash.clone(),
        parameters: SelectionParameters::default(),
    };
    let config = harness
        .store
        .model(&harness.model_hash)
        .await
        .unwrap()
        .expect("configured model");
    let fingerprint = metadata::ResolvedModel::builtin(selection.clone(), &config).fingerprint;
    let request = inference_pb::RunInferenceRunRequest {
        conversation_id: "session".into(),
        agent_mode: Some("agent".into()),
        ..Default::default()
    };
    let outbound = OutboundFrame::from_node(FrameType::InferenceRunRequest, sink.id())
        .value("correlation_id", json!(1))
        .string("inference_run_id", "run-1")
        .string("session_id", "session")
        .string("request_id", "request-1")
        .binary(request.encode_to_vec())
        .value("model_selection", serde_json::to_value(&selection).unwrap())
        .string("model_config_fingerprint", fingerprint);
    let frame = ipc::decode_frame(&outbound.encode().unwrap(), ipc::Direction::NodeToRust)
        .expect("decode run request");
    harness
        .service
        .handle_run_request(&frame, sink.clone(), Some(&Default::default()))
        .await
        .unwrap();
}

async fn invoke(harness: &ServiceHarness, sink: &Arc<ServiceSink>, wire_id: &str, prompt: &str) {
    let request = inference_pb::InferenceStreamRequest {
        messages: vec![core(inference_pb::InferenceMessageRole::User, text(prompt))],
        model_id: Some(harness.model_hash.clone()),
        invocation_id: Some(wire_id.into()),
        conversation_id: Some("session".into()),
        ..Default::default()
    };
    let outbound = OutboundFrame::from_node(FrameType::InferenceInvoke, sink.id())
        .value("correlation_id", json!(2))
        .string("inference_run_id", "run-1")
        .string("wire_invocation_id", wire_id)
        .binary(
            inference_pb::RunInferenceInvokeModel {
                invocation_id: wire_id.into(),
                request: Some(request),
                ..Default::default()
            }
            .encode_to_vec(),
        );
    let frame = ipc::decode_frame(&outbound.encode().unwrap(), ipc::Direction::NodeToRust)
        .expect("decode invoke");
    harness
        .service
        .handle_invoke_with_sink(&frame, sink.clone())
        .await
        .unwrap();
}

fn decoded_frames(sink: &ServiceSink) -> Vec<ipc::Frame> {
    sink.frames
        .lock()
        .expect("frames")
        .iter()
        .map(|wire| ipc::decode_frame(wire, ipc::Direction::RustToNode).expect("decode frame"))
        .collect()
}

async fn wait_for_end_frames(sink: &ServiceSink, expected: usize) -> Vec<ipc::Frame> {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let frames = decoded_frames(sink);
            let ends = frames
                .iter()
                .filter(|frame| {
                    frame.kind() == FrameType::InferenceStream
                        && frame.field("end") == Some(&json!(true))
                })
                .count();
            if ends >= expected {
                return frames;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("invocation streams ended")
}

fn stream_responses(frames: &[ipc::Frame]) -> Vec<inference_pb::InferenceStreamResponse> {
    frames
        .iter()
        .filter(|frame| frame.kind() == FrameType::InferenceStream)
        .filter_map(|frame| frame.binary())
        .map(|bytes| inference_pb::InferenceStreamResponse::decode(bytes).expect("stream response"))
        .collect()
}

#[tokio::test]
async fn lifecycle_recovery_excludes_a_concurrent_commit_call() {
    let app = axum::Router::new().route("/", axum::routing::post(std::future::pending::<()>));
    let harness = service_harness(app, ModelType::OpenAi).await;
    let sink = Arc::new(ServiceSink::default());
    start_run(&harness, &sink).await;
    invoke(&harness, &sink, "wire-running", "hold").await;
    let node_call = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let calls = harness.store.llm_calls(10).await.unwrap();
            if let Some(call) = calls
                .into_iter()
                .find(|call| call.conversation_id == "session")
            {
                break call;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("Node provider call started");
    assert_eq!(node_call.status, "running");

    harness
        .store
        .start_llm_call(&crate::model::NewLlmCall {
            call_id: "commit-call".into(),
            invocation_id: "commit-invocation".into(),
            conversation_id: "commit-conversation".into(),
            provider_call_index: 0,
            model_hash: Some(harness.model_hash.clone()),
            provider_type: crate::model::ProviderType::OpenAiResponses,
            provider_url: "https://provider.invalid".into(),
            request_type: crate::model::ProviderType::OpenAiResponses,
            request_url: "https://provider.invalid/responses".into(),
            model_id: "gpt-5".into(),
            display_name: "Commit".into(),
            reasoning_effort: None,
            context_window_tokens: None,
            fast: false,
            message_count: 1,
            tool_count: 0,
            detailed: false,
        })
        .await
        .unwrap();

    harness.service.recover_interrupted(sink.id()).await;

    assert_eq!(
        harness
            .store
            .llm_call(&node_call.call_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        "interrupted"
    );
    assert_eq!(
        harness
            .store
            .llm_call("commit-call")
            .await
            .unwrap()
            .unwrap()
            .status,
        "running"
    );
    harness
        .store
        .finish_llm_call("commit-call", "completed", Some("stop"), 1, None, None)
        .await
        .unwrap();
    assert_eq!(
        harness
            .store
            .llm_call("commit-call")
            .await
            .unwrap()
            .unwrap()
            .status,
        "completed"
    );
    harness.service.close_lifecycle(sink.id()).await;
}

const ANTHROPIC_REPLAY_SSE: &str = concat!(
    "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg-1\",\"model\":\"claude\"}}\n\n",
    "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"A\",\"signature\":\"sigA\"}}\n\n",
    "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
    "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"B\",\"signature\":\"sigB\"}}\n\n",
    "data: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
    "data: {\"type\":\"content_block_start\",\"index\":2,\"content_block\":{\"type\":\"redacted_thinking\",\"data\":\"opaque\"}}\n\n",
    "data: {\"type\":\"content_block_stop\",\"index\":2}\n\n",
    "data: {\"type\":\"content_block_start\",\"index\":3,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
    "data: {\"type\":\"content_block_delta\",\"index\":3,\"delta\":{\"type\":\"text_delta\",\"text\":\"answer\"}}\n\n",
    "data: {\"type\":\"content_block_stop\",\"index\":3}\n\n",
    "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n",
    "data: {\"type\":\"message_stop\"}\n\n",
);

#[tokio::test]
async fn service_streams_real_router_replay_into_response_info() {
    let app = axum::Router::new().route(
        "/",
        axum::routing::post(|| async {
            (
                [("content-type", "text/event-stream")],
                ANTHROPIC_REPLAY_SSE,
            )
        }),
    );
    let harness = service_harness(app, ModelType::Anthropic).await;
    let sink = Arc::new(ServiceSink::default());
    start_run(&harness, &sink).await;
    invoke(&harness, &sink, "wire-1", "hello").await;
    let frames = wait_for_end_frames(&sink, 1).await;
    let stream = frames
        .iter()
        .filter(|frame| frame.kind() == FrameType::InferenceStream)
        .collect::<Vec<_>>();
    assert!(stream
        .iter()
        .all(|frame| frame.string("wire_invocation_id") == Some("wire-1")));
    let responses = stream_responses(&frames);

    let identity = responses
        .iter()
        .find_map(|response| match response.response.as_ref()? {
            inference_pb::inference_stream_response::Response::InvocationId(id) => {
                Some(id.invocation_id.clone())
            }
            _ => None,
        })
        .expect("invocation identity frame");
    assert_eq!(identity, "wire-1");

    let thinking = responses
        .iter()
        .filter_map(|response| match response.response.as_ref()? {
            inference_pb::inference_stream_response::Response::ThinkingPart(part) => Some(part),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        thinking
            .iter()
            .filter(|part| !part.is_final && !part.text.is_empty())
            .count(),
        2,
        "thinking deltas stream before the final replay blocks"
    );
    let signed = thinking
        .iter()
        .filter(|part| part.signature.is_some())
        .collect::<Vec<_>>();
    assert_eq!(signed.len(), 2, "{responses:?}");
    assert_eq!(signed[0].signature.as_deref(), Some("sigA"));
    assert_eq!(signed[1].signature.as_deref(), Some("sigB"));
    assert!(signed.iter().all(|part| part.text.is_empty()));
    assert!(thinking
        .iter()
        .any(|part| part.redacted_data.as_deref() == Some("opaque")));

    let info = responses
        .iter()
        .find_map(|response| match response.response.as_ref()? {
            inference_pb::inference_stream_response::Response::ResponseInfo(info) => Some(info),
            _ => None,
        })
        .expect("response_info");
    assert_eq!(info.messages.len(), 1);
    assert_eq!(info.messages[0].content.as_deref(), Some("answer"));
    assert_eq!(info.messages[0].reasoning_parts.len(), 3);
    assert_eq!(
        info.messages[0].reasoning_parts[0].signature.as_deref(),
        Some("sigA")
    );
    assert_eq!(
        info.messages[0].reasoning_parts[1].signature.as_deref(),
        Some("sigB")
    );
    assert!(info.messages[0].reasoning_parts[2].is_redacted);
    assert!(info.messages[0].anthropic_native_content.is_some());

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let calls = harness.store.llm_calls(10).await.unwrap();
            if calls.len() == 1 && calls[0].status == "completed" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("provider call completed");
}

#[derive(Clone)]
struct ResponsesRecorder {
    bodies: Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
}

async fn responses_service_handler(
    axum::extract::State(state): axum::extract::State<ResponsesRecorder>,
    axum::Json(body): axum::Json<serde_json::Value>,
) -> ([(&'static str, &'static str); 1], &'static str) {
    state.bodies.lock().expect("bodies").push(body);
    (
        [("content-type", "text/event-stream")],
        concat!(
            "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp-1\",\"model\":\"gpt-5\",\"created_at\":123}}\n\n",
            "data: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"delta\":\"answer\"}\n\n",
            "data: {\"type\":\"response.output_text.done\",\"output_index\":0,\"text\":\"answer\"}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp-1\",\"model\":\"gpt-5\",\"created_at\":123,\"output\":[{\"type\":\"reasoning\",\"id\":\"rs-1\",\"encrypted_content\":\"enc\",\"summary\":[]},{\"type\":\"message\",\"role\":\"assistant\",\"phase\":\"commentary\",\"content\":\"answer\"}]}}\n\n",
        ),
    )
}

#[tokio::test]
async fn service_round_trips_responses_reasoning_through_the_next_request() {
    let recorder = ResponsesRecorder {
        bodies: Arc::new(std::sync::Mutex::new(Vec::new())),
    };
    let app = axum::Router::new()
        .route("/", axum::routing::post(responses_service_handler))
        .with_state(recorder.clone());
    let harness = service_harness(app, ModelType::OpenAi).await;
    let sink = Arc::new(ServiceSink::default());
    start_run(&harness, &sink).await;

    invoke(&harness, &sink, "wire-1", "first").await;
    let first = wait_for_end_frames(&sink, 1).await;
    let info = stream_responses(&first)
        .into_iter()
        .find_map(|response| match response.response {
            Some(inference_pb::inference_stream_response::Response::ResponseInfo(info)) => {
                Some(info)
            }
            _ => None,
        })
        .expect("first response_info");
    assert_eq!(info.messages[0].content.as_deref(), Some("answer"));
    assert_eq!(info.messages[0].openai_phase.as_deref(), Some("commentary"));
    let runtime_message = info.messages[0].clone();
    assert!(runtime_message.reasoning_parts[0].is_redacted);

    // Exactly what `assistantContentToProto` emits for [Reasoning, Text]:
    // joined text plus reasoning parts, no assistant_part_order.
    let next = inference_pb::InferenceStreamRequest {
        messages: vec![
            core(inference_pb::InferenceMessageRole::User, text("first")),
            inference_pb::InferenceCoreMessage {
                role: inference_pb::InferenceMessageRole::Assistant as i32,
                content: runtime_message.content.as_deref().map(text),
                reasoning_parts: runtime_message.reasoning_parts.clone(),
                openai_phase: runtime_message.openai_phase.clone(),
                openai_phase_null: runtime_message.openai_phase_null,
                ..Default::default()
            },
            core(inference_pb::InferenceMessageRole::User, text("next")),
        ],
        model_id: Some(harness.model_hash.clone()),
        invocation_id: Some("wire-2".into()),
        conversation_id: Some("session".into()),
        ..Default::default()
    };
    let outbound = OutboundFrame::from_node(FrameType::InferenceInvoke, sink.id())
        .value("correlation_id", json!(3))
        .string("inference_run_id", "run-1")
        .string("wire_invocation_id", "wire-2")
        .binary(
            inference_pb::RunInferenceInvokeModel {
                invocation_id: "wire-2".into(),
                request: Some(next),
                ..Default::default()
            }
            .encode_to_vec(),
        );
    let frame = ipc::decode_frame(&outbound.encode().unwrap(), ipc::Direction::NodeToRust)
        .expect("decode next invoke");
    harness
        .service
        .handle_invoke_with_sink(&frame, sink.clone())
        .await
        .unwrap();
    wait_for_end_frames(&sink, 2).await;

    let bodies = recorder.bodies.lock().expect("bodies");
    assert_eq!(bodies.len(), 2, "{bodies:?}");
    let input = bodies[1]["input"].as_array().expect("input array");
    assert_eq!(input[0]["type"], "message");
    assert_eq!(input[0]["role"], "user");
    assert_eq!(input[1]["type"], "reasoning");
    assert_eq!(input[1]["encrypted_content"], "enc");
    assert_eq!(input[2]["type"], "message");
    assert_eq!(input[2]["role"], "assistant");
    assert_eq!(input[2]["content"], "answer");
    assert_eq!(input[2]["phase"], "commentary");
    assert_eq!(input[3]["type"], "message");
    assert_eq!(input[3]["role"], "user");
}

#[derive(Clone)]
struct ConcurrentGate {
    barrier: Arc<tokio::sync::Barrier>,
}

async fn concurrent_anthropic(
    axum::extract::State(gate): axum::extract::State<ConcurrentGate>,
    axum::Json(body): axum::Json<serde_json::Value>,
) -> ([(&'static str, &'static str); 1], String) {
    let text = if body.to_string().contains("first") {
        "first"
    } else {
        "second"
    };
    gate.barrier.wait().await;
    let sse = format!(
        concat!(
            "data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"msg-{text}\",\"model\":\"claude\"}}}}\n\n",
            "data: {{\"type\":\"content_block_start\",\"index\":0,\"content_block\":{{\"type\":\"text\",\"text\":\"\"}}}}\n\n",
            "data: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"text_delta\",\"text\":\"{text}\"}}}}\n\n",
            "data: {{\"type\":\"content_block_stop\",\"index\":0}}\n\n",
            "data: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"end_turn\"}}}}\n\n",
            "data: {{\"type\":\"message_stop\"}}\n\n",
        ),
        text = text
    );
    ([("content-type", "text/event-stream")], sse)
}

#[tokio::test]
async fn service_keeps_concurrent_invocations_isolated() {
    let gate = ConcurrentGate {
        barrier: Arc::new(tokio::sync::Barrier::new(3)),
    };
    let app = axum::Router::new()
        .route("/", axum::routing::post(concurrent_anthropic))
        .with_state(gate.clone());
    let harness = service_harness(app, ModelType::Anthropic).await;
    let sink = Arc::new(ServiceSink::default());
    start_run(&harness, &sink).await;
    invoke(&harness, &sink, "wire-first", "first").await;
    invoke(&harness, &sink, "wire-second", "second").await;
    gate.barrier.wait().await;
    let frames = wait_for_end_frames(&sink, 2).await;
    let mut contents = std::collections::BTreeMap::new();
    for response in stream_responses(&frames) {
        let Some(inference_pb::inference_stream_response::Response::ResponseInfo(info)) =
            response.response
        else {
            continue;
        };
        contents.insert(
            info.id.clone(),
            info.messages[0].content.clone().unwrap_or_default(),
        );
    }
    assert_eq!(contents.get("msg-first").map(String::as_str), Some("first"));
    assert_eq!(
        contents.get("msg-second").map(String::as_str),
        Some("second")
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let calls = harness.store.llm_calls(10).await.unwrap();
            if calls.len() == 2 && calls.iter().all(|call| call.status == "completed") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("both provider calls completed");
    let mut ids = harness
        .store
        .llm_calls(10)
        .await
        .unwrap()
        .into_iter()
        .map(|call| call.invocation_id)
        .collect::<Vec<_>>();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 2);
}

#[tokio::test]
async fn service_maps_a_real_provider_error_message() {
    let app = axum::Router::new().route(
        "/",
        axum::routing::post(|| async {
            (
                axum::http::StatusCode::BAD_REQUEST,
                [("content-type", "application/json")],
                r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 208310 tokens > 200000 maximum"}}"#,
            )
        }),
    );
    let harness = service_harness(app, ModelType::Anthropic).await;
    let sink = Arc::new(ServiceSink::default());
    start_run(&harness, &sink).await;
    invoke(&harness, &sink, "wire-error", "hello").await;
    let frames = wait_for_end_frames(&sink, 1).await;
    let error = stream_responses(&frames)
        .into_iter()
        .find_map(|response| match response.response {
            Some(inference_pb::inference_stream_response::Response::Error(error)) => Some(error),
            _ => None,
        })
        .expect("wire error frame");
    assert_eq!(error.code, "input-token-limit");
    assert!(error.is_input_token_limit_error);
    assert!(!error.is_output_token_limit_error);
    assert_eq!(
        error.error_type,
        inference_pb::InferenceStreamErrorType::InputTokenLimit as i32
    );
    assert!(error.message.contains("prompt is too long"));
}

#[tokio::test]
async fn run_ready_subagent_catalog_excludes_editable_drafts() {
    let harness = service_harness(axum::Router::new(), ModelType::OpenAi).await;
    let existing = harness
        .store
        .model(&harness.model_hash)
        .await
        .unwrap()
        .expect("configured model");
    let mut input = existing.into_input();
    input.display_name = "Editable draft".into();
    input.model_id.clear();
    let draft = harness.store.create_model(&input).await.unwrap();
    let sink = Arc::new(ServiceSink::default());

    start_run(&harness, &sink).await;

    let ready = decoded_frames(&sink)
        .into_iter()
        .find(|frame| frame.kind() == FrameType::InferenceRunReady)
        .expect("run-ready frame");
    let ready = inference_pb::RunInferenceRunReady::decode(ready.binary().unwrap()).unwrap();
    let policies = ready
        .prompt_model_metadata
        .and_then(|metadata| metadata.subagent_model_config)
        .expect("subagent model config")
        .models;
    assert!(policies.iter().any(|policy| {
        policy.slug == harness.model_hash
            || policy.slug.starts_with(&format!("{}-", harness.model_hash))
    }));
    assert!(
        policies.iter().all(|policy| {
            policy.slug != draft.model_hash
                && !policy.slug.starts_with(&format!("{}-", draft.model_hash))
        }),
        "draft identities must not enter the run-ready subagent catalog"
    );
}
