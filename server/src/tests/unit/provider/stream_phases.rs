use super::*;
use crate::{
    config::{ProviderConfig, ProviderKind},
    model::{ModelRequest, ModelSpec, PromptSpec},
};
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

async fn response(
    kind: ProviderKind,
    events: Vec<Value>,
    model: ModelSpec,
) -> (Vec<crate::Result<ModelEvent>>, Value) {
    response_with_history(kind, events, model, vec![]).await
}

async fn response_with_history(
    kind: ProviderKind,
    events: Vec<Value>,
    model: ModelSpec,
    history: Vec<crate::model::ProjectedMessage>,
) -> (Vec<crate::Result<ModelEvent>>, Value) {
    let sse = events
        .iter()
        .map(|value| format!("data: {value}\n\n"))
        .collect::<String>();
    let captured = Arc::new(Mutex::new(Value::Null));
    let output = captured.clone();
    let app = axum::Router::new().route(
        "/model",
        axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
            *output.lock().unwrap() = body;
            let sse = sse.clone();
            async move { ([("content-type", "text/event-stream")], sse) }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let config = ProviderConfig {
        kind: kind.clone(),
        request_url: format!("http://{address}/model"),
        api_key: "test".into(),
        custom_headers: Default::default(),
        max_output_tokens: Some(4096),
    };
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let provider: Box<dyn Provider> = match kind {
        ProviderKind::OpenAiChat => Box::new(OpenAiChatProvider::new(client, config)),
        ProviderKind::OpenAiResponses => Box::new(OpenAiResponsesProvider::new(client, config)),
        ProviderKind::Anthropic => Box::new(AnthropicProvider::new(client, config)),
    };
    let invocation = ModelInvocation {
        call_id: "call".into(),
        invocation_id: "invocation".into(),
        conversation_id: "conversation".into(),
        provider_call_index: 0,
        request: ModelRequest {
            model,
            prompt: PromptSpec {
                instructions: String::new(),
                tools: vec![],
            },
            history,
        },
    };
    let events = tokio::time::timeout(
        Duration::from_secs(5),
        provider
            .stream(invocation, CancellationToken::new())
            .collect::<Vec<_>>(),
    )
    .await;
    server.abort();
    let _ = server.await;
    let body = captured.lock().unwrap().clone();
    (events.unwrap(), body)
}

#[tokio::test]
async fn standard_latency_removes_saved_fast_tier_and_chat_usage_cannot_be_disabled() {
    for kind in [ProviderKind::OpenAiChat, ProviderKind::OpenAiResponses] {
        let mut model = ModelSpec::new("test");
        model.extra_params = json!({"service_tier":"fast"});
        let (_, body) = response(kind, vec![], model).await;
        assert!(body.get("service_tier").is_none(), "{body}");
    }
    for options in [json!({}), json!({"include_usage":false})] {
        let mut model = ModelSpec::new("test");
        model.extra_params = json!({"stream_options":options});
        let (_, body) = response(ProviderKind::OpenAiChat, vec![], model).await;
        assert_eq!(body["stream_options"]["include_usage"], true);
    }
}

#[tokio::test]
async fn chat_alias_cannot_bypass_output_budget() {
    for invalid in [0, 100_000] {
        let mut model = ModelSpec::new("test");
        model.max_output_tokens = Some(16);
        model.extra_params = json!({"max_tokens":invalid});
        let (events, body) = response(ProviderKind::OpenAiChat, vec![], model).await;
        assert!(events
            .iter()
            .any(|event| matches!(event, Err(crate::Error::Config(_)))));
        assert!(body.is_null());
    }
}

#[tokio::test]
async fn responses_phases_survive_a_real_stream_and_the_next_http_input() {
    use crate::model::{ProjectedContent, ProjectedMessage, Role};
    let (events, _) = response(ProviderKind::OpenAiResponses, vec![
        json!({"type":"response.output_item.done","output_index":0,"item":{"type":"message","role":"assistant","id":"m0","status":"completed","phase":"commentary","content":[{"type":"output_text","text":"checking","annotations":[]}]}}),
        json!({"type":"response.output_item.done","output_index":1,"item":{"type":"message","role":"assistant","id":"m1","status":"completed","phase":"final_answer","content":[{"type":"output_text","text":"done","annotations":[]}]}}),
        json!({"type":"response.completed","response":{}}),
    ], ModelSpec::new("test")).await;
    assert!(events.iter().all(Result::is_ok));
    let replay = events
        .into_iter()
        .find_map(|event| match event {
            Ok(ModelEvent::ProviderReplayState(state)) => Some(state),
            _ => None,
        })
        .unwrap();
    let restored = serde_json::from_slice(&serde_json::to_vec(&replay).unwrap()).unwrap();
    let history = vec![ProjectedMessage {
        message_id: "a".into(),
        role: Role::Assistant,
        content: ProjectedContent::Assistant {
            parts: Vec::new(),
            reasoning: Vec::new(),
            provider_message_id: None,
            openai_phase: Default::default(),
            anthropic_native_content: None,
            lineage_tag: None,

            text: "checkingdone".into(),
            thinking: String::new(),
            calls: vec![],
            replay_state: Some(restored),
        },
    }];
    let (_, body) = response_with_history(
        ProviderKind::OpenAiResponses,
        vec![],
        ModelSpec::new("test"),
        history,
    )
    .await;
    assert_eq!(
        body["input"],
        json!([
            {"type":"message","role":"assistant","phase":"commentary","content":"checking"},
            {"type":"message","role":"assistant","phase":"final_answer","content":"done"},
        ])
    );
}

#[tokio::test]
async fn responses_length_preserves_reasoning_and_phase_without_truncated_calls() {
    let (events, _) = response(ProviderKind::OpenAiResponses, vec![
        json!({"type":"response.output_item.done","output_index":0,"item":{"type":"reasoning","id":"r0","summary":[],"encrypted_content":"opaque"}}),
        json!({"type":"response.output_item.done","output_index":1,"item":{"type":"message","role":"assistant","phase":"commentary","content":[{"type":"output_text","text":"partial"}]}}),
        json!({"type":"response.incomplete","response":{"incomplete_details":{"reason":"max_output_tokens"}}}),
    ], ModelSpec::new("test")).await;
    let state = events
        .iter()
        .find_map(|event| match event {
            Ok(ModelEvent::ProviderReplayState(state)) => Some(state),
            _ => None,
        })
        .unwrap();
    assert_eq!(state.value["items"][0]["encrypted_content"], "opaque");
    assert_eq!(state.value["items"][1]["phase"], "commentary");
    assert!(events
        .iter()
        .any(|event| matches!(event, Ok(ModelEvent::Done(FinishReason::Length)))));
}

#[tokio::test]
async fn anthropic_invalid_block_lifecycles_are_protocol_errors() {
    let text = |index| json!({"type":"content_block_start","index":index,"content_block":{"type":"text","text":""}});
    let stop = |index| json!({"type":"content_block_stop","index":index});
    for events in [
        vec![text(0), stop(0), text(0)],
        vec![text(0), text(1)],
        vec![text(1)],
        vec![stop(0)],
        vec![
            json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"tool","name":"Read","input":{"path":"x"}}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{}"}}),
        ],
    ] {
        let (events, _) = response(ProviderKind::Anthropic, events, ModelSpec::new("test")).await;
        assert!(events
            .iter()
            .any(|event| matches!(event, Err(crate::Error::Protocol(_)))));
        assert!(!events
            .iter()
            .any(|event| matches!(event, Ok(ModelEvent::Done(_)))));
    }
}

