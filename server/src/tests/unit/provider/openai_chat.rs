use super::*;
use crate::{
    config::ProviderKind,
    model::{ModelRequest, ModelSpec, PromptSpec, Role},
};
use futures_util::StreamExt;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

#[test]
fn tool_history_strings_are_execution_text_not_json_string_values() {
    for arguments in [
        json!({"patch":"text"}),
        json!("bare\npatch"),
        json!("\"quoted\""),
        json!("null"),
        json!("[1]"),
        json!("42"),
        json!("{\"patch\":"),
    ] {
        for name in ["ApplyPatch", "Read", "apply_patch", "ApplyPatch-v2"] {
            let call = ToolCallContent {
                raw_arguments: None,
                index: 0,
                call_id: "call".into(),
                name: name.into(),
                arguments: arguments.clone(),
            };
            let wire = openai_tool_call(&call).unwrap();
            let expected = arguments
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| arguments.to_string());
            assert_eq!(wire["function"]["arguments"], expected);
            assert_eq!(wire["function"]["name"], name);
            let restored: ToolCallContent =
                serde_json::from_value(serde_json::to_value(&call).unwrap()).unwrap();
            assert_eq!(openai_tool_call(&restored).unwrap(), wire);
            let history = vec![ProjectedMessage {
                message_id: "model".into(),
                role: Role::Assistant,
                content: ProjectedContent::Assistant {
                    parts: Vec::new(),
                    reasoning: Vec::new(),
                    provider_message_id: None,
                    openai_phase: Default::default(),
                    anthropic_native_content: None,
                    lineage_tag: None,

                    text: String::new(),
                    thinking: String::new(),
                    replay_state: None,
                    calls: vec![restored],
                },
            }];
            let before = openai_chat_messages("system", &history).unwrap();
            let mut after = history;
            after.push(ProjectedMessage {
                message_id: "next".into(),
                role: Role::User,
                content: ProjectedContent::Parts(vec![ContentPart::Text {
                    text: "continue".into(),
                }]),
            });
            assert!(openai_chat_messages("system", &after)
                .unwrap()
                .starts_with(&before));
        }
    }
}

#[test]
fn observed_tool_calls_outrank_ordinary_stop_reasons() {
    assert_eq!(map_finish("stop", true), FinishReason::ToolUse);
    assert_eq!(map_finish("", true), FinishReason::ToolUse);
}

#[test]
fn content_filter_never_executes_observed_tool_calls() {
    assert_eq!(map_finish("content_filter", true), FinishReason::Stop);
    assert_eq!(map_finish("content_filter", false), FinishReason::Stop);
}

#[test]
fn finish_reason_mapping_without_tool_calls_is_unchanged() {
    assert_eq!(map_finish("stop", false), FinishReason::Stop);
    assert_eq!(map_finish("content_filter", false), FinishReason::Stop);
    assert_eq!(map_finish("", false), FinishReason::Stop);
    assert_eq!(map_finish("tool_calls", false), FinishReason::ToolUse);
    assert_eq!(map_finish("function_call", false), FinishReason::ToolUse);
}

#[test]
fn a_truncated_response_stays_truncated_even_with_tool_calls() {
    assert_eq!(map_finish("length", true), FinishReason::Length);
    assert_eq!(map_finish("length", false), FinishReason::Length);
}

#[test]
fn tool_images_follow_the_complete_tool_result_group_as_user_content() {
    let result = |id: &str, image| ProjectedMessage {
        message_id: id.into(),
        role: Role::Tool,
        content: ProjectedContent::ToolResult(crate::model::ToolResultContent {
            call_id: id.into(),
            name: "Read".into(),
            parts: vec![crate::model::ToolResultPart::text("result")],
            is_error: false,
            provider_parts: if image {
                vec![
                    ContentPart::Text {
                        text: "image result".into(),
                    },
                    ContentPart::Image {
                        mime_type: "image/png".into(),
                        data: vec![1, 2],
                    },
                ]
            } else {
                vec![]
            },
        }),
    };
    let messages = openai_chat_messages("", &[result("one", true), result("two", false)]).unwrap();
    assert_eq!(
        messages[0],
        json!({"role":"tool","tool_call_id":"one","content":"image result"})
    );
    assert_eq!(
        messages[1],
        json!({"role":"tool","tool_call_id":"two","content":"result"})
    );
    assert_eq!(
        messages[2],
        json!({"role":"user","content":[{"type":"image_url","image_url":{"url":"data:image/png;base64,AQI="}}]})
    );
}

// Local HTTP/SSE cancellation: block ends must come from the adapter itself.

