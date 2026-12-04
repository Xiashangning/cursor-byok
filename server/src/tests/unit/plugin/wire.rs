use super::wire::*;
use crate::model::{
    ContentPart, ModelInvocation, ModelRequest, ModelSpec, OpenAiPhase, ProjectedContent,
    ProjectedMessage, PromptSpec, ProviderReplayState, Role, ToolCallContent, ToolDefinition,
    ToolResultContent, ToolSource, Usage,
};
use crate::provider::{FinishReason, ModelEvent};

#[test]
fn projects_history_into_wire_messages() {
    let invocation = ModelInvocation {
        call_id: "call".into(),
        invocation_id: "invocation".into(),
        conversation_id: "conversation".into(),
        provider_call_index: 0,
        request: ModelRequest {
            prompt: PromptSpec {
                instructions: "be brief".into(),
                tools: Vec::new(),
            },
            model: ModelSpec::new("plugin:p/c/m"),
            history: vec![
                ProjectedMessage {
                    message_id: "m1".into(),
                    role: Role::User,
                    content: ProjectedContent::Parts(vec![ContentPart::Text { text: "hi".into() }]),
                },
                ProjectedMessage {
                    message_id: "m2".into(),
                    role: Role::Assistant,
                    content: ProjectedContent::Assistant {
                        parts: Vec::new(),
                        reasoning: Vec::new(),
                        provider_message_id: None,
                        openai_phase: OpenAiPhase::Value("commentary".into()),
                        anthropic_native_content: None,
                        lineage_tag: None,

                        text: "".into(),
                        thinking: "t".into(),
                        replay_state: Some(ProviderReplayState {
                            provider_kind: "openai_responses".into(),
                            value: serde_json::json!({"items": []}),
                        }),
                        calls: vec![ToolCallContent {
                            raw_arguments: None,
                            index: 0,
                            call_id: "c1".into(),
                            name: "read".into(),
                            arguments: serde_json::json!({"path":"a"}),
                        }],
                    },
                },
                ProjectedMessage {
                    message_id: "m3".into(),
                    role: Role::Tool,
                    content: ProjectedContent::ToolResult(ToolResultContent {
                        call_id: "c1".into(),
                        name: "read".into(),
                        parts: vec![crate::model::ToolResultPart::text("data")],
                        is_error: false,
                        provider_parts: Vec::new(),
                    }),
                },
            ],
        },
    };
    let request = llm_request(&invocation).unwrap();
    assert_eq!(request["instructions"], "be brief");
    assert_eq!(request["latency"], "standard");
    assert_eq!(request["cacheKey"], "conversation");
    let messages = request["messages"].as_array().unwrap();
    assert_eq!(messages[0]["role"], "user");
    assert_eq!(
        messages[1]["replayState"]["providerKind"],
        "openai_responses"
    );
    assert_eq!(messages[1]["toolCalls"][0]["callId"], "c1");
    assert_eq!(messages[1]["phase"], "commentary");
    assert_eq!(messages[2]["role"], "tool");
    assert_eq!(messages[2]["isError"], false);
}

#[test]
fn assistant_phase_is_wired_only_when_the_canonical_value_is_explicit() {
    fn wire(phase: OpenAiPhase) -> serde_json::Value {
        let invocation = ModelInvocation {
            call_id: "call".into(),
            invocation_id: "invocation".into(),
            conversation_id: "conversation".into(),
            provider_call_index: 0,
            request: ModelRequest {
                prompt: PromptSpec {
                    instructions: String::new(),
                    tools: Vec::new(),
                },
                model: ModelSpec::new("plugin:p/c/m"),
                history: vec![ProjectedMessage {
                    message_id: "m".into(),
                    role: Role::Assistant,
                    content: ProjectedContent::Assistant {
                        text: "answer".into(),
                        thinking: String::new(),
                        replay_state: None,
                        calls: Vec::new(),
                        parts: Vec::new(),
                        reasoning: Vec::new(),
                        provider_message_id: None,
                        openai_phase: phase,
                        anthropic_native_content: None,
                        lineage_tag: None,
                    },
                }],
            },
        };
        llm_request(&invocation).unwrap()["messages"][0].clone()
    }

    assert_eq!(
        wire(OpenAiPhase::Value("final_answer".into()))["phase"],
        "final_answer"
    );
    assert_eq!(wire(OpenAiPhase::Null)["phase"], serde_json::Value::Null);
    assert!(wire(OpenAiPhase::Unset).get("phase").is_none());
}

#[test]
fn wire_parameters_follow_the_provider_projection() {
    let tool = ToolDefinition {
        name: "Read".into(),
        description: "read a file".into(),
        parameters: serde_json::json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "path": {"type": "string", "default": "src/main.rs"}
            }
        }),
        source: ToolSource::Builtin,
    };
    let provider_parameters = tool.provider_parameters();
    assert_ne!(
        provider_parameters, tool.parameters,
        "test input must distinguish the provider projection from the raw schema"
    );
    let invocation = ModelInvocation {
        call_id: "call".into(),
        invocation_id: "invocation".into(),
        conversation_id: "conversation".into(),
        provider_call_index: 0,
        request: ModelRequest {
            prompt: PromptSpec {
                instructions: "be brief".into(),
                tools: vec![tool],
            },
            model: ModelSpec::new("plugin:p/c/m"),
            history: Vec::new(),
        },
    };
    let request = llm_request(&invocation).unwrap();
    assert_eq!(request["tools"][0]["parameters"], provider_parameters);
}

#[test]
fn parses_plugin_events_into_model_events() {
    assert_eq!(
        model_event(&serde_json::json!({"type":"text-delta","text":"hi"})).unwrap(),
        ModelEvent::TextDelta("hi".into())
    );
    assert_eq!(
        model_event(&serde_json::json!({"type":"done","reason":"tool-use"})).unwrap(),
        ModelEvent::Done(FinishReason::ToolUse)
    );
    let usage = model_event(&serde_json::json!({
        "type":"usage",
        "usage":{"inputTokens":10,"outputTokens":2,"cacheReadTokens":4}
    }))
    .unwrap();
    assert_eq!(
        usage,
        ModelEvent::Usage(Usage {
            input_tokens: Some(10),
            context_input_tokens: Some(10),
            output_tokens: Some(2),
            total_tokens: None,
            cache_read_tokens: Some(4),
            cache_write_tokens: None,
            reasoning_tokens: None,
        })
    );
    assert!(model_event(&serde_json::json!({"type":"mystery"})).is_err());
}

#[test]
fn rejects_missing_or_blank_plugin_tool_call_ids() {
    for call_id in ["", "   "] {
        let error = model_event(&serde_json::json!({
            "type": "tool-call-start",
            "index": 0,
            "callId": call_id,
            "name": "Task"
        }))
        .unwrap_err();
        assert!(error.to_string().contains("non-empty string 'callId'"));
    }
}