#[tokio::test]
async fn chat_reused_index_cannot_change_tool_identity() {
    for conflict in [json!({"id":"call_2"}), json!({"function":{"name":"Shell"}})] {
        let mut second = conflict;
        second["index"] = json!(0);
        let (events, _) = response(ProviderKind::OpenAiChat, vec![
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"Read","arguments":"{}"}}]}}]}),
            json!({"choices":[{"delta":{"tool_calls":[second]}}]}),
        ], ModelSpec::new("test")).await;
        assert!(events
            .iter()
            .any(|event| matches!(event, Err(crate::Error::Protocol(_)))));
    }
}

#[tokio::test]
async fn responses_item_done_is_not_a_response_terminal() {
    let (events, _) = response(ProviderKind::OpenAiResponses, vec![json!({"type":"response.output_item.done","output_index":0,"item":{"type":"message","content":[{"type":"output_text","text":"partial"}]}})], ModelSpec::new("test")).await;
    assert!(
        matches!(
            events.last(),
            Some(Err(crate::Error::Provider(message)))
                if message
                    == "OpenAI Responses stream ended without response.completed or response.incomplete"
        ),
        "{events:?}"
    );
    assert!(!events
        .iter()
        .any(|event| matches!(event, Ok(ModelEvent::Done(_)))));
}

#[tokio::test]
async fn responses_incomplete_reports_usage_and_only_token_limit_is_length() {
    for (reason, is_length) in [("max_output_tokens", true), ("content_filter", false)] {
        let (events, _) = response(ProviderKind::OpenAiResponses, vec![
            json!({"type":"response.output_text.delta","output_index":0,"delta":"partial"}),
            json!({"type":"response.incomplete","response":{"incomplete_details":{"reason":reason},"usage":{"input_tokens":7,"output_tokens":3}}}),
        ], ModelSpec::new("test")).await;
        assert!(events.iter().any(|event| matches!(event, Ok(ModelEvent::Usage(usage)) if usage.input_tokens == Some(7) && usage.output_tokens == Some(3))));
        if is_length {
            assert!(events
                .iter()
                .any(|event| matches!(event, Ok(ModelEvent::Done(FinishReason::Length)))));
        } else {
            assert!(events
                .iter()
                .any(|event| matches!(event, Err(crate::Error::ProviderRefusal(_)))));
        }
    }
}

#[tokio::test]
async fn responses_full_added_tool_payload_is_preserved() {
    let (events, _) = response(ProviderKind::OpenAiResponses, vec![
        json!({"type":"response.output_item.added","output_index":1,"item":{"type":"function_call","call_id":"tool","name":"Read","arguments":"{\"path\":\"x\"}"}}),
        json!({"type":"response.completed","response":{}}),
    ], ModelSpec::new("test")).await;
    assert!(events.iter().any(|event| matches!(event, Ok(ModelEvent::ToolCallArgumentsDelta { index:1, delta }) if delta == "{\"path\":\"x\"}")));
}

