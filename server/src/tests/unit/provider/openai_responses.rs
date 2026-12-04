use super::*;
use crate::model::ProviderReplayState;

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
            let history = [ProjectedMessage {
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
                    calls: vec![crate::model::ToolCallContent {
                        raw_arguments: None,
                        index: 0,
                        call_id: "call".into(),
                        name: name.into(),
                        arguments: arguments.clone(),
                    }],
                },
            }];
            let wire = responses_input(&history).unwrap();
            let expected = arguments
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| arguments.to_string());
            assert_eq!(wire[0]["arguments"], expected);
            assert_eq!(wire[0]["name"], name);
            let mut restored: Vec<ProjectedMessage> =
                serde_json::from_slice(&serde_json::to_vec(&history).unwrap()).unwrap();
            assert_eq!(responses_input(&restored).unwrap(), wire);
            restored.push(ProjectedMessage {
                message_id: "next".into(),
                role: Role::User,
                content: ProjectedContent::Parts(vec![ContentPart::Text {
                    text: "continue".into(),
                }]),
            });
            assert!(responses_input(&restored).unwrap().starts_with(&wire));
        }
    }
}

#[test]
fn reasoning_replay_projects_response_items_to_valid_input_items() {
    let messages = [ProjectedMessage {
        message_id: "assistant-1".into(),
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
            replay_state: Some(ProviderReplayState {
                provider_kind: "openai_responses".into(),
                value: json!({
                    "items": [{
                        "type": "reasoning",
                        "id": "item-1",
                        "status": "completed",
                        "summary": [{"type": "summary_text", "text": "why"}],
                        "content": [],
                        "encrypted_content": "opaque",
                        "output_only": true
                    }]
                }),
            }),
            calls: Vec::new(),
        },
    }];

    assert_eq!(
        responses_input(&messages).unwrap(),
        vec![json!({
            "type": "reasoning",
            "id": "item-1",
            "summary": [{"type": "summary_text", "text": "why"}],
            "content": [],
            "encrypted_content": "opaque"
        })]
    );
}

#[test]
fn a_later_output_item_reconciles_against_its_own_text() {
    let mut open = false;
    let mut index = None;
    let mut texts = std::collections::BTreeMap::new();

    let text = enter_response_text_item(&json!({"output_index": 0}), &mut index, &mut texts);
    assert_eq!(
        reconcile_response_text(&mut open, text, "checking the file"),
        vec![
            ModelEvent::TextStart,
            ModelEvent::TextDelta("checking the file".into())
        ]
    );
    open = false;

    let text = enter_response_text_item(&json!({"output_index": 2}), &mut index, &mut texts);
    assert_eq!(
        reconcile_response_text(&mut open, text, "the file looks fine"),
        vec![
            ModelEvent::TextStart,
            ModelEvent::TextDelta("the file looks fine".into())
        ]
    );
}

#[test]
fn a_later_output_item_still_repairs_a_truncated_delta_stream() {
    let mut open = true;
    let mut index = None;
    let mut texts = std::collections::BTreeMap::new();

    enter_response_text_item(&json!({"output_index": 0}), &mut index, &mut texts)
        .push_str("checking the file");
    enter_response_text_item(&json!({"output_index": 3}), &mut index, &mut texts)
        .push_str("the file ");
    let text = enter_response_text_item(&json!({"output_index": 3}), &mut index, &mut texts);

    assert_eq!(
        reconcile_response_text(&mut open, text, "the file looks fine"),
        vec![ModelEvent::TextDelta("looks fine".into())]
    );
}

#[test]
fn an_interleaved_item_keeps_its_baseline_until_its_terminal_report() {
    let mut open = false;
    let mut index = None;
    let mut texts = std::collections::BTreeMap::new();

    enter_response_text_item(&json!({"output_index": 0}), &mut index, &mut texts).push_str("first");
    enter_response_text_item(&json!({"output_index": 1}), &mut index, &mut texts)
        .push_str("second");

    let text = enter_response_text_item(&json!({"output_index": 0}), &mut index, &mut texts);
    assert_eq!(text, "first");
    assert!(
        reconcile_response_text(&mut open, text, "first").is_empty(),
        "the late terminal report must not replay text the client already saw"
    );
}

