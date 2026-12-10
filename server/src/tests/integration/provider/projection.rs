//! Provider projection: ordered assistant parts, replay fields, and
//! byte-preserved wire tool schemas.

use super::support;
use cursor_server::{
    config::{ProviderConfig, ProviderKind},
    cursor::protocol::proto::inference::aiserver::v1 as inference_pb,
    local_loop::protocol_projection::{
        model_request, replay_responses, response_info, StreamAccumulator,
    },
    model::{
        AssistantPart, ContentPart, ModelConfigInput, ModelInvocation, ModelRequest, ModelSpec,
        ModelType, OpenAiPhase, ProjectedContent, ProjectedMessage, PromptSpec,
        ProviderReplayState, ReasoningPart, Role, ToolCallContent, ToolDefinition, ToolSource,
        OPENAI_RESPONSES_ENDPOINT,
    },
    network::NetworkClients,
    plugin::{PluginRegistry, PluginRuntime},
    provider::{
        AnthropicProvider, ModelEvent, OpenAiChatProvider, OpenAiResponsesProvider, Provider,
        ProviderRouter,
    },
    store::Store,
};
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio_util::sync::CancellationToken;

type Captured = (Vec<cursor_server::Result<ModelEvent>>, Value);

fn model_input(kind: ProviderKind, address: std::net::SocketAddr) -> ModelConfigInput {
    let mut input = support::openai_model_input("gpt-5", None);
    input.base_url = format!("http://{address}");
    input.use_full_url = true;
    match kind {
        ProviderKind::OpenAiChat => {
            input.model_id = "gpt-5".into();
            input.openai_endpoint = cursor_server::model::OPENAI_CHAT_ENDPOINT.into();
        }
        ProviderKind::OpenAiResponses => {
            input.model_id = "gpt-5".into();
            input.openai_endpoint = OPENAI_RESPONSES_ENDPOINT.into();
        }
        ProviderKind::Anthropic => {
            input.model_type = ModelType::Anthropic;
            input.model_id = "claude".into();
            input.openai_endpoint = String::new();
            input.anthropic_max_tokens = Some(4096);
        }
    }
    input
}

async fn router_fixture(
    kind: ProviderKind,
    sse: String,
) -> (
    tempfile::TempDir,
    Store,
    ProviderRouter,
    String,
    tokio::task::JoinHandle<()>,
) {
    let (directory, store, router, model, server, _) = router_fixture_with_bodies(kind, sse).await;
    (directory, store, router, model, server)
}

async fn router_fixture_with_bodies(
    kind: ProviderKind,
    sse: String,
) -> (
    tempfile::TempDir,
    Store,
    ProviderRouter,
    String,
    tokio::task::JoinHandle<()>,
    Arc<Mutex<Vec<Value>>>,
) {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("provider.db").display()
    ))
    .await
    .unwrap();
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&bodies);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = axum::Router::new().route(
        "/",
        axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
            let sse = sse.clone();
            let recorded = Arc::clone(&recorded);
            async move {
                recorded.lock().unwrap().push(body);
                ([("content-type", "text/event-stream")], sse)
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let model = store
        .create_model(&model_input(kind, address))
        .await
        .unwrap();
    let model_hash = model.model_hash.clone();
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
        Duration::from_secs(5),
        Duration::from_secs(5),
    );
    (directory, store, router, model_hash, server, bodies)
}

fn router_invocation(model_hash: &str) -> ModelInvocation {
    ModelInvocation {
        call_id: uuid::Uuid::new_v4().to_string(),
        invocation_id: uuid::Uuid::new_v4().to_string(),
        conversation_id: uuid::Uuid::new_v4().to_string(),
        provider_call_index: 0,
        request: ModelRequest {
            model: ModelSpec::new(model_hash),
            prompt: PromptSpec {
                instructions: "instructions".into(),
                tools: Vec::new(),
            },
            history: Vec::new(),
        },
    }
}

async fn collect_router(
    router: &ProviderRouter,
    invocation: ModelInvocation,
) -> Vec<cursor_server::Result<ModelEvent>> {
    tokio::time::timeout(
        Duration::from_secs(5),
        router
            .stream(invocation, CancellationToken::new())
            .collect::<Vec<_>>(),
    )
    .await
    .unwrap()
}