#[tokio::test]
async fn refusal_text_is_visible_on_both_openai_apis() {
    for (kind, stream) in [
        (
            ProviderKind::OpenAiChat,
            vec![json!({"choices":[{"delta":{"refusal":"Cannot comply"},"finish_reason":"stop"}]})],
        ),
        (
            ProviderKind::OpenAiResponses,
            vec![
                json!({"type":"response.refusal.delta","output_index":0,"delta":"Cannot comply"}),
                json!({"type":"response.completed","response":{}}),
            ],
        ),
    ] {
        let (events, _) = response(kind, stream, ModelSpec::new("test")).await;
        let text = events
            .iter()
            .filter_map(|event| match event {
                Ok(ModelEvent::TextDelta(text)) => Some(text.as_str()),
                _ => None,
            })
            .collect::<String>();
        assert_eq!(text, "Cannot comply");
    }
}

#[tokio::test]
async fn output_extra_params_cannot_increase_or_zero_the_effective_limit() {
    for (kind, field) in [
        (ProviderKind::OpenAiChat, "max_completion_tokens"),
        (ProviderKind::OpenAiResponses, "max_output_tokens"),
        (ProviderKind::Anthropic, "max_tokens"),
    ] {
        for invalid in [0, 17] {
            let mut model = ModelSpec::new("test");
            model.max_output_tokens = Some(16);
            model.extra_params[field] = json!(invalid);
            let (events, body) = response(kind.clone(), vec![], model).await;
            assert!(events
                .iter()
                .any(|event| matches!(event, Err(crate::Error::Config(_)))));
            assert_eq!(
                body,
                Value::Null,
                "invalid configuration must fail before HTTP"
            );
        }
    }
}

#[tokio::test]
async fn explicit_reasoning_disable_wins_over_saved_extra_params() {
    for (kind, field, extra) in [
        (
            ProviderKind::OpenAiChat,
            "reasoning_effort",
            json!({"reasoning_effort":"high"}),
        ),
        (
            ProviderKind::OpenAiResponses,
            "reasoning",
            json!({"reasoning":{"effort":"high"}}),
        ),
        (
            ProviderKind::Anthropic,
            "thinking",
            json!({"thinking":{"type":"enabled","budget_tokens":2048}}),
        ),
    ] {
        let mut model = ModelSpec::new("test");
        model.reasoning.explicitly_disabled = true;
        model.extra_params = extra;
        let (_, body) = response(kind, vec![], model).await;
        assert!(body.get(field).is_none());
    }
}

#[tokio::test]
async fn anthropic_full_start_text_is_not_dropped() {
    let (events, _) = response(ProviderKind::Anthropic, vec![
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":"initial text"}}),
        json!({"type":"content_block_stop","index":0}), json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}}), json!({"type":"message_stop"}),
    ], ModelSpec::new("test")).await;
    assert!(events
        .iter()
        .any(|event| matches!(event, Ok(ModelEvent::TextDelta(text)) if text == "initial text")));
}

/// Close contract: every started text/thinking/tool block gets exactly
/// one matching end before the terminal error, and no fake normal `Done`.
fn end_counts(events: &[crate::Result<ModelEvent>]) -> (usize, usize, Vec<usize>) {
    let text = events
        .iter()
        .filter(|event| matches!(event, Ok(ModelEvent::TextEnd)))
        .count();
    let thinking = events
        .iter()
        .filter(|event| matches!(event, Ok(ModelEvent::ThinkingEnd)))
        .count();
    let mut tools = events
        .iter()
        .filter_map(|event| match event {
            Ok(ModelEvent::ToolCallEnd { index }) => Some(*index),
            _ => None,
        })
        .collect::<Vec<_>>();
    tools.sort_unstable();
    (text, thinking, tools)
}

fn assert_closed_before_terminal_error(
    events: &[crate::Result<ModelEvent>],
    text: usize,
    thinking: usize,
    tools: &[usize],
) {
    assert!(
        matches!(events.last(), Some(Err(_))),
        "the stream must end with exactly one error: {events:?}"
    );
    assert_eq!(
        end_counts(events),
        (text, thinking, tools.to_vec()),
        "each started block must close exactly once: {events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Ok(ModelEvent::Done(_)))),
        "an error path must not fake a normal Done: {events:?}"
    );
}

fn usage_count(events: &[crate::Result<ModelEvent>]) -> usize {
    events
        .iter()
        .filter(|event| matches!(event, Ok(ModelEvent::Usage(_))))
        .count()
}

#[tokio::test]
async fn chat_refusal_closes_each_started_block_exactly_once() {
    let filter = json!({"choices":[{"delta":{},"finish_reason":"content_filter"}]});

    // No started block: no end event may be invented.
    let (events, _) = response(
        ProviderKind::OpenAiChat,
        vec![filter.clone()],
        ModelSpec::new("test"),
    )
    .await;
    assert_closed_before_terminal_error(&events, 0, 0, &[]);
    assert!(matches!(
        events.last(),
        Some(Err(crate::Error::ProviderRefusal(_)))
    ));

    // Thinking started and still open.
    let (events, _) = response(
        ProviderKind::OpenAiChat,
        vec![
            json!({"choices":[{"delta":{"reasoning_content":"why"}}]}),
            filter.clone(),
        ],
        ModelSpec::new("test"),
    )
    .await;
    assert_closed_before_terminal_error(&events, 0, 1, &[]);

    // Text started and still open; usage observed on the terminal chunk survives.
    let (events, _) = response(
        ProviderKind::OpenAiChat,
        vec![
            json!({"choices":[{"delta":{"content":"partial"}}]}),
            json!({
                "choices":[{"delta":{},"finish_reason":"content_filter"}],
                "usage":{"prompt_tokens":3,"completion_tokens":1,"total_tokens":4}
            }),
        ],
        ModelSpec::new("test"),
    )
    .await;
    assert_closed_before_terminal_error(&events, 1, 0, &[]);
    assert_eq!(usage_count(&events), 1);
    assert!(matches!(
        events.last(),
        Some(Err(crate::Error::ProviderRefusal(_)))
    ));

    // Two started tools: each index closes once.
    let (events, _) = response(
        ProviderKind::OpenAiChat,
        vec![
            json!({"choices":[{"delta":{"tool_calls":[
                {"index":0,"id":"call_0","function":{"name":"Read","arguments":"{}"}},
                {"index":1,"id":"call_1","function":{"name":"Shell","arguments":"{}"}}
            ]}}]}),
            filter,
        ],
        ModelSpec::new("test"),
    )
    .await;
    assert_closed_before_terminal_error(&events, 0, 0, &[0, 1]);
    assert!(matches!(
        events.last(),
        Some(Err(crate::Error::ProviderRefusal(_)))
    ));
}