#[test]
fn the_first_explicit_index_adopts_the_unindexed_prefix() {
    // The unindexed delta already opened text, as its branch does.
    let mut open = true;
    let mut index = None;
    let mut texts = std::collections::BTreeMap::new();

    enter_response_text_item(&json!({}), &mut index, &mut texts).push_str("hello");
    let text = enter_response_text_item(&json!({"output_index": 2}), &mut index, &mut texts);

    assert_eq!(text, "hello");
    assert_eq!(
        reconcile_response_text(&mut open, text, "hello world"),
        vec![ModelEvent::TextDelta(" world".into())]
    );
}

#[test]
fn repeated_reports_for_one_output_item_do_not_replay_its_text() {
    let mut open = false;
    let mut index = None;
    let mut texts = std::collections::BTreeMap::new();
    let event = json!({"output_index": 0});

    enter_response_text_item(&event, &mut index, &mut texts);
    let text = enter_response_text_item(&event, &mut index, &mut texts);
    assert_eq!(
        reconcile_response_text(&mut open, text, "done"),
        vec![ModelEvent::TextStart, ModelEvent::TextDelta("done".into())]
    );
    open = false;

    let text = enter_response_text_item(&event, &mut index, &mut texts);
    assert!(reconcile_response_text(&mut open, text, "done").is_empty());
}

// Local HTTP/SSE streams: association of interleaved output_index items.

use crate::model::{ModelRequest, ModelSpec, PromptSpec};
use futures_util::StreamExt;
use std::time::Duration;

