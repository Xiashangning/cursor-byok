//! Provider tool-call id normalization tests.

use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};

use futures_util::StreamExt;
use tokio_util::sync::CancellationToken;

use super::*;
use crate::model::{
    ModelRequest, ModelSpec, ProjectedContent, ProjectedMessage, PromptSpec, Role, ToolCallContent,
    ToolResultContent, ToolResultPart,
};
use crate::provider::{ModelEvent, Provider, ProviderStream};

struct RecordingProvider {
    calls: AtomicUsize,
    history: Mutex<Option<Vec<ProjectedMessage>>>,
}

impl RecordingProvider {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
            history: Mutex::new(None),
        }
    }
}

impl Provider for RecordingProvider {
    fn stream(
        &self,
        invocation: ModelInvocation,
        _cancellation: CancellationToken,
    ) -> ProviderStream {
        self.calls.fetch_add(1, Ordering::SeqCst);
        *self.history.lock().unwrap() = Some(invocation.request.history);
        Box::pin(futures_util::stream::empty::<crate::Result<ModelEvent>>())
    }
}

fn assistant(calls: &[(&str, usize)]) -> ProjectedMessage {
    ProjectedMessage {
        message_id: "assistant".into(),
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
            calls: calls
                .iter()
                .map(|(call_id, index)| ToolCallContent {
                    raw_arguments: None,
                    index: *index,
                    call_id: (*call_id).into(),
                    name: "Read".into(),
                    arguments: serde_json::json!({}),
                })
                .collect(),
        },
    }
}

fn tool_result(call_id: &str) -> ProjectedMessage {
    ProjectedMessage {
        message_id: format!("result-{call_id}"),
        role: Role::Tool,
        content: ProjectedContent::ToolResult(ToolResultContent {
            call_id: call_id.into(),
            name: "Read".into(),
            parts: vec![ToolResultPart::text("ok")],
            is_error: false,
            provider_parts: Vec::new(),
        }),
    }
}

fn invocation(history: Vec<ProjectedMessage>) -> ModelInvocation {
    ModelInvocation {
        call_id: "call".into(),
        invocation_id: "invocation".into(),
        conversation_id: "conversation".into(),
        provider_call_index: 0,
        request: ModelRequest {
            model: ModelSpec::new("test"),
            prompt: PromptSpec {
                instructions: String::new(),
                tools: vec![],
            },
            history,
        },
    }
}

fn provider_safe(call_id: &str) -> bool {
    !call_id.is_empty()
        && call_id.chars().count() <= 64
        && call_id
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '_' | '-'))
}

#[tokio::test]
async fn collision_is_rejected_before_the_inner_provider() {
    let recorder = Arc::new(RecordingProvider::new());
    let provider = NormalizedProvider::new(recorder.clone());
    let unsafe_id = "call id";
    let normalized = "call_id_42663c778fd19bab";
    let history = vec![
        assistant(&[(unsafe_id, 0), (normalized, 1)]),
        tool_result(unsafe_id),
        tool_result(normalized),
    ];

    let events: Vec<_> = provider
        .stream(invocation(history), CancellationToken::new())
        .collect()
        .await;

    assert_eq!(events.len(), 1);
    let Err(crate::Error::Protocol(message)) = &events[0] else {
        panic!("expected one protocol error");
    };
    assert_eq!(
        message,
        "provider tool call ids collide after normalization"
    );
    assert!(!message.contains(normalized));
    assert_eq!(recorder.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn normal_pairs_reach_the_inner_provider_with_one_wire_value() {
    let recorder = Arc::new(RecordingProvider::new());
    let provider = NormalizedProvider::new(recorder.clone());
    let long = format!("{}tail", "a".repeat(64));
    let history = vec![
        assistant(&[(&long, 0), ("call-short", 1)]),
        tool_result(&long),
        tool_result("call-short"),
    ];

    let events: Vec<_> = provider
        .stream(invocation(history), CancellationToken::new())
        .collect()
        .await;
    assert!(events.is_empty());
    assert_eq!(recorder.calls.load(Ordering::SeqCst), 1);

    let history = recorder.history.lock().unwrap().take().unwrap();
    let ProjectedContent::Assistant { calls, .. } = &history[0].content else {
        panic!("expected assistant message");
    };
    let ProjectedContent::ToolResult(first_result) = &history[1].content else {
        panic!("expected first tool result");
    };
    let ProjectedContent::ToolResult(second_result) = &history[2].content else {
        panic!("expected second tool result");
    };
    assert_ne!(calls[0].call_id, long);
    assert!(provider_safe(&calls[0].call_id));
    assert_eq!(calls[0].call_id, first_result.call_id);
    assert_eq!(calls[1].call_id, "call-short");
    assert_eq!(calls[1].call_id, second_result.call_id);
}