#[tokio::test]
async fn chat_protocol_error_closes_started_blocks() {
    let (events, _) = response(
        ProviderKind::OpenAiChat,
        vec![
            json!({"choices":[{"delta":{"content":"partial"}}]}),
            json!({"choices":[{"delta":{"tool_calls":[{"id":"call","function":{"name":"Read","arguments":"{}"}}]}}]}),
        ],
        ModelSpec::new("test"),
    )
    .await;
    assert_closed_before_terminal_error(&events, 1, 0, &[]);
    assert!(matches!(
        events.last(),
        Some(Err(crate::Error::Protocol(_)))
    ));

    // The first delta starts the tool; the second delta is invalid. The start
    // that was already emitted must still be followed by its end.
    let (events, _) = response(
        ProviderKind::OpenAiChat,
        vec![json!({"choices":[{"delta":{"tool_calls":[
            {"index":0,"id":"call","function":{"name":"Read","arguments":"{}"}},
            {"id":"other","function":{"name":"Shell","arguments":"{}"}}
        ]}}]})],
        ModelSpec::new("test"),
    )
    .await;
    assert_closed_before_terminal_error(&events, 0, 0, &[0]);
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, Ok(ModelEvent::ToolCallStart { index: 0, .. })))
            .count(),
        1,
        "{events:?}"
    );
}

#[tokio::test]
async fn chat_eof_error_does_not_double_close_normal_ends() {
    let (events, _) = response(
        ProviderKind::OpenAiChat,
        vec![
            json!({"choices":[{"delta":{"content":"partial"}}]}),
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call","function":{"name":"Read","arguments":"{}"}}]}}]}),
        ],
        ModelSpec::new("test"),
    )
    .await;
    assert_closed_before_terminal_error(&events, 1, 0, &[0]);
    assert!(matches!(
        events.last(),
        Some(Err(crate::Error::Provider(message))) if message.contains("without finish_reason")
    ));
}

#[tokio::test]
async fn anthropic_terminal_errors_close_each_started_block_exactly_once() {
    let text = |index| json!({"type":"content_block_start","index":index,"content_block":{"type":"text","text":"partial"}});
    let thinking = |index| json!({"type":"content_block_start","index":index,"content_block":{"type":"thinking","thinking":"why","signature":""}});
    let tool = |index, id| json!({"type":"content_block_start","index":index,"content_block":{"type":"tool_use","id":id,"name":"Read","input":{}}});
    let window = json!({
        "type":"message_delta",
        "delta":{"stop_reason":"model_context_window_exceeded"},
        "usage":{"output_tokens":2}
    });
    let refusal = json!({
        "type":"message_delta",
        "delta":{"stop_reason":"refusal"},
        "usage":{"output_tokens":2}
    });

    // No started block.
    let (events, _) = response(
        ProviderKind::Anthropic,
        vec![window.clone()],
        ModelSpec::new("test"),
    )
    .await;
    assert_closed_before_terminal_error(&events, 0, 0, &[]);
    assert!(matches!(
        events.last(),
        Some(Err(crate::Error::Provider(_)))
    ));

    // Open text block; the usage observed on the terminal delta stays before the error.
    let (events, _) = response(
        ProviderKind::Anthropic,
        vec![text(0), window.clone()],
        ModelSpec::new("test"),
    )
    .await;
    assert_closed_before_terminal_error(&events, 1, 0, &[]);
    assert_eq!(usage_count(&events), 1);
    assert!(matches!(
        events.last(),
        Some(Err(crate::Error::Provider(_)))
    ));

    // Open thinking block.
    let (events, _) = response(
        ProviderKind::Anthropic,
        vec![thinking(0), window],
        ModelSpec::new("test"),
    )
    .await;
    assert_closed_before_terminal_error(&events, 0, 1, &[]);

    // Two tool blocks (Anthropic closes one before opening the next) plus a
    // refusal: the already-closed tool stays closed and the open one closes.
    let (events, _) = response(
        ProviderKind::Anthropic,
        vec![
            tool(0, "call_0"),
            json!({"type":"content_block_stop","index":0}),
            tool(1, "call_1"),
            refusal,
        ],
        ModelSpec::new("test"),
    )
    .await;
    assert_closed_before_terminal_error(&events, 0, 0, &[0, 1]);
    assert_eq!(usage_count(&events), 1);
    assert!(matches!(
        events.last(),
        Some(Err(crate::Error::ProviderRefusal(_)))
    ));
}