async fn response_stream(events: Vec<Value>) -> Vec<crate::Result<ModelEvent>> {
    let sse = events
        .iter()
        .map(|event| {
            format!(
                "event: {}\ndata: {event}\n\n",
                event["type"].as_str().unwrap_or("message")
            )
        })
        .collect::<String>();
    let app = axum::Router::new().route(
        "/responses",
        axum::routing::post(move || {
            let sse = sse.clone();
            async move { ([("content-type", "text/event-stream")], sse) }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let provider = OpenAiResponsesProvider::new(
        reqwest::Client::builder().no_proxy().build().unwrap(),
        ProviderConfig {
            kind: crate::config::ProviderKind::OpenAiResponses,
            request_url: format!("http://{address}/responses"),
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
    let events = tokio::time::timeout(
        Duration::from_secs(5),
        provider
            .stream(invocation, tokio_util::sync::CancellationToken::new())
            .collect::<Vec<_>>(),
    )
    .await
    .expect("Responses stream timed out");
    server.abort();
    let _ = server.await;
    events
}

/// Serves the prefix as one SSE chunk and then leaves the body open, so the
/// test can cancel a live stream after deterministic prefix events instead of
/// racing a wall-clock delay.
async fn cancellable_response_stream(
    events: Vec<Value>,
    cancellation: tokio_util::sync::CancellationToken,
) -> Vec<crate::Result<ModelEvent>> {
    let sse = events
        .iter()
        .map(|event| {
            format!(
                "event: {}\ndata: {event}\n\n",
                event["type"].as_str().unwrap_or("message")
            )
        })
        .collect::<String>()
        .into_bytes();
    let app = axum::Router::new().route(
        "/responses",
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
    let provider = OpenAiResponsesProvider::new(
        reqwest::Client::builder().no_proxy().build().unwrap(),
        ProviderConfig {
            kind: crate::config::ProviderKind::OpenAiResponses,
            request_url: format!("http://{address}/responses"),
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
    let mut stream = provider.stream(invocation, cancellation.clone());
    let mut observed = Vec::new();
    while !observed
        .iter()
        .any(|event| matches!(event, Ok(ModelEvent::ToolCallArgumentsDelta { .. })))
    {
        let event = tokio::time::timeout(Duration::from_secs(5), stream.next())
            .await
            .expect("Responses prefix timed out")
            .expect("Responses prefix ended early");
        observed.push(event);
    }
    cancellation.cancel();
    while let Some(event) = tokio::time::timeout(Duration::from_secs(5), stream.next())
        .await
        .expect("cancelled Responses stream timed out")
    {
        observed.push(event);
    }
    server.abort();
    let _ = server.await;
    observed
}

fn text_delta(index: u64, delta: &str) -> Value {
    json!({"type":"response.output_text.delta","output_index":index,"delta":delta})
}

fn text_done(index: u64, text: &str) -> Value {
    json!({"type":"response.output_text.done","output_index":index,"text":text})
}

fn message_done(index: u64, phase: &str, text: &str) -> Value {
    json!({"type":"response.output_item.done","output_index":index,"item":{"type":"message","role":"assistant","phase":phase,"content":[{"type":"output_text","text":text}]}})
}

fn reasoning_delta(index: u64, delta: &str) -> Value {
    json!({"type":"response.reasoning_summary_text.delta","output_index":index,"delta":delta})
}

fn reasoning_done(index: u64) -> Value {
    json!({"type":"response.reasoning_summary_text.done","output_index":index})
}

fn reasoning_item(index: u64, id: &str) -> Value {
    json!({"type":"response.output_item.done","output_index":index,"item":{"type":"reasoning","id":id,"summary":[],"content":[],"encrypted_content":format!("opaque-{id}")}})
}

fn tool_added(index: u64, call_id: &str, name: &str) -> Value {
    json!({"type":"response.output_item.added","output_index":index,"item":{"type":"function_call","call_id":call_id,"name":name}})
}

fn tool_arguments_delta(index: u64, delta: &str) -> Value {
    json!({"type":"response.function_call_arguments.delta","output_index":index,"delta":delta})
}

fn tool_arguments_done(index: u64, arguments: &str) -> Value {
    json!({"type":"response.function_call_arguments.done","output_index":index,"arguments":arguments})
}

fn tool_done(index: u64, call_id: &str, name: &str, arguments: &str) -> Value {
    json!({"type":"response.output_item.done","output_index":index,"item":{"type":"function_call","call_id":call_id,"name":name,"arguments":arguments}})
}

fn completed() -> Value {
    json!({"type":"response.completed","response":{"usage":{"input_tokens":3,"output_tokens":2,"total_tokens":5}}})
}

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

/// Each tool index has one start, one argument stream, and one end.
fn tool_blocks(events: &[crate::Result<ModelEvent>]) -> std::collections::BTreeMap<usize, String> {
    let mut blocks = std::collections::BTreeMap::<usize, String>::new();
    let mut ended = std::collections::BTreeSet::new();
    for event in events {
        match event {
            Ok(ModelEvent::ToolCallStart { index, .. }) => {
                assert!(
                    blocks.insert(*index, String::new()).is_none(),
                    "duplicate ToolCallStart for index {index}: {events:?}"
                );
            }
            Ok(ModelEvent::ToolCallArgumentsDelta { index, delta }) => {
                assert!(
                    !ended.contains(index),
                    "arguments after ToolCallEnd for index {index}: {events:?}"
                );
                blocks
                    .get_mut(index)
                    .unwrap_or_else(|| {
                        panic!("arguments before ToolCallStart for {index}: {events:?}")
                    })
                    .push_str(delta);
            }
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

fn usage_count(events: &[crate::Result<ModelEvent>]) -> usize {
    events
        .iter()
        .filter(|event| matches!(event, Ok(ModelEvent::Usage(_))))
        .count()
}

fn replay_state(events: &[crate::Result<ModelEvent>]) -> Option<crate::model::ProviderReplayState> {
    events.iter().find_map(|event| match event {
        Ok(ModelEvent::ProviderReplayState(state)) => Some(state.clone()),
        _ => None,
    })
}

#[tokio::test]
async fn interleaved_text_items_survive_out_of_order_item_done() {
    let events = response_stream(vec![
        text_delta(0, "A"),
        text_delta(2, "B"),
        text_delta(0, "C"),
        // Item 0 finishes while item 2 is still live. Its terminal events must
        // not close item 2's block or replay item 2's text.
        text_done(0, "AC"),
        text_delta(2, "D"),
        text_done(2, "BD"),
        message_done(2, "final_answer", "BD"),
        message_done(0, "commentary", "AC"),
        completed(),
    ])
    .await;

    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(text_blocks(&events), vec!["ABCD".to_string()]);
    assert_eq!(end_counts(&events), (1, 0, vec![]));
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, Ok(ModelEvent::Usage(_))))
            .count(),
        1,
        "the interleaved stream must keep exactly one terminal usage: {events:?}"
    );
    assert!(matches!(
        events.last(),
        Some(Ok(ModelEvent::Done(FinishReason::Stop)))
    ));
    assert_eq!(
        replay_state(&events).unwrap().value,
        json!({"items":[
            {"type":"message","role":"assistant","phase":"commentary","content":"AC"},
            {"type":"message","role":"assistant","phase":"final_answer","content":"BD"},
        ]})
    );
}

#[tokio::test]
async fn explicit_null_phase_is_kept_in_replay_and_dropped_from_provider_input() {
    let events = response_stream(vec![
        text_delta(0, "answer"),
        json!({"type":"response.completed","response":{"output":[
            {"type":"message","role":"assistant","phase":null,"content":"answer"}
        ]}}),
    ])
    .await;
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    let replay = replay_state(&events).expect("replay state");
    assert_eq!(replay.value["items"][0]["phase"], Value::Null);

    let message = ProjectedMessage {
        message_id: "assistant".into(),
        role: Role::Assistant,
        content: ProjectedContent::Assistant {
            text: "answer".into(),
            thinking: String::new(),
            replay_state: Some(replay),
            calls: Vec::new(),
            parts: Vec::new(),
            reasoning: Vec::new(),
            provider_message_id: None,
            openai_phase: Default::default(),
            anthropic_native_content: None,
            lineage_tag: None,
        },
    };
    let input = responses_input(&[message]).unwrap();
    assert_eq!(input[0]["content"], "answer");
    assert!(
        input[0].get("phase").is_none(),
        "an explicit null phase is response metadata, not provider input"
    );
}

#[tokio::test]
async fn interleaved_reasoning_items_close_thinking_only_after_every_item() {
    let events = response_stream(vec![
        reasoning_delta(3, "R0"),
        reasoning_delta(1, "S0"),
        text_delta(2, "A"),
        reasoning_delta(3, "R1"),
        // Item 3 finishes first; item 1 is still reasoning, so the thinking
        // block must stay open and text must keep flowing beside it.
        reasoning_done(3),
        text_delta(2, "B"),
        reasoning_delta(1, "S1"),
        reasoning_done(1),
        text_done(2, "AB"),
        message_done(2, "final_answer", "AB"),
        reasoning_item(3, "r3"),
        reasoning_item(1, "r1"),
        completed(),
    ])
    .await;

    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(thinking_blocks(&events), vec!["R0S0R1S1".to_string()]);
    assert_eq!(text_blocks(&events), vec!["AB".to_string()]);
    assert_eq!(end_counts(&events), (1, 1, vec![]));
    assert_eq!(usage_count(&events), 1, "{events:?}");
    let thinking_end = events
        .iter()
        .position(|event| matches!(event, Ok(ModelEvent::ThinkingEnd)))
        .unwrap();
    let text_end = events
        .iter()
        .position(|event| matches!(event, Ok(ModelEvent::TextEnd)))
        .unwrap();
    assert!(
        thinking_end < text_end,
        "thinking must close before the text terminal: {events:?}"
    );
    assert_eq!(
        replay_state(&events).unwrap().value,
        json!({"items":[
            {"type":"reasoning","id":"r1","summary":[],"content":[],"encrypted_content":"opaque-r1"},
            {"type":"message","role":"assistant","phase":"final_answer","content":"AB"},
            {"type":"reasoning","id":"r3","summary":[],"content":[],"encrypted_content":"opaque-r3"},
        ]})
    );
}

#[tokio::test]
async fn interleaved_tool_text_and_reasoning_close_independently() {
    let events = response_stream(vec![
        text_delta(0, "checking"),
        tool_added(1, "call_1", "Read"),
        tool_arguments_delta(1, "{\"path\":"),
        reasoning_delta(2, "why"),
        // The tool item finishes while text and reasoning are still live.
        tool_done(1, "call_1", "Read", "{\"path\":\"x\"}"),
        reasoning_delta(2, "!"),
        text_delta(0, " now"),
        text_done(0, "checking now"),
        message_done(0, "commentary", "checking now"),
        reasoning_done(2),
        reasoning_item(2, "r2"),
        completed(),
    ])
    .await;

    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(text_blocks(&events), vec!["checking now".to_string()]);
    assert_eq!(thinking_blocks(&events), vec!["why!".to_string()]);
    assert_eq!(
        tool_blocks(&events),
        std::collections::BTreeMap::from([(1, "{\"path\":\"x\"}".to_string())])
    );
    assert_eq!(end_counts(&events), (1, 1, vec![1]));
    assert_eq!(usage_count(&events), 1, "{events:?}");
    assert!(matches!(
        events.last(),
        Some(Ok(ModelEvent::Done(FinishReason::ToolUse)))
    ));
    let tool_end = events
        .iter()
        .position(|event| matches!(event, Ok(ModelEvent::ToolCallEnd { index: 1 })))
        .unwrap();
    let last_text_delta = events
        .iter()
        .rposition(|event| matches!(event, Ok(ModelEvent::TextDelta(_))))
        .unwrap();
    let last_thinking_delta = events
        .iter()
        .rposition(|event| matches!(event, Ok(ModelEvent::ThinkingDelta(_))))
        .unwrap();
    let thinking_end = events
        .iter()
        .position(|event| matches!(event, Ok(ModelEvent::ThinkingEnd)))
        .unwrap();
    assert!(
        tool_end < last_text_delta,
        "the text item must continue after the tool item ends: {events:?}"
    );
    assert!(
        last_thinking_delta < thinking_end && tool_end < thinking_end,
        "thinking must stay live past the tool end: {events:?}"
    );
    assert_eq!(
        replay_state(&events).unwrap().value,
        json!({"items":[
            {"type":"message","role":"assistant","phase":"commentary","content":"checking now"},
            {"type":"reasoning","id":"r2","summary":[],"content":[],"encrypted_content":"opaque-r2"},
        ]})
    );
}

#[tokio::test]
async fn terminal_only_item_done_does_not_close_a_live_interleaved_block() {
    let events = response_stream(vec![
        reasoning_delta(3, "R"),
        text_delta(1, "A"),
        // A terminal-only message item arrives between live items. It appends
        // its text but must not end the text block of item 1.
        message_done(0, "commentary", "early"),
        reasoning_done(3),
        text_delta(1, "B"),
        text_done(1, "AB"),
        message_done(1, "final_answer", "AB"),
        completed(),
    ])
    .await;

    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(text_blocks(&events), vec!["AearlyB".to_string()]);
    assert_eq!(thinking_blocks(&events), vec!["R".to_string()]);
    assert_eq!(end_counts(&events), (1, 1, vec![]));
    assert_eq!(usage_count(&events), 1, "{events:?}");
    assert!(matches!(
        events.last(),
        Some(Ok(ModelEvent::Done(FinishReason::Stop)))
    ));
    assert_eq!(
        replay_state(&events).unwrap().value,
        json!({"items":[
            {"type":"message","role":"assistant","phase":"commentary","content":"early"},
            {"type":"message","role":"assistant","phase":"final_answer","content":"AB"},
        ]})
    );
}

#[tokio::test]
async fn empty_done_waits_for_the_terminal_item_snapshot() {
    // The official schema allows an empty `arguments.done`, and the Responses
    // SDK treats an empty snapshot as "not finalized": the terminal item
    // carries the complete arguments. The call must not close early.
    let events = response_stream(vec![
        tool_added(2, "call_2", "Read"),
        tool_arguments_done(2, ""),
        tool_done(2, "call_2", "Read", "{\"path\":\"x\"}"),
        completed(),
    ])
    .await;

    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(
        tool_blocks(&events),
        std::collections::BTreeMap::from([(2, "{\"path\":\"x\"}".to_string())])
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(
                event,
                Ok(ModelEvent::ToolCallArgumentsDelta { index: 2, .. })
            ))
            .count(),
        1,
        "{events:?}"
    );
    assert_eq!(end_counts(&events), (0, 0, vec![2]));
    assert_eq!(usage_count(&events), 1, "{events:?}");
    assert!(matches!(
        events.last(),
        Some(Ok(ModelEvent::Done(FinishReason::ToolUse)))
    ));
}

#[tokio::test]
async fn missing_arguments_done_waits_for_the_terminal_item_snapshot() {
    // A missing arguments field follows the same non-terminal rule as an
    // empty snapshot; the terminal item supplies the complete arguments.
    let events = response_stream(vec![
        tool_added(6, "call_6", "Read"),
        json!({"type":"response.function_call_arguments.done","output_index":6}),
        tool_done(6, "call_6", "Read", "{\"path\":\"x\"}"),
        completed(),
    ])
    .await;

    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(
        tool_blocks(&events),
        std::collections::BTreeMap::from([(6, "{\"path\":\"x\"}".to_string())])
    );
    assert_eq!(end_counts(&events), (0, 0, vec![6]));
    assert_eq!(usage_count(&events), 1, "{events:?}");
    assert!(matches!(
        events.last(),
        Some(Ok(ModelEvent::Done(FinishReason::ToolUse)))
    ));
}

#[tokio::test]
async fn late_arguments_delta_after_a_complete_done_is_protocol() {
    // A non-empty `arguments.done` is a real terminal. Arguments emitted after
    // it would land after the unique ToolCallEnd, so the stream must fail
    // closed instead of accepting the post-terminal append.
    let events = response_stream(vec![
        tool_added(1, "call_1", "Shell"),
        tool_arguments_delta(1, "{\"cmd\":\"ls\"}"),
        tool_arguments_done(1, "{\"cmd\":\"ls\"}"),
        tool_arguments_delta(1, " "),
        completed(),
    ])
    .await;

    let last_end = events
        .iter()
        .rposition(|event| matches!(event, Ok(ModelEvent::ToolCallEnd { index: 1 })))
        .expect("the completed arguments must close the call");
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, Ok(ModelEvent::ToolCallEnd { index: 1 })))
            .count(),
        1,
        "{events:?}"
    );
    assert!(
        events.iter().enumerate().all(|(position, event)| {
            position < last_end
                || !matches!(
                    event,
                    Ok(ModelEvent::ToolCallArgumentsDelta { index: 1, .. })
                )
        }),
        "no argument delta may follow the terminal end: {events:?}"
    );
    assert_eq!(end_counts(&events), (0, 0, vec![1]));
    assert_eq!(usage_count(&events), 0, "{events:?}");
    assert!(
        matches!(events.last(), Some(Err(crate::Error::Protocol(message))) if message.contains("after the call ended")),
        "{events:?}"
    );
    assert!(!events
        .iter()
        .any(|event| matches!(event, Ok(ModelEvent::Done(_)))));
}

#[tokio::test]
async fn repeated_empty_done_and_a_matching_final_snapshot_close_once() {
    let events = response_stream(vec![
        tool_added(3, "call_3", "Read"),
        tool_arguments_done(3, ""),
        tool_arguments_done(3, ""),
        tool_done(3, "call_3", "Read", "{\"path\":\"x\"}"),
        // A duplicate item.done with the same final snapshot is idempotent.
        tool_done(3, "call_3", "Read", "{\"path\":\"x\"}"),
        completed(),
    ])
    .await;

    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(
        tool_blocks(&events),
        std::collections::BTreeMap::from([(3, "{\"path\":\"x\"}".to_string())])
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(
                event,
                Ok(ModelEvent::ToolCallArgumentsDelta { index: 3, .. })
            ))
            .count(),
        1,
        "{events:?}"
    );
    assert_eq!(end_counts(&events), (0, 0, vec![3]));
    assert_eq!(usage_count(&events), 1, "{events:?}");
    assert!(matches!(
        events.last(),
        Some(Ok(ModelEvent::Done(FinishReason::ToolUse)))
    ));
}

#[tokio::test]
async fn matching_terminal_snapshot_after_a_complete_done_is_idempotent() {
    let events = response_stream(vec![
        tool_added(5, "call_5", "Read"),
        tool_arguments_delta(5, "{\"path\":"),
        tool_arguments_done(5, "{\"path\":\"x\"}"),
        // The item snapshot equals the already finalized arguments: it must
        // not append a delta after ToolCallEnd or close a second time.
        tool_done(5, "call_5", "Read", "{\"path\":\"x\"}"),
        completed(),
    ])
    .await;

    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(
        tool_blocks(&events),
        std::collections::BTreeMap::from([(5, "{\"path\":\"x\"}".to_string())])
    );
    assert_eq!(end_counts(&events), (0, 0, vec![5]));
    assert_eq!(usage_count(&events), 1, "{events:?}");
    assert!(matches!(
        events.last(),
        Some(Ok(ModelEvent::Done(FinishReason::ToolUse)))
    ));
}

#[tokio::test]
async fn empty_arguments_function_closes_once_without_a_delta() {
    // A no-argument function is legal: the empty done and the empty terminal
    // snapshot must not invent an argument delta or a second end.
    let events = response_stream(vec![
        tool_added(4, "call_4", "Ping"),
        tool_arguments_done(4, ""),
        tool_done(4, "call_4", "Ping", ""),
        completed(),
    ])
    .await;

    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(
        tool_blocks(&events),
        std::collections::BTreeMap::from([(4, String::new())])
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(
                event,
                Ok(ModelEvent::ToolCallArgumentsDelta { index: 4, .. })
            ))
            .count(),
        0,
        "{events:?}"
    );
    assert_eq!(end_counts(&events), (0, 0, vec![4]));
    assert_eq!(usage_count(&events), 1, "{events:?}");
    assert!(matches!(
        events.last(),
        Some(Ok(ModelEvent::Done(FinishReason::ToolUse)))
    ));
}

#[tokio::test]
async fn cancellation_closes_started_text_thinking_and_tool_blocks() {
    let cancellation = tokio_util::sync::CancellationToken::new();
    let events = cancellable_response_stream(
        vec![
            text_delta(0, "partial"),
            reasoning_delta(1, "why"),
            tool_added(2, "call_2", "Read"),
            tool_arguments_delta(2, "{\"path\":\"/tmp/a\""),
        ],
        cancellation,
    )
    .await;

    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(text_blocks(&events), vec!["partial".to_string()]);
    assert_eq!(thinking_blocks(&events), vec!["why".to_string()]);
    assert_eq!(
        tool_blocks(&events),
        std::collections::BTreeMap::from([(2, "{\"path\":\"/tmp/a\"".to_string())])
    );
    assert_eq!(end_counts(&events), (1, 1, vec![2]));
    assert_eq!(usage_count(&events), 0, "{events:?}");
    assert!(!events
        .iter()
        .any(|event| matches!(event, Ok(ModelEvent::Done(_)))));
}

#[tokio::test]
async fn longer_terminal_snapshot_after_a_complete_done_is_protocol() {
    // A non-empty `arguments.done` is terminal even when its JSON is only a
    // prefix. A later item.done that extends that prefix would emit an
    // argument delta after the unique ToolCallEnd, so it must fail closed.
    let events = response_stream(vec![
        tool_added(7, "call_7", "Read"),
        tool_arguments_delta(7, "{\"path\":\""),
        tool_arguments_done(7, "{\"path\":\""),
        tool_done(7, "call_7", "Read", "{\"path\":\"/tmp/a\"}"),
        completed(),
    ])
    .await;

    let last_end = events
        .iter()
        .rposition(|event| matches!(event, Ok(ModelEvent::ToolCallEnd { index: 7 })))
        .expect("the non-empty done must close the call");
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, Ok(ModelEvent::ToolCallEnd { index: 7 })))
            .count(),
        1,
        "{events:?}"
    );
    assert!(
        events.iter().enumerate().all(|(position, event)| {
            position < last_end
                || !matches!(
                    event,
                    Ok(ModelEvent::ToolCallArgumentsDelta { index: 7, .. })
                )
        }),
        "no argument delta may follow the terminal end: {events:?}"
    );
    assert_eq!(end_counts(&events), (0, 0, vec![7]));
    assert_eq!(usage_count(&events), 0, "{events:?}");
    assert!(
        matches!(events.last(), Some(Err(crate::Error::Protocol(message))) if message.contains("after the call ended")),
        "{events:?}"
    );
    assert!(!events
        .iter()
        .any(|event| matches!(event, Ok(ModelEvent::Done(_)))));
}

#[tokio::test]
async fn arguments_done_without_an_added_item_stays_protocol() {
    // The empty/missing done wait for item.done only inside the normal
    // lifecycle that starts with `response.output_item.added`. Without an
    // added item there is no output index state to complete; keep failing
    // closed instead of silently adopting a legacy/relay shape.
    let events = response_stream(vec![tool_arguments_done(9, ""), completed()]).await;

    assert_eq!(events.len(), 2, "{events:?}");
    assert!(
        matches!(&events[1], Err(crate::Error::Protocol(message)) if message.contains("unknown output index")),
        "{events:?}"
    );
    assert!(!events
        .iter()
        .any(|event| matches!(event, Ok(ModelEvent::ToolCallStart { .. }))));
}