/// Serves the whole prefix as one SSE chunk and then leaves the body open.
/// The caller cancels only after observing the prefix in the provider stream,
/// so the cancellation lands in a live, blocked HTTP response instead of
/// racing the request setup.
async fn cancellable_chat_stream(
    events: Vec<Value>,
    cancel_on: ModelEventDiscriminator,
) -> Vec<crate::Result<ModelEvent>> {
    let sse = events
        .iter()
        .map(|event| format!("data: {event}\n\n"))
        .collect::<String>()
        .into_bytes();
    let app = axum::Router::new().route(
        "/chat",
        axum::routing::post(move || {
            let sse = sse.clone();
            async move {
                let body = axum::body::Body::from_stream(
                    futures_util::stream::once(async move {
                        Ok::<_, std::io::Error>(axum::body::Bytes::from(sse))
                    })
                    .chain(futures_util::stream::pending()),
                );
                (
                    [(
                        axum::http::header::CONTENT_TYPE.as_str(),
                        "text/event-stream",
                    )],
                    body,
                )
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let provider = OpenAiChatProvider::new(
        reqwest::Client::builder().no_proxy().build().unwrap(),
        ProviderConfig {
            kind: ProviderKind::OpenAiChat,
            request_url: format!("http://{address}/chat"),
            api_key: "test-only".into(),
            custom_headers: Default::default(),
            max_output_tokens: None,
        },
    );
    let invocation = ModelInvocation {
        call_id: "call".into(),
        invocation_id: "invocation".into(),
        conversation_id: "conversation".into(),
        provider_call_index: 0,
        request: ModelRequest {
            prompt: PromptSpec {
                instructions: String::new(),
                tools: vec![],
            },
            model: ModelSpec::new("test-model"),
            history: vec![],
        },
    };
    let cancellation = CancellationToken::new();
    let mut stream = provider.stream(invocation, cancellation.clone());
    let mut events = Vec::new();
    loop {
        let next = tokio::time::timeout(Duration::from_secs(5), stream.next())
            .await
            .expect("Chat stream timed out");
        let Some(event) = next else { break };
        let matched = cancel_on.matches(&event);
        events.push(event);
        if matched {
            cancellation.cancel();
        }
    }
    server.abort();
    let _ = server.await;
    events
}

#[derive(Clone, Copy)]
enum ModelEventDiscriminator {
    ThinkingDelta,
    TextDelta,
    ToolArguments,
}

impl ModelEventDiscriminator {
    fn matches(self, event: &crate::Result<ModelEvent>) -> bool {
        matches!(
            (self, event),
            (Self::ThinkingDelta, Ok(ModelEvent::ThinkingDelta(_)))
                | (Self::TextDelta, Ok(ModelEvent::TextDelta(_)))
                | (
                    Self::ToolArguments,
                    Ok(ModelEvent::ToolCallArgumentsDelta { .. })
                )
        )
    }
}

fn chat_delta(delta: Value) -> Value {
    json!({"choices":[{"delta":delta}]})
}

fn end_counts(events: &[crate::Result<ModelEvent>]) -> (usize, usize, Vec<usize>) {
    let mut text = 0;
    let mut thinking = 0;
    let mut tools = Vec::new();
    for event in events {
        match event {
            Ok(ModelEvent::TextEnd) => text += 1,
            Ok(ModelEvent::ThinkingEnd) => thinking += 1,
            Ok(ModelEvent::ToolCallEnd { index }) => tools.push(*index),
            _ => {}
        }
    }
    (text, thinking, tools)
}

fn usage_count(events: &[crate::Result<ModelEvent>]) -> usize {
    events
        .iter()
        .filter(|event| matches!(event, Ok(ModelEvent::Usage(_))))
        .count()
}

fn assert_no_done(events: &[crate::Result<ModelEvent>]) {
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Ok(ModelEvent::Done(_)))),
        "cancellation must not synthesize Done: {events:?}"
    );
}

#[tokio::test]
async fn cancellation_closes_open_text_and_tool_blocks_once_without_done_or_usage() {
    let events = cancellable_chat_stream(
        vec![
            chat_delta(json!({"content":"partial"})),
            chat_delta(json!({"tool_calls":[
                {"index":0,"id":"call_0","function":{"name":"Read","arguments":"{\"path\":\"/tmp/a\""}},
                {"index":1,"id":"call_1","function":{"name":"Grep","arguments":"{\"pattern\":\"x\""}}
            ]})),
            // Index 2 never receives an id or name, so it never started and
            // must not be closed by cancellation.
            chat_delta(json!({"tool_calls":[{"index":2,"function":{"arguments":"{}"}}]})),
        ],
        ModelEventDiscriminator::ToolArguments,
    )
    .await;

    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(
        end_counts(&events),
        (1, 0, vec![0, 1]),
        "each started block closes exactly once: {events:?}"
    );
    assert_eq!(usage_count(&events), 0, "{events:?}");
    assert_no_done(&events);
    assert!(
        events.iter().any(|event| matches!(
            event,
            Ok(ModelEvent::ToolCallArgumentsDelta { index: 0, delta })
                if delta == "{\"path\":\"/tmp/a\""
        )),
        "the partial arguments stay visible to the cycle: {events:?}"
    );
}

#[tokio::test]
async fn cancellation_closes_an_open_thinking_block_once_without_done_or_usage() {
    let events = cancellable_chat_stream(
        vec![chat_delta(json!({"reasoning_content":"why"}))],
        ModelEventDiscriminator::ThinkingDelta,
    )
    .await;

    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(
        end_counts(&events),
        (0, 1, Vec::new()),
        "the open thinking block closes exactly once: {events:?}"
    );
    assert_eq!(usage_count(&events), 0, "{events:?}");
    assert_no_done(&events);
}

#[tokio::test]
async fn cancellation_after_an_already_closed_block_does_not_end_it_twice() {
    let events = cancellable_chat_stream(
        vec![
            chat_delta(json!({"reasoning_content":"why"})),
            // The first content delta closes thinking; cancellation happens
            // after the text block is the only open one.
            chat_delta(json!({"content":"partial"})),
        ],
        ModelEventDiscriminator::TextDelta,
    )
    .await;

    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(
        end_counts(&events),
        (1, 1, Vec::new()),
        "the reasoning close on text entry and the cancel close are distinct: {events:?}"
    );
    assert_eq!(usage_count(&events), 0, "{events:?}");
    assert_no_done(&events);
}