#[tokio::test]
async fn anthropic_protocol_and_eof_close_started_blocks() {
    let text = |index| json!({"type":"content_block_start","index":index,"content_block":{"type":"text","text":"partial"}});

    // Delta for an index with no open block.
    let (events, _) = response(
        ProviderKind::Anthropic,
        vec![
            text(0),
            json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"late"}}),
        ],
        ModelSpec::new("test"),
    )
    .await;
    assert_closed_before_terminal_error(&events, 1, 0, &[]);
    assert!(matches!(
        events.last(),
        Some(Err(crate::Error::Protocol(_)))
    ));

    // EOF without message_stop.
    let (events, _) = response(
        ProviderKind::Anthropic,
        vec![text(0)],
        ModelSpec::new("test"),
    )
    .await;
    assert_closed_before_terminal_error(&events, 1, 0, &[]);
    assert!(matches!(
        events.last(),
        Some(Err(crate::Error::Provider(message))) if message.contains("without message_stop")
    ));

    // A block closed by content_block_stop must not be closed twice by the error path.
    let (events, _) = response(
        ProviderKind::Anthropic,
        vec![
            text(0),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":"model_context_window_exceeded"}}),
        ],
        ModelSpec::new("test"),
    )
    .await;
    assert_closed_before_terminal_error(&events, 1, 0, &[]);
}

#[tokio::test]
async fn responses_terminal_errors_close_each_started_block_exactly_once() {
    let failed = json!({"type":"response.failed","response":{"error":{"message":"boom"}}});
    let text_delta =
        json!({"type":"response.output_text.delta","output_index":0,"delta":"partial"});
    let thinking_delta = json!({"type":"response.reasoning_summary_text.delta","delta":"why"});
    let tool = |index: usize, id: &str| {
        json!({
            "type":"response.output_item.added",
            "output_index":index,
            "item":{"type":"function_call","call_id":id,"name":"Read","arguments":"{}"}
        })
    };

    // No started block.
    let (events, _) = response(
        ProviderKind::OpenAiResponses,
        vec![failed.clone()],
        ModelSpec::new("test"),
    )
    .await;
    assert_closed_before_terminal_error(&events, 0, 0, &[]);
    assert!(matches!(
        events.last(),
        Some(Err(crate::Error::Provider(message))) if message.contains("boom")
    ));

    // Open text block.
    let (events, _) = response(
        ProviderKind::OpenAiResponses,
        vec![text_delta.clone(), failed.clone()],
        ModelSpec::new("test"),
    )
    .await;
    assert_closed_before_terminal_error(&events, 1, 0, &[]);

    // Open thinking block.
    let (events, _) = response(
        ProviderKind::OpenAiResponses,
        vec![thinking_delta, failed.clone()],
        ModelSpec::new("test"),
    )
    .await;
    assert_closed_before_terminal_error(&events, 0, 1, &[]);

    // Two open tool blocks.
    let (events, _) = response(
        ProviderKind::OpenAiResponses,
        vec![tool(0, "call_0"), tool(1, "call_1"), failed.clone()],
        ModelSpec::new("test"),
    )
    .await;
    assert_closed_before_terminal_error(&events, 0, 0, &[0, 1]);

    // Text already closed by output_text.done is not closed again.
    let (events, _) = response(
        ProviderKind::OpenAiResponses,
        vec![
            text_delta,
            json!({"type":"response.output_text.done","output_index":0,"text":"partial"}),
            failed,
        ],
        ModelSpec::new("test"),
    )
    .await;
    assert_closed_before_terminal_error(&events, 1, 0, &[]);
}

#[tokio::test]
async fn responses_incomplete_closes_started_blocks_before_its_error() {
    let tool = json!({
        "type":"response.output_item.added",
        "output_index":0,
        "item":{"type":"function_call","call_id":"call_0","name":"Read","arguments":"{}"}
    });

    // Non-Length, non-filter incomplete: usage stays, tool closes, no Done.
    let (events, _) = response(
        ProviderKind::OpenAiResponses,
        vec![
            tool.clone(),
            json!({"type":"response.incomplete","response":{
                "incomplete_details":{"reason":"max_tool_calls"},
                "usage":{"input_tokens":3,"output_tokens":1}
            }}),
        ],
        ModelSpec::new("test"),
    )
    .await;
    assert_closed_before_terminal_error(&events, 0, 0, &[0]);
    assert_eq!(usage_count(&events), 1);
    assert!(matches!(
        events.last(),
        Some(Err(crate::Error::Provider(message))) if message.contains("incomplete")
    ));

    // Content filter is a refusal, still after closing the open text block.
    let (events, _) = response(
        ProviderKind::OpenAiResponses,
        vec![
            json!({"type":"response.output_text.delta","output_index":0,"delta":"partial"}),
            json!({"type":"response.incomplete","response":{
                "incomplete_details":{"reason":"content_filter"},
                "usage":{"input_tokens":3,"output_tokens":1}
            }}),
        ],
        ModelSpec::new("test"),
    )
    .await;
    assert_closed_before_terminal_error(&events, 1, 0, &[]);
    assert_eq!(usage_count(&events), 1);
    assert!(matches!(
        events.last(),
        Some(Err(crate::Error::ProviderRefusal(_)))
    ));
}