fn replays_from(events: &[cursor_server::Result<ModelEvent>]) -> Vec<ProviderReplayState> {
    let replays = events
        .iter()
        .filter_map(|event| match event {
            Ok(ModelEvent::ProviderReplayState(state)) => Some(state.clone()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(!replays.is_empty(), "router emits a replay state");
    replays
}

struct ReplayProjection {
    frames: Vec<inference_pb::InferenceStreamResponse>,
    response_info: inference_pb::InferenceStreamResponse,
}

fn project_replays(replays: &[ProviderReplayState], text: &str) -> ReplayProjection {
    let mut state = StreamAccumulator::default();
    if !text.is_empty() {
        for event in [
            ModelEvent::TextStart,
            ModelEvent::TextDelta(text.into()),
            ModelEvent::TextEnd,
        ] {
            state.apply_event(&event);
        }
    }
    for replay in replays {
        state.apply_event(&ModelEvent::ProviderReplayState(replay.clone()));
    }
    ReplayProjection {
        frames: replays.iter().flat_map(replay_responses).collect(),
        response_info: response_info(&state, &ModelSpec::new("test")),
    }
}

fn project_events(events: &[ModelEvent]) -> inference_pb::InferenceStreamResponse {
    let mut state = StreamAccumulator::default();
    for event in events {
        state.apply_event(event);
    }
    response_info(&state, &ModelSpec::new("test"))
}

async fn capture(
    kind: ProviderKind,
    events: Vec<Value>,
    history: Vec<ProjectedMessage>,
    model: ModelSpec,
    tools: Vec<ToolDefinition>,
) -> Captured {
    let sse = events
        .iter()
        .map(|value| format!("data: {value}\n\n"))
        .collect::<String>();
    let captured = Arc::new(Mutex::new(Value::Null));
    let output = Arc::clone(&captured);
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
        kind,
        request_url: format!("http://{address}/model"),
        api_key: "sk-test".into(),
        custom_headers: Default::default(),
        max_output_tokens: Some(4096),
    };
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let provider: Box<dyn Provider> = match config.kind.clone() {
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
                instructions: "instructions".into(),
                tools,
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
    .await
    .unwrap();
    server.abort();
    let _ = server.await;
    let body = captured.lock().unwrap().clone();
    (events, body)
}

fn terminal(kind: ProviderKind, saw_tool: bool) -> Vec<Value> {
    match kind {
        ProviderKind::OpenAiChat => vec![json!({
            "choices":[{"delta":{},"finish_reason": if saw_tool {"tool_calls"} else {"stop"}}]
        })],
        ProviderKind::OpenAiResponses => vec![json!({"type":"response.completed","response":{}})],
        ProviderKind::Anthropic => vec![
            json!({"type":"message_delta","delta":{"stop_reason": if saw_tool {"tool_use"} else {"end_turn"}}}),
            json!({"type":"message_stop"}),
        ],
    }
}

#[tokio::test]
async fn real_router_wrapped_anthropic_replay_reaches_response_info() {
    let sse = concat!(
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg-1\",\"model\":\"claude\",\"usage\":{\"input_tokens\":10,\"output_tokens\":0}}}\n\n",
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
    )
    .to_owned();
    let (_directory, _store, router, model_hash, server) =
        router_fixture(ProviderKind::Anthropic, sse).await;
    let events = collect_router(&router, router_invocation(&model_hash)).await;
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    let replays = replays_from(&events);
    assert!(
        replays
            .iter()
            .all(|replay| replay.value.get("route").is_some()
                && replay.value.get("payload").is_some()),
        "ProviderRouter must wrap replay persistence state"
    );
    let projection = project_replays(&replays, "answer");
    assert_eq!(projection.frames.len(), 3);
    let Some(inference_pb::inference_stream_response::Response::ResponseInfo(info)) =
        projection.response_info.response
    else {
        panic!("response info");
    };
    assert_eq!(info.messages[0].reasoning_parts.len(), 3);
    assert_eq!(
        info.messages[0].reasoning_parts[1].signature.as_deref(),
        Some("sigB")
    );
    assert!(info.messages[0].reasoning_parts[2].is_redacted);
    assert!(info.messages[0].anthropic_native_content.is_some());
    server.abort();
}

#[tokio::test]
async fn real_router_events_preserve_interleaved_assistant_order() {
    let sse = concat!(
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg-2\",\"model\":\"claude\"}}\n\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"A\",\"signature\":\"sigA\"}}\n\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"answer\"}}\n\n",
        "data: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
        "data: {\"type\":\"content_block_start\",\"index\":2,\"content_block\":{\"type\":\"tool_use\",\"id\":\"call-1\",\"name\":\"Read\",\"input\":{\"path\":\"a.rs\"}}}\n\n",
        "data: {\"type\":\"content_block_stop\",\"index\":2}\n\n",
        "data: {\"type\":\"content_block_start\",\"index\":3,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"B\",\"signature\":\"sigB\"}}\n\n",
        "data: {\"type\":\"content_block_stop\",\"index\":3}\n\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"}}\n\n",
        "data: {\"type\":\"message_stop\"}\n\n",
    )
    .to_owned();
    let (_directory, _store, router, model_hash, server) =
        router_fixture(ProviderKind::Anthropic, sse).await;
    let events = collect_router(&router, router_invocation(&model_hash)).await;
    let ok_events = events
        .iter()
        .filter_map(|event| event.as_ref().ok().cloned())
        .collect::<Vec<_>>();
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    let response = project_events(&ok_events);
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
    server.abort();
}

#[tokio::test]
async fn real_router_wrapped_responses_reasoning_reaches_response_info() {
    let sse = concat!(
        "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp-1\",\"model\":\"gpt-5\",\"created_at\":123}}\n\n",
        "data: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"delta\":\"answer\"}\n\n",
        "data: {\"type\":\"response.output_text.done\",\"output_index\":0,\"text\":\"answer\"}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp-1\",\"model\":\"gpt-5\",\"created_at\":123,\"usage\":{\"input_tokens\":10,\"output_tokens\":5,\"total_tokens\":15},\"output\":[{\"type\":\"reasoning\",\"id\":\"rs-1\",\"encrypted_content\":\"enc\",\"summary\":[]},{\"type\":\"message\",\"role\":\"assistant\",\"phase\":\"commentary\",\"content\":\"answer\"}]}}\n\n",
    )
    .to_owned();
    let (_directory, _store, router, model_hash, server) =
        router_fixture(ProviderKind::OpenAiResponses, sse).await;
    let events = collect_router(&router, router_invocation(&model_hash)).await;
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    let replays = replays_from(&events);
    assert!(replays
        .iter()
        .all(|replay| replay.value.get("route").is_some()));
    let projection = project_replays(&replays, "answer");
    let Some(inference_pb::inference_stream_response::Response::ResponseInfo(info)) =
        projection.response_info.response
    else {
        panic!("response info");
    };
    assert_eq!(info.messages[0].content.as_deref(), Some("answer"));
    assert_eq!(info.messages[0].reasoning_parts.len(), 1);
    assert!(info.messages[0].reasoning_parts[0].is_redacted);
    assert_eq!(
        info.messages[0].openai_phase.as_deref(),
        Some("commentary"),
        "the Responses message item is the real phase source"
    );
    assert!(info.messages[0].openai_phase_null.is_none());
    server.abort();
}

#[tokio::test]
async fn real_router_restores_replay_only_on_the_same_route() {
    let sse = "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp-route\",\"output\":[{\"type\":\"message\",\"role\":\"assistant\",\"phase\":\"commentary\",\"content\":\"route-private\"}]}}\n\n".to_owned();
    let (_directory, store, router, model_hash, server, bodies) =
        router_fixture_with_bodies(ProviderKind::OpenAiResponses, sse).await;
    let first = collect_router(&router, router_invocation(&model_hash)).await;
    let replays = replays_from(&first);
    let mut state = StreamAccumulator::default();
    for replay in replays {
        state.apply_event(&ModelEvent::ProviderReplayState(replay));
    }
    let response = response_info(&state, &ModelSpec::new(&model_hash));
    let Some(inference_pb::inference_stream_response::Response::ResponseInfo(info)) =
        response.response
    else {
        panic!("response info")
    };
    let message = info.messages[0].clone();
    let request = inference_pb::InferenceStreamRequest {
        messages: vec![
            inference_pb::InferenceCoreMessage {
                role: inference_pb::InferenceMessageRole::Assistant as i32,
                reasoning_parts: message.reasoning_parts,
                openai_phase: message.openai_phase,
                openai_phase_null: message.openai_phase_null,
                ..Default::default()
            },
            inference_pb::InferenceCoreMessage {
                role: inference_pb::InferenceMessageRole::User as i32,
                content: Some(inference_pb::inference_core_message::Content::Text(
                    "next".into(),
                )),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let mapped = model_request(&request, &ModelSpec::new(&model_hash)).unwrap();

    let mut same = router_invocation(&model_hash);
    same.request.history = mapped.history.clone();
    assert!(collect_router(&router, same)
        .await
        .iter()
        .all(Result::is_ok));
    let same_input = bodies.lock().unwrap()[1]["input"].clone();
    assert!(same_input
        .as_array()
        .unwrap()
        .iter()
        .any(|item| { item["role"] == "assistant" && item["content"] == "route-private" }));

    let mut other_input = store
        .model(&model_hash)
        .await
        .unwrap()
        .unwrap()
        .into_input();
    other_input.model_id = "other-model".into();
    other_input.display_name = "Other model".into();
    let other = store.create_model(&other_input).await.unwrap();
    let mut cross = router_invocation(&other.model_hash);
    cross.request.history = mapped.history;
    assert!(collect_router(&router, cross)
        .await
        .iter()
        .all(Result::is_ok));

    let bodies = bodies.lock().unwrap();
    let cross_input = bodies[2]["input"].as_array().unwrap();
    assert_eq!(cross_input.len(), 1, "{cross_input:?}");
    assert_eq!(cross_input[0]["role"], "user");
    server.abort();
}

#[tokio::test]
async fn runtime_bucketed_responses_message_keeps_the_encrypted_reasoning_item() {
    // The runtime's `assistantContentToProto` omits `assistant_part_order` for
    // bucketed content such as [Reasoning, Text], so the next request carries
    // only `reasoning_parts` and the joined text. This is that exact shape.
    let encrypted = json!({
        "type": "reasoning",
        "id": "rs-1",
        "summary": [],
        "content": [],
        "encrypted_content": "enc",
    })
    .to_string();
    let request = inference_pb::InferenceStreamRequest {
        messages: vec![
            inference_pb::InferenceCoreMessage {
                role: inference_pb::InferenceMessageRole::User as i32,
                content: Some(inference_pb::inference_core_message::Content::Text(
                    "next".into(),
                )),
                ..Default::default()
            },
            inference_pb::InferenceCoreMessage {
                role: inference_pb::InferenceMessageRole::Assistant as i32,
                content: Some(inference_pb::inference_core_message::Content::Text(
                    "answer".into(),
                )),
                reasoning_parts: vec![
                    inference_pb::InferenceReasoningPart {
                        text: "summary only".into(),
                        ..Default::default()
                    },
                    inference_pb::InferenceReasoningPart {
                        is_redacted: true,
                        redacted_data: Some(encrypted),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let mapped = model_request(&request, &ModelSpec::new("gpt-5")).unwrap();
    let ProjectedContent::Assistant {
        parts, reasoning, ..
    } = &mapped.history[1].content
    else {
        panic!("assistant message");
    };
    assert!(
        parts.is_empty(),
        "bucketed runtime content omits assistant_part_order"
    );
    assert_eq!(reasoning.len(), 2);

    let (events, body) = capture(
        ProviderKind::OpenAiResponses,
        terminal(ProviderKind::OpenAiResponses, false),
        mapped.history,
        ModelSpec::new("gpt-5"),
        Vec::new(),
    )
    .await;
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(body["input"][0]["type"], "message");
    assert_eq!(body["input"][0]["role"], "user");
    assert_eq!(body["input"][1]["type"], "reasoning");
    assert_eq!(body["input"][1]["encrypted_content"], "enc");
    assert_eq!(body["input"][2]["type"], "message");
    assert_eq!(body["input"][2]["role"], "assistant");
    assert_eq!(body["input"][2]["content"], "answer");
    assert_eq!(
        body["input"].as_array().unwrap().len(),
        3,
        "a plain thinking part without an opaque item is not invented"
    );
}

#[tokio::test]
async fn two_real_router_streams_and_one_cancel_keep_calls_isolated() {
    #[derive(Clone)]
    struct Gate {
        requests: Arc<AtomicUsize>,
        release: Arc<tokio::sync::Barrier>,
    }
    async fn handler(
        axum::extract::State(gate): axum::extract::State<Gate>,
        axum::Json(body): axum::Json<Value>,
    ) -> ([(&'static str, &'static str); 1], String) {
        gate.requests.fetch_add(1, Ordering::SeqCst);
        gate.release.wait().await;
        let text = if body.get("prompt_cache_key").and_then(Value::as_str) == Some("conv-first") {
            "first"
        } else {
            "second"
        };
        (
            [("content-type", "text/event-stream")],
            format!(
                "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{text}\"}},\"finish_reason\":\"stop\"}}]}}\n\ndata: [DONE]\n\n"
            ),
        )
    }
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("concurrent.db").display()
    ))
    .await
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let gate = Gate {
        requests: Arc::new(AtomicUsize::new(0)),
        release: Arc::new(tokio::sync::Barrier::new(3)),
    };
    let app = axum::Router::new()
        .route("/", axum::routing::post(handler))
        .with_state(gate.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let model = store
        .create_model(&model_input(ProviderKind::OpenAiChat, address))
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
    let router = Arc::new(ProviderRouter::new(
        store.clone(),
        plugins,
        NetworkClients::new(store.clone()),
        Duration::from_secs(5),
        Duration::from_secs(5),
    ));
    let mut first = router_invocation(&model.model_hash);
    first.conversation_id = "conv-first".into();
    let mut second = router_invocation(&model.model_hash);
    second.conversation_id = "conv-second".into();
    let first_invocation = first.invocation_id.clone();
    let second_invocation = second.invocation_id.clone();
    let first_cancel = CancellationToken::new();
    let second_cancel = CancellationToken::new();
    let first_stream = Arc::clone(&router).stream(first, first_cancel.clone());
    let second_stream = Arc::clone(&router).stream(second, second_cancel.clone());
    let first_task = tokio::spawn(async move {
        let mut text = String::new();
        let mut stream = first_stream;
        while let Some(event) = stream.next().await {
            if let Ok(ModelEvent::TextDelta(delta)) = event {
                text.push_str(&delta);
            }
        }
        text
    });
    let second_task = tokio::spawn(async move {
        let mut text = String::new();
        let mut stream = second_stream;
        while let Some(event) = stream.next().await {
            if let Ok(ModelEvent::TextDelta(delta)) = event {
                text.push_str(&delta);
            }
        }
        text
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while gate.requests.load(Ordering::SeqCst) < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    first_cancel.cancel();
    gate.release.wait().await;
    let first_text = first_task.await.unwrap();
    let second_text = second_task.await.unwrap();
    assert_ne!(first_text, "second");
    assert_eq!(second_text, "second");
    let calls = store.llm_calls(10).await.unwrap();
    assert_eq!(calls.len(), 2);
    let mut ids = calls
        .iter()
        .map(|call| call.invocation_id.clone())
        .collect::<Vec<_>>();
    ids.sort();
    let mut expected = vec![first_invocation, second_invocation];
    expected.sort();
    assert_eq!(ids, expected);
    assert!(calls.iter().any(|call| call.status == "cancelled"));
    assert!(calls.iter().any(|call| call.status == "completed"));
    server.abort();
}

async fn outbound(
    kind: ProviderKind,
    history: Vec<ProjectedMessage>,
    tools: Vec<ToolDefinition>,
) -> Value {
    let model = if matches!(kind, ProviderKind::Anthropic) {
        "claude"
    } else {
        "gpt-5"
    };
    let (events, body) = capture(
        kind.clone(),
        terminal(kind, false),
        history,
        ModelSpec::new(model),
        tools,
    )
    .await;
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    body
}

#[tokio::test]
async fn chat_preserves_tool_schemas_and_appends_the_next_turn() {
    let tools: Vec<_> = [
        ("Shell", "Run a command", json!({"type":"object", "properties":{"command":{"type":"string"},"sandbox":{"type":"boolean"}}, "additionalProperties":false})),
        ("Read", "Read a file", json!({"type":"object", "properties":{"path":{"type":"string"}}, "required":["path"]})),
    ].into_iter().map(|(name, description, parameters)| ToolDefinition {
        name: name.into(), description: description.into(), parameters, source: ToolSource::DynamicMcp,
    }).collect();
    let text = |role, text: &str| ProjectedMessage {
        message_id: text.into(),
        role,
        content: ProjectedContent::Parts(vec![ContentPart::Text { text: text.into() }]),
    };
    let mut history = vec![text(Role::User, "hello")];
    let chat = |history| outbound(ProviderKind::OpenAiChat, history, tools.clone());
    let first = chat(history.clone()).await;
    assert_eq!(first, chat(history.clone()).await);
    let sent = first["tools"].as_array().unwrap();
    assert_eq!(sent.len(), 2);
    for (sent, tool) in sent.iter().zip(&tools) {
        assert_eq!(
            sent,
            &json!({"type":"function", "function": {
                "name":tool.name, "description":tool.description, "parameters":tool.parameters
            }})
        );
    }
    assert_eq!(
        first["messages"],
        json!([
            {"role":"system","content":"instructions"}, {"role":"user","content":"hello"}
        ])
    );
    history.extend([text(Role::Assistant, "answer"), text(Role::User, "next")]);
    let next = chat(history).await;
    let suffix = next["messages"]
        .as_array()
        .unwrap()
        .strip_prefix(first["messages"].as_array().unwrap().as_slice())
        .expect("first turn remains an exact prefix");
    assert_eq!(
        suffix,
        [
            json!({"role":"assistant","content":"answer"}),
            json!({"role":"user","content":"next"})
        ]
    );
    assert_eq!(next["tools"], first["tools"]);
}

#[tokio::test]
async fn assistant_history_preserves_chat_raw_arguments_and_anthropic_blocks() {
    let raw = r#"{ "path" : "a.rs" }"#;
    let call = ToolCallContent {
        index: 0,
        call_id: "call-1".into(),
        name: "Read".into(),
        arguments: json!({"path":"a.rs"}),
        raw_arguments: Some(raw.into()),
    };
    let reasoning = ReasoningPart {
        text: "plan".into(),
        signature: Some("sig".into()),
        ..Default::default()
    };
    let assistant = |native| ProjectedMessage {
        message_id: "assistant".into(),
        role: Role::Assistant,
        content: ProjectedContent::Assistant {
            parts: vec![
                AssistantPart::Text {
                    text: "answer".into(),
                },
                AssistantPart::Reasoning(reasoning.clone()),
                AssistantPart::ToolCall(call.clone()),
            ],
            text: "answer".into(),
            thinking: "plan".into(),
            calls: vec![call.clone()],
            reasoning: vec![reasoning.clone()],
            anthropic_native_content: native,
            openai_phase: OpenAiPhase::Unset,
            replay_state: None,
            provider_message_id: None,
            lineage_tag: None,
        },
    };
    let chat = outbound(ProviderKind::OpenAiChat, vec![assistant(None)], vec![]).await;
    assert_eq!(
        chat["messages"][1],
        json!({"role":"assistant", "content":"answer", "reasoning_content":"plan", "tool_calls":[{"id":"call-1","type":"function","function":{"name":"Read","arguments":raw}}]})
    );
    let native = json!([{"type":"thinking","thinking":"native plan","signature":"native sig"},{"type":"text","text":"native answer"}]);
    let fallback = json!([{"type":"text","text":"answer"},{"type":"thinking","thinking":"plan","signature":"sig"},{"type":"tool_use","id":"call-1","name":"Read","input":{"path":"a.rs"}}]);
    for (input, expected) in [(Some(native.to_string()), native), (None, fallback)] {
        let body = outbound(ProviderKind::Anthropic, vec![assistant(input)], vec![]).await;
        assert_eq!(
            body["messages"],
            json!([{"role":"assistant", "content":expected}])
        );
    }
}

#[tokio::test]
async fn response_metadata_is_emitted_once_from_a_real_stream() {
    let (events, _) = capture(
        ProviderKind::OpenAiChat,
        vec![
            json!({
                "id": "resp-1",
                "model": "gpt-5",
                "created": 123,
                "choices": [{"delta": {"content": "hello"}}]
            }),
            json!({
                "id": "resp-1",
                "model": "gpt-5",
                "created": 123,
                "choices": [{"delta": {}, "finish_reason": "stop"}]
            }),
        ],
        Vec::new(),
        ModelSpec::new("gpt-5"),
        Vec::new(),
    )
    .await;
    let metadata = events
        .iter()
        .filter_map(|event| match event {
            Ok(ModelEvent::ResponseMetadata {
                id,
                model,
                created_at,
            }) => Some((id.as_str(), model.as_str(), *created_at)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(metadata, vec![("resp-1", "gpt-5", 123)]);
    assert!(events.iter().all(Result::is_ok), "{events:?}");
}