#[tokio::test]
async fn responses_protocol_and_eof_close_started_blocks() {
    // Protocol error while text is open.
    let (events, _) = response(
        ProviderKind::OpenAiResponses,
        vec![
            json!({"type":"response.output_text.delta","output_index":0,"delta":"partial"}),
            json!({"type":"response.function_call_arguments.delta","delta":"{}"}),
        ],
        ModelSpec::new("test"),
    )
    .await;
    assert_closed_before_terminal_error(&events, 1, 0, &[]);
    assert!(matches!(
        events.last(),
        Some(Err(crate::Error::Provider(message))) if message.contains("output_index")
    ));

    // Protocol error while a tool is open.
    let (events, _) = response(
        ProviderKind::OpenAiResponses,
        vec![
            json!({
                "type":"response.output_item.added",
                "output_index":0,
                "item":{"type":"function_call","call_id":"call_0","name":"Read","arguments":"{}"}
            }),
            json!({"type":"response.function_call_arguments.delta","delta":"{}"}),
        ],
        ModelSpec::new("test"),
    )
    .await;
    assert_closed_before_terminal_error(&events, 0, 0, &[0]);

    // EOF without response.completed or response.incomplete.
    let (events, _) = response(
        ProviderKind::OpenAiResponses,
        vec![json!({"type":"response.output_text.delta","output_index":0,"delta":"partial"})],
        ModelSpec::new("test"),
    )
    .await;
    assert_closed_before_terminal_error(&events, 1, 0, &[]);
    assert!(matches!(
        events.last(),
        Some(Err(crate::Error::Provider(message))) if message.contains("without response.completed")
    ));
}

// Real interleaved Responses streams. These tests use explicit
// `output_index` values and per-item terminal events; no event is assigned an
// index from its position in an array.

fn text_blocks(events: &[crate::Result<ModelEvent>]) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut current = None::<String>;
    for event in events {
        match event {
            Ok(ModelEvent::TextStart) => {
                assert!(current.is_none(), "nested TextStart: {events:?}");
                current = Some(String::new());
            }
            Ok(ModelEvent::TextDelta(delta)) => current
                .as_mut()
                .unwrap_or_else(|| panic!("TextDelta before TextStart: {events:?}"))
                .push_str(delta),
            Ok(ModelEvent::TextEnd) => blocks.push(
                current
                    .take()
                    .unwrap_or_else(|| panic!("TextEnd before TextStart: {events:?}")),
            ),
            _ => {}
        }
    }
    assert!(current.is_none(), "text block left open: {events:?}");
    blocks
}

fn thinking_blocks(events: &[crate::Result<ModelEvent>]) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut current = None::<String>;
    for event in events {
        match event {
            Ok(ModelEvent::ThinkingStart) => {
                assert!(current.is_none(), "nested ThinkingStart: {events:?}");
                current = Some(String::new());
            }
            Ok(ModelEvent::ThinkingDelta(delta)) => current
                .as_mut()
                .unwrap_or_else(|| panic!("ThinkingDelta before ThinkingStart: {events:?}"))
                .push_str(delta),
            Ok(ModelEvent::ThinkingEnd) => blocks.push(
                current
                    .take()
                    .unwrap_or_else(|| panic!("ThinkingEnd before ThinkingStart: {events:?}")),
            ),
            _ => {}
        }
    }
    assert!(current.is_none(), "thinking block left open: {events:?}");
    blocks
}

#[derive(Debug, PartialEq, Eq)]
struct ToolBlock {
    call_id: String,
    name: String,
    arguments: String,
}

fn tool_blocks(
    events: &[crate::Result<ModelEvent>],
) -> std::collections::BTreeMap<usize, ToolBlock> {
    let mut blocks = std::collections::BTreeMap::new();
    let mut ended = std::collections::BTreeSet::new();
    for event in events {
        match event {
            Ok(ModelEvent::ToolCallStart {
                index,
                call_id,
                name,
            }) => {
                assert!(
                    blocks
                        .insert(
                            *index,
                            ToolBlock {
                                call_id: call_id.clone(),
                                name: name.clone(),
                                arguments: String::new(),
                            },
                        )
                        .is_none(),
                    "duplicate ToolCallStart for index {index}: {events:?}"
                );
            }
            Ok(ModelEvent::ToolCallArgumentsDelta { index, delta }) => blocks
                .get_mut(index)
                .unwrap_or_else(|| panic!("arguments before ToolCallStart for {index}: {events:?}"))
                .arguments
                .push_str(delta),
            Ok(ModelEvent::ToolCallEnd { index }) => {
                assert!(
                    blocks.contains_key(index),
                    "ToolCallEnd before ToolCallStart for {index}: {events:?}"
                );
                assert!(
                    ended.insert(*index),
                    "duplicate ToolCallEnd for index {index}: {events:?}"
                );
            }
            _ => {}
        }
    }
    assert_eq!(
        ended.len(),
        blocks.len(),
        "tool block left open: {events:?}"
    );
    blocks
}

fn tool_starts(events: &[crate::Result<ModelEvent>]) -> Vec<(usize, String, String)> {
    events
        .iter()
        .filter_map(|event| match event {
            Ok(ModelEvent::ToolCallStart {
                index,
                call_id,
                name,
            }) => Some((*index, call_id.clone(), name.clone())),
            _ => None,
        })
        .collect()
}

fn assert_single_done(events: &[crate::Result<ModelEvent>], reason: FinishReason) {
    let done = events
        .iter()
        .filter_map(|event| match event {
            Ok(ModelEvent::Done(reason)) => Some(*reason),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(done, vec![reason], "{events:?}");
    assert!(matches!(events.last(), Some(Ok(ModelEvent::Done(_)))));
}

fn assert_no_replay_state(events: &[crate::Result<ModelEvent>]) {
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Ok(ModelEvent::ProviderReplayState(_)))),
        "{events:?}"
    );
}

#[tokio::test]
async fn responses_interleaved_output_index_keeps_one_text_block_without_cross_replay() {
    let (events, _) = response(
        ProviderKind::OpenAiResponses,
        vec![
            json!({"type":"response.output_text.delta","output_index":0,"delta":"A"}),
            json!({"type":"response.output_text.delta","output_index":2,"delta":"B"}),
            json!({"type":"response.output_text.delta","output_index":0,"delta":"C"}),
            // Item 0 finishes while item 2 is still live: it must not close
            // item 2's text block or replay any of item 2's text.
            json!({"type":"response.output_text.done","output_index":0,"text":"AC"}),
            json!({"type":"response.output_text.done","output_index":2,"text":"BD"}),
            // Repeated done must not replay "D" or close a second time.
            json!({"type":"response.output_text.done","output_index":2,"text":"BD"}),
            json!({"type":"response.output_item.done","output_index":2,"item":{"type":"message","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":"BD"}]}}),
            json!({"type":"response.output_item.done","output_index":0,"item":{"type":"message","role":"assistant","phase":"commentary","content":[{"type":"output_text","text":"AC"}]}}),
            json!({"type":"response.output_item.done","output_index":0,"item":{"type":"message","role":"assistant","phase":"commentary","content":[{"type":"output_text","text":"AC"}]}}),
            json!({"type":"response.completed","response":{}}),
        ],
        ModelSpec::new("test"),
    )
    .await;
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(text_blocks(&events), vec!["ABCD".to_string()]);
    assert_single_done(&events, FinishReason::Stop);

    let replay = events
        .iter()
        .find_map(|event| match event {
            Ok(ModelEvent::ProviderReplayState(state)) => Some(state),
            _ => None,
        })
        .expect("two message items must produce one replay state");
    assert_eq!(
        replay.value,
        json!({"items":[
            {"type":"message","role":"assistant","phase":"commentary","content":"AC"},
            {"type":"message","role":"assistant","phase":"final_answer","content":"BD"},
        ]})
    );
}

#[tokio::test]
async fn responses_interleaved_reasoning_and_text_close_only_when_their_items_finish() {
    let (events, _) = response(
        ProviderKind::OpenAiResponses,
        vec![
            json!({"type":"response.reasoning_summary_text.delta","output_index":2,"delta":"R0"}),
            json!({"type":"response.output_text.delta","output_index":1,"delta":"A"}),
            json!({"type":"response.reasoning_summary_text.delta","output_index":2,"delta":"R1"}),
            json!({"type":"response.output_text.delta","output_index":1,"delta":"B"}),
            json!({"type":"response.reasoning_summary_text.done","output_index":2}),
            json!({"type":"response.output_text.done","output_index":1,"text":"AB"}),
            json!({"type":"response.output_item.done","output_index":1,"item":{"type":"message","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":"AB"}]}}),
            json!({"type":"response.completed","response":{}}),
        ],
        ModelSpec::new("test"),
    )
    .await;
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(thinking_blocks(&events), vec!["R0R1".to_string()]);
    assert_eq!(text_blocks(&events), vec!["AB".to_string()]);
    assert_single_done(&events, FinishReason::Stop);
}

#[tokio::test]
async fn responses_interleaved_tools_keep_index_identity_and_arguments() {
    let (events, _) = response(
        ProviderKind::OpenAiResponses,
        vec![
            json!({"type":"response.output_text.delta","output_index":0,"delta":"checking"}),
            json!({"type":"response.reasoning_summary_text.delta","output_index":2,"delta":"why"}),
            json!({"type":"response.output_item.added","output_index":3,"item":{"type":"function_call","call_id":"call_3","name":"Shell"}}),
            json!({"type":"response.output_item.added","output_index":1,"item":{"type":"function_call","call_id":"call_1","name":"Read"}}),
            json!({"type":"response.function_call_arguments.delta","output_index":3,"delta":"{\"cmd\":"}),
            json!({"type":"response.function_call_arguments.delta","output_index":1,"delta":"{\"path\":"}),
            json!({"type":"response.output_text.delta","output_index":0,"delta":" now"}),
            json!({"type":"response.function_call_arguments.delta","output_index":3,"delta":"\"ls\"}"}),
            json!({"type":"response.function_call_arguments.done","output_index":1,"arguments":"{\"path\":\"x\"}"}),
            json!({"type":"response.function_call_arguments.done","output_index":1,"arguments":"{\"path\":\"x\"}"}),
            json!({"type":"response.reasoning_summary_text.done","output_index":2}),
            json!({"type":"response.output_item.done","output_index":3,"item":{"type":"function_call","call_id":"call_3","name":"Shell","arguments":"{\"cmd\":\"ls\"}"}}),
            json!({"type":"response.output_item.done","output_index":3,"item":{"type":"function_call","call_id":"call_3","name":"Shell","arguments":"{\"cmd\":\"ls\"}"}}),
            json!({"type":"response.output_text.done","output_index":0,"text":"checking now"}),
            json!({"type":"response.completed","response":{}}),
        ],
        ModelSpec::new("test"),
    )
    .await;
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(text_blocks(&events), vec!["checking now".to_string()]);
    assert_eq!(thinking_blocks(&events), vec!["why".to_string()]);
    assert_eq!(
        tool_starts(&events),
        vec![
            (3, "call_3".to_string(), "Shell".to_string()),
            (1, "call_1".to_string(), "Read".to_string()),
        ]
    );
    assert_eq!(
        tool_blocks(&events),
        std::collections::BTreeMap::from([
            (
                1,
                ToolBlock {
                    call_id: "call_1".into(),
                    name: "Read".into(),
                    arguments: "{\"path\":\"x\"}".into(),
                },
            ),
            (
                3,
                ToolBlock {
                    call_id: "call_3".into(),
                    name: "Shell".into(),
                    arguments: "{\"cmd\":\"ls\"}".into(),
                },
            ),
        ])
    );
    assert_single_done(&events, FinishReason::ToolUse);
}

#[tokio::test]
async fn responses_reused_output_index_cannot_change_tool_identity() {
    for (call_id, name) in [("call_2", "Read"), ("call_1", "Shell")] {
        let (events, _) = response(
            ProviderKind::OpenAiResponses,
            vec![
                json!({"type":"response.output_item.added","output_index":1,"item":{"type":"function_call","call_id":"call_1","name":"Read","arguments":"{}"}}),
                json!({"type":"response.output_item.added","output_index":1,"item":{"type":"function_call","call_id":call_id,"name":name,"arguments":"{}"}}),
            ],
            ModelSpec::new("test"),
        )
        .await;
        assert_closed_before_terminal_error(&events, 0, 0, &[1]);
        assert!(
            matches!(events.last(), Some(Err(crate::Error::Protocol(message))) if message.contains("changed")),
            "{events:?}"
        );
    }
}

#[tokio::test]
async fn responses_arguments_for_an_unannounced_output_index_fail_closed() {
    for event in [
        json!({"type":"response.function_call_arguments.delta","output_index":4,"delta":"{}"}),
        json!({"type":"response.function_call_arguments.done","output_index":4,"arguments":"{}"}),
    ] {
        let (events, _) = response(
            ProviderKind::OpenAiResponses,
            vec![
                json!({"type":"response.output_text.delta","output_index":0,"delta":"partial"}),
                event,
                json!({"type":"response.completed","response":{}}),
            ],
            ModelSpec::new("test"),
        )
        .await;
        assert_closed_before_terminal_error(&events, 1, 0, &[]);
        assert!(
            matches!(events.last(), Some(Err(crate::Error::Protocol(message))) if message.contains("unknown output index")),
            "{events:?}"
        );
    }
}

#[tokio::test]
async fn responses_message_items_require_a_valid_phase_and_explicit_index() {
    let (events, _) = response(
        ProviderKind::OpenAiResponses,
        vec![
            json!({"type":"response.output_text.delta","output_index":1,"delta":"partial"}),
            json!({"type":"response.output_item.done","output_index":1,"item":{"type":"message","role":"assistant","phase":"analysis","content":[{"type":"output_text","text":"partial"}]}}),
            json!({"type":"response.completed","response":{}}),
        ],
        ModelSpec::new("test"),
    )
    .await;
    assert_closed_before_terminal_error(&events, 1, 0, &[]);
    assert!(
        matches!(events.last(), Some(Err(crate::Error::Protocol(message))) if message.contains("phase")),
        "{events:?}"
    );
    assert_no_replay_state(&events);

    let (events, _) = response(
        ProviderKind::OpenAiResponses,
        vec![
            json!({"type":"response.output_text.delta","output_index":1,"delta":"partial"}),
            json!({"type":"response.output_item.done","item":{"type":"message","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":"partial"}]}}),
            json!({"type":"response.completed","response":{}}),
        ],
        ModelSpec::new("test"),
    )
    .await;
    assert_closed_before_terminal_error(&events, 1, 0, &[]);
    assert!(
        matches!(events.last(), Some(Err(crate::Error::Provider(message))) if message.contains("output_index")),
        "{events:?}"
    );
    assert_no_replay_state(&events);
}

#[tokio::test]
async fn responses_text_events_reject_a_present_but_non_numeric_output_index() {
    for invalid in [json!("1"), json!(-1), json!(1.5), json!(true)] {
        let (events, _) = response(
            ProviderKind::OpenAiResponses,
            vec![
                json!({"type":"response.output_text.delta","output_index":0,"delta":"A"}),
                json!({"type":"response.output_text.delta","output_index":0,"delta":"C"}),
                json!({"type":"response.output_text.delta","output_index":invalid,"delta":"B"}),
                json!({"type":"response.completed","response":{}}),
            ],
            ModelSpec::new("test"),
        )
        .await;
        assert_closed_before_terminal_error(&events, 1, 0, &[]);
        assert_eq!(text_blocks(&events), vec!["AC".to_string()]);
        assert!(
            matches!(events.last(), Some(Err(crate::Error::Protocol(message))) if message.contains("output_index")),
            "{events:?}"
        );
    }
}

#[tokio::test]
async fn responses_reasoning_events_reject_a_present_but_non_numeric_output_index() {
    let (events, _) = response(
        ProviderKind::OpenAiResponses,
        vec![
            json!({"type":"response.reasoning_summary_text.delta","output_index":0,"delta":"R"}),
            json!({"type":"response.reasoning_summary_text.delta","output_index":"2","delta":"X"}),
            json!({"type":"response.completed","response":{}}),
        ],
        ModelSpec::new("test"),
    )
    .await;
    assert_closed_before_terminal_error(&events, 0, 1, &[]);
    assert_eq!(thinking_blocks(&events), vec!["R".to_string()]);
    assert!(
        matches!(events.last(), Some(Err(crate::Error::Protocol(message))) if message.contains("output_index")),
        "{events:?}"
    );
}
