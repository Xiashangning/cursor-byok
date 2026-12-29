//! Local-loop text turns against the real extracted Node bridge.
//!
//! The provider is a local HTTP SSE server and the Cursor client is a small
//! HTTP/1.1 driver; the Node runtime, serveRun, hosted session, frame protocol,
//! transport, OutputHub, and Calls store are the production implementations.

use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

use axum::{
    body::Body, extract::State, http::header, response::IntoResponse, routing::post, Router,
};
use bytes::Bytes;
use cursor_server::{
    api::cursor,
    cursor::{
        protocol::{
            connect,
            proto::{agent::v1 as pb, aiserver::v1 as ai, localmock::aiserver::v1 as localmock_ai},
        },
        services::knowledge::KnowledgeService,
        transport::TransportRegistry,
    },
    local_loop::{
        bridge::Bridge, inference::InferenceService, LocalLoop, Options as LocalLoopOptions,
    },
    network::NetworkClients,
    plugin::{InstallPluginResponse, PluginRegistry, PluginRuntime},
    provider::ProviderRouter,
    store::Store,
};
use futures_util::StreamExt;
use prost::Message;
use tokio::sync::Notify;

use super::support;

#[path = "native_controls.rs"]
mod native_controls;

const PROMPT_TEXT: &str = "hello local loop";

#[derive(Clone, Copy)]
enum ProviderMode {
    Text,
    Empty,
    Hold,
    Error,
}

struct Harness {
    _directory: tempfile::TempDir,
    model_hash: String,
    plugin_model_id: Option<String>,
    store: Store,
    registry: TransportRegistry,
    address: std::net::SocketAddr,
    requests: Arc<AtomicUsize>,
    release: Arc<Notify>,
    server: tokio::task::JoinHandle<()>,
    provider_server: tokio::task::JoinHandle<()>,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.server.abort();
        self.provider_server.abort();
    }
}

async fn provider_server(
    mode: ProviderMode,
    requests: Arc<AtomicUsize>,
    release: Arc<Notify>,
) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new()
        .route("/v1/chat/completions", post(chat))
        .with_state(ChatState {
            mode,
            requests,
            release,
        });
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (address, server)
}

#[derive(Clone)]
struct ChatState {
    mode: ProviderMode,
    requests: Arc<AtomicUsize>,
    release: Arc<Notify>,
}

async fn chat(State(state): State<ChatState>) -> axum::response::Response {
    state.requests.fetch_add(1, Ordering::SeqCst);
    provider_response(state.mode, state.release).await
}

async fn provider_response(mode: ProviderMode, release: Arc<Notify>) -> axum::response::Response {
    match mode {
        ProviderMode::Text => (
            [(header::CONTENT_TYPE, "text/event-stream")],
            concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\" world\"},\"finish_reason\":\"stop\"}],",
                "\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":7,\"total_tokens\":18}}\n\n",
                "data: [DONE]\n\n",
            )
            .to_owned(),
        )
            .into_response(),
        ProviderMode::Empty => (
            [(header::CONTENT_TYPE, "text/event-stream")],
            concat!(
                "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],",
                "\"usage\":{\"prompt_tokens\":4,\"completion_tokens\":0,\"total_tokens\":4}}\n\n",
                "data: [DONE]\n\n",
            )
            .to_owned(),
        )
            .into_response(),
        ProviderMode::Error => (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            [(header::CONTENT_TYPE, "application/json")],
            "{\"error\":{\"message\":\"provider exploded\"}}".to_owned(),
        )
            .into_response(),
        ProviderMode::Hold => {
            let stream = async_stream::stream! {
                yield Ok::<Bytes, std::io::Error>(Bytes::from_static(
                    b"data: {\"choices\":[{\"delta\":{\"content\":\"first\"}}]}\n\n",
                ));
                release.notified().await;
                yield Ok(Bytes::from_static(
                    b"data: {\"choices\":[{\"delta\":{\"content\":\" second\"},\"finish_reason\":\"stop\"}],\
\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":2,\"total_tokens\":5}}\n\n",
                ));
                yield Ok(Bytes::from_static(b"data: [DONE]\n\n"));
            };
            Body::from_stream(stream).into_response()
        }
    }
}

async fn harness(mode: ProviderMode) -> Harness {
    harness_with_retention(mode, Duration::from_secs(600)).await
}

async fn harness_with_retention(mode: ProviderMode, retention: Duration) -> Harness {
    harness_with_options(mode, retention, false).await
}

async fn harness_with_plugin(mode: ProviderMode) -> Harness {
    harness_with_options(mode, Duration::from_secs(600), true).await
}

async fn install_text_plugin(plugins: &PluginRegistry) -> String {
    let source = tempfile::tempdir().unwrap();
    std::fs::write(
        source.path().join("plugin.json"),
        r#"{"apiVersion":1,"id":"dev.text-provider","name":"Text Provider","version":"1.0.0","icon":"icon.svg","entry":"main.ts"}"#,
    )
    .unwrap();
    std::fs::write(
        source.path().join("icon.svg"),
        "<svg xmlns=\"http://www.w3.org/2000/svg\"/>",
    )
    .unwrap();
    std::fs::write(
        source.path().join("main.ts"),
        include_str!("../../fixtures/commit_provider.ts"),
    )
    .unwrap();
    match plugins.install_plugin(source.path(), false).await.unwrap() {
        InstallPluginResponse::Installed {
            model_sync_error, ..
        } => {
            assert!(
                model_sync_error.is_none(),
                "plugin model sync failed: {model_sync_error:?}"
            )
        }
        other => panic!("expected a new plugin install, got {other:?}"),
    }
    let mut models = plugins.configured_models().await.unwrap();
    assert_eq!(models.len(), 1);
    models.remove(0).id
}

async fn harness_with_options(mode: ProviderMode, retention: Duration, plugin: bool) -> Harness {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("cursor_server=debug")
        .with_test_writer()
        .try_init();
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("local-loop.db").display()
    ))
    .await
    .unwrap();
    let requests = Arc::new(AtomicUsize::new(0));
    let release = Arc::new(Notify::new());
    let (provider_address, provider_server) =
        provider_server(mode, Arc::clone(&requests), Arc::clone(&release)).await;
    let model =
        support::create_model(&store, &support::openai_model_input("byok-model", None)).await;
    let model_hash = model.model_hash.clone();
    let mut input = model.into_input();
    input.base_url = format!("http://{provider_address}/v1/chat/completions");
    input.use_full_url = true;
    let model_hash = support::update_model(&store, &model_hash, &input)
        .await
        .model_hash;

    let data_dir = directory.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let local_loop = LocalLoop::new(LocalLoopOptions::new(
        data_dir,
        cursor_server::local_loop::assets_dir(),
    ));
    let runtime = if plugin {
        super::deno_support::ready_plugin_runtime(
            directory.path(),
            &cursor_server::deno::resolve().unwrap(),
        )
        .await
    } else {
        PluginRuntime::at(directory.path().join("plugins/runtime")).unwrap()
    };
    let plugins = PluginRegistry::at(
        store.clone(),
        runtime,
        "0.1.0".into(),
        directory.path().to_path_buf(),
    )
    .unwrap();
    let plugin_model_id = if plugin {
        Some(install_text_plugin(&plugins).await)
    } else {
        None
    };
    let clients = NetworkClients::new(store.clone());
    let provider = Arc::new(ProviderRouter::new(
        store.clone(),
        plugins.clone(),
        clients.clone(),
        Duration::from_secs(30),
        Duration::from_secs(30),
    ));
    let inference = Arc::new(InferenceService::new(store.clone(), provider.clone()));
    let bridge = Bridge::new(
        local_loop,
        "byok".into(),
        inference,
        cursor_server::local_loop::agent_tools::managed(store.clone()),
    );
    let registry = TransportRegistry::new(store.clone(), Some(plugins), bridge, provider)
        .with_retention(retention);
    let app = cursor::router_with_proxy(
        registry.clone(),
        cursor::proxy::CursorProxy::for_test(clients, "http://127.0.0.1:1".into()),
        KnowledgeService::with_root(directory.path().join("rules")).unwrap(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Harness {
        _directory: directory,
        model_hash: model_hash.clone(),
        plugin_model_id,
        store,
        registry,
        address,
        requests,
        release,
        server,
        provider_server,
    }
}

impl Harness {
    fn client(&self) -> reqwest::Client {
        reqwest::Client::builder().no_proxy().build().unwrap()
    }

    async fn append(&self, request_id: &str, seqno: i64, message: pb::AgentClientMessage) {
        self.append_bytes(request_id, seqno, message.encode_to_vec())
            .await;
    }

    async fn append_bytes(&self, request_id: &str, seqno: i64, data_binary: Vec<u8>) {
        let append = ai::BidiAppendRequest {
            request_id: Some(ai::BidiRequestId {
                request_id: request_id.into(),
            }),
            append_seqno: seqno,
            data: String::new(),
            data_binary,
        };
        let body = connect::encode_message(&append).unwrap();
        let response = self
            .client()
            .post(format!(
                "http://{}/aiserver.v1.BidiService/BidiAppend",
                self.address
            ))
            .header(header::CONTENT_TYPE, "application/connect+proto")
            .body(body)
            .send()
            .await
            .unwrap();
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        assert_eq!(status, reqwest::StatusCode::OK, "append failed: {body}");
    }

    async fn start_turn(&self, request_id: &str) -> reqwest::Response {
        let body = connect::encode_message(&ai::BidiRequestId {
            request_id: request_id.into(),
        })
        .unwrap();
        self.client()
            .post(format!(
                "http://{}/agent.v1.AgentService/RunSSE",
                self.address
            ))
            .header(header::CONTENT_TYPE, "application/connect+proto")
            .body(body)
            .send()
            .await
            .unwrap()
    }
}

fn run_message(model: &str) -> pb::AgentClientMessage {
    run_message_with_blobs(model, Vec::new())
}

fn run_message_with_blobs(model: &str, blobs: Vec<pb::PreFetchedBlob>) -> pb::AgentClientMessage {
    run_message_with_action(model, user_message_action(PROMPT_TEXT, None), blobs)
}

fn user_message_action(
    text: &str,
    reason: Option<pb::SimulatedMsgReason>,
) -> pb::conversation_action::Action {
    pb::conversation_action::Action::UserMessageAction(pb::UserMessageAction {
        user_message: Some(pb::UserMessage {
            text: text.into(),
            message_id: "user-1".into(),
            is_simulated_msg: reason.map(|_| true),
            simulated_msg_reason: reason.map(|value| value as i32),
            ..Default::default()
        }),
        ..Default::default()
    })
}

fn run_message_with_action(
    model: &str,
    action: pb::conversation_action::Action,
    blobs: Vec<pb::PreFetchedBlob>,
) -> pb::AgentClientMessage {
    pb::AgentClientMessage {
        message: Some(pb::agent_client_message::Message::RunRequest(
            pb::AgentRunRequest {
                conversation_id: Some("conversation-local-loop".into()),
                conversation_state: Some(pb::ConversationStateStructure::default()),
                action: Some(pb::ConversationAction {
                    action: Some(action),
                    ..Default::default()
                }),
                requested_model: Some(pb::RequestedModel {
                    model_id: model.into(),
                    ..Default::default()
                }),
                model_details: Some(pb::ModelDetails {
                    model_id: model.into(),
                    ..Default::default()
                }),
                pre_fetched_blobs: blobs,
                ..Default::default()
            },
        )),
    }
}

fn request_context_result(id: u32) -> pb::AgentClientMessage {
    pb::AgentClientMessage {
        message: Some(pb::agent_client_message::Message::ExecClientMessage(
            pb::ExecClientMessage {
                id,
                message: Some(pb::exec_client_message::Message::RequestContextResult(
                    pb::RequestContextResult {
                        result: Some(pb::request_context_result::Result::Success(
                            pb::RequestContextSuccess {
                                request_context: Some(pb::RequestContext {
                                    env: Some(pb::RequestContextEnv {
                                        os_version: "test".into(),
                                        workspace_paths: Vec::new(),
                                        shell: "/bin/sh".into(),
                                        time_zone: "UTC".into(),
                                        project_folder: "/tmp".into(),
                                        ..Default::default()
                                    }),
                                    rules_info_complete: Some(true),
                                    env_info_complete: Some(true),
                                    repository_info_complete: Some(true),
                                    custom_subagents_info_complete: Some(true),
                                    mcp_info_complete: Some(true),
                                    git_repo_info_complete: Some(true),
                                    ..Default::default()
                                }),
                                served_from_disk_cache: None,
                            },
                        )),
                    },
                )),
                ..Default::default()
            },
        )),
    }
}

fn kv_ack(id: u32) -> pb::AgentClientMessage {
    pb::AgentClientMessage {
        message: Some(pb::agent_client_message::Message::KvClientMessage(
            pb::KvClientMessage {
                id,
                message: Some(pb::kv_client_message::Message::SetBlobResult(
                    pb::SetBlobResult { error: None },
                )),
            },
        )),
    }
}

fn kv_blob(id: u32, bytes: Vec<u8>) -> pb::AgentClientMessage {
    pb::AgentClientMessage {
        message: Some(pb::agent_client_message::Message::KvClientMessage(
            pb::KvClientMessage {
                id,
                message: Some(pb::kv_client_message::Message::GetBlobResult(
                    pb::GetBlobResult {
                        blob_data: Some(bytes),
                        error: None,
                    },
                )),
            },
        )),
    }
}

fn cancel_message() -> pb::AgentClientMessage {
    pb::AgentClientMessage {
        message: Some(pb::agent_client_message::Message::ConversationAction(
            pb::ConversationAction {
                action: Some(pb::conversation_action::Action::CancelAction(
                    pb::CancelAction {
                        reason: "user".into(),
                        interrupted_pending_tool_call_resolutions: None,
                    },
                )),
                ..Default::default()
            },
        )),
    }
}

#[derive(Clone, Copy)]
enum TurnAction {
    Cancel,
    Crash,
    Eof,
    ControlError,
}

#[derive(Default)]
struct TurnOutput {
    text: String,
    terminal: Option<serde_json::Value>,
}

async fn drive_turn(harness: &Harness, request_id: &str, action: Option<TurnAction>) -> TurnOutput {
    drive_message(
        harness,
        request_id,
        run_message(&harness.model_hash),
        action,
    )
    .await
}

async fn drive_message(
    harness: &Harness,
    request_id: &str,
    message: pb::AgentClientMessage,
    action: Option<TurnAction>,
) -> TurnOutput {
    drive_message_with_gate(harness, request_id, message, action, None).await
}

struct FirstTextGate {
    ready: tokio::sync::oneshot::Sender<()>,
    cancel: tokio::sync::oneshot::Receiver<bool>,
}

async fn drive_message_with_gate(
    harness: &Harness,
    request_id: &str,
    message: pb::AgentClientMessage,
    action: Option<TurnAction>,
    mut gate: Option<FirstTextGate>,
) -> TurnOutput {
    harness.append(request_id, 0, message).await;
    let response = harness.start_turn(request_id).await;
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let mut stream = response.bytes_stream();
    let mut decoder = connect::FrameDecoder::default();
    let mut seqno = 1i64;
    let mut output = TurnOutput::default();
    let mut acted = false;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.unwrap();
        for (flags, payload) in decoder.push(&chunk).unwrap() {
            if flags & connect::END_STREAM_FLAG != 0 {
                if !payload.is_empty() {
                    output.terminal = Some(serde_json::from_slice(&payload).unwrap_or_default());
                } else {
                    output.terminal = Some(serde_json::json!({}));
                }
                return output;
            }
            let message = pb::AgentServerMessage::decode(payload.as_ref()).unwrap();
            match message.message {
                Some(pb::agent_server_message::Message::InteractionUpdate(update)) => {
                    if let Some(pb::interaction_update::Message::TextDelta(delta)) = update.message
                    {
                        output.text.push_str(&delta.text);
                        if !output.text.is_empty() {
                            if let Some(gate) = gate.take() {
                                gate.ready.send(()).expect("lifecycle coordinator dropped");
                                if gate.cancel.await.expect("lifecycle command dropped") {
                                    harness.append(request_id, seqno, cancel_message()).await;
                                    seqno += 1;
                                }
                            }
                        }
                        if !acted && !output.text.is_empty() {
                            if let Some(action) = action {
                                acted = true;
                                match action {
                                    TurnAction::Cancel => {
                                        harness.append(request_id, seqno, cancel_message()).await;
                                        seqno += 1;
                                    }
                                    TurnAction::Crash => {
                                        let pid = harness
                                            .registry
                                            .bridge()
                                            .pid()
                                            .await
                                            .expect("running node");
                                        unsafe {
                                            libc::kill(pid as i32, libc::SIGKILL);
                                        }
                                    }
                                    TurnAction::Eof => {
                                        harness.registry.bridge().close_input().await.unwrap();
                                    }
                                    TurnAction::ControlError => {
                                        // Unknown protobuf field 15: valid Rust Bidi payload,
                                        // empty AgentClientMessage for the Node dispatcher.
                                        harness
                                            .append_bytes(request_id, seqno, vec![0x78, 0x01])
                                            .await;
                                        seqno += 1;
                                        tokio::time::sleep(Duration::from_millis(150)).await;
                                        harness.release.notify_waiters();
                                    }
                                }
                            }
                        }
                    }
                }
                Some(pb::agent_server_message::Message::ExecServerMessage(exec)) => {
                    if matches!(
                        exec.message,
                        Some(pb::exec_server_message::Message::RequestContextArgs(_))
                    ) {
                        harness
                            .append(request_id, seqno, request_context_result(exec.id))
                            .await;
                        seqno += 1;
                    }
                }
                Some(pb::agent_server_message::Message::KvServerMessage(kv)) => match kv.message {
                    Some(pb::kv_server_message::Message::SetBlobArgs(_)) => {
                        harness.append(request_id, seqno, kv_ack(kv.id)).await;
                        seqno += 1;
                    }
                    Some(pb::kv_server_message::Message::GetBlobArgs(_)) => {
                        let root = serde_json::to_vec(&serde_json::json!({
                            "role": "user",
                            "content": PROMPT_TEXT,
                        }))
                        .unwrap();
                        harness
                            .append(request_id, seqno, kv_blob(kv.id, root))
                            .await;
                        seqno += 1;
                    }
                    None => {}
                },
                _ => {}
            }
        }
    }
    output
}

fn terminal_code(output: &TurnOutput) -> Option<&str> {
    output
        .terminal
        .as_ref()?
        .get("error")?
        .get("code")?
        .as_str()
}

#[tokio::test]
async fn real_node_text_turn_completes_and_records_one_call() {
    let harness = harness(ProviderMode::Text).await;
    let output = drive_turn(&harness, "request-text", None).await;
    assert_eq!(
        output.text, "hello world",
        "terminal: {:?}",
        output.terminal
    );
    assert!(output
        .terminal
        .as_ref()
        .is_some_and(|value| value.get("error").is_none()));
    assert_eq!(harness.requests.load(Ordering::SeqCst), 1);

    let calls = harness.store.llm_calls(10).await.unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].status, "completed");
    assert_eq!(calls[0].conversation_id, "conversation-local-loop");
    assert_eq!(calls[0].provider_call_index, 0);
    assert_eq!(calls[0].invocation_id.len(), 36);
    assert!(calls[0].input_tokens.is_some());
    let route = harness
        .store
        .conversation_route("conversation-local-loop")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(route.route, cursor_server::store::RouteKind::Local);
    assert_eq!(route.model_selection.id(), harness.model_hash);
}

#[tokio::test]
async fn real_node_plugin_text_turn_uses_cursor_builtin_metadata() {
    let harness = harness_with_plugin(ProviderMode::Text).await;
    let model = harness.plugin_model_id.as_deref().unwrap();
    let output = drive_message(&harness, "request-plugin-text", run_message(model), None).await;
    assert_eq!(
        output.text, "feat: missing-diff prompt commit/upstream",
        "terminal: {:?}",
        output.terminal
    );
    assert!(output
        .terminal
        .as_ref()
        .is_some_and(|value| value.get("error").is_none()));
    let calls = harness.store.llm_calls(10).await.unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].status, "completed");
    assert_eq!(calls[0].model_id, "commit/upstream");
}

#[tokio::test]
async fn real_node_non_file_rule_uses_the_cursor_agent_schema() {
    let harness = harness(ProviderMode::Text).await;
    let rule = localmock_ai::KnowledgeBaseAddRequest {
        knowledge: "one".into(),
        title: "Rule body must remain text".into(),
        git_origin: String::new(),
        composer_id: None,
    };
    let response = harness
        .client()
        .post(format!(
            "http://{}/aiserver.v1.AiService/KnowledgeBaseAdd",
            harness.address
        ))
        .header(header::CONTENT_TYPE, "application/proto")
        .body(rule.encode_to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);

    let output = drive_turn(&harness, "request-non-file-rule", None).await;
    assert_eq!(
        output.text, "hello world",
        "terminal: {:?}",
        output.terminal
    );
    assert!(
        output
            .terminal
            .as_ref()
            .is_some_and(|value| value.get("error").is_none()),
        "3.27 must decode non_file_rules as agent.v1.CursorRule: {:?}",
        output.terminal
    );
}

#[tokio::test]
async fn cancel_action_ends_the_turn_cancelled_and_keeps_the_real_prefix() {
    let harness = harness(ProviderMode::Hold).await;
    let output = drive_turn(&harness, "request-cancel", Some(TurnAction::Cancel)).await;
    assert_eq!(output.text, "first");
    assert_eq!(terminal_code(&output), Some("canceled"));
    assert!(output.terminal.as_ref().unwrap()["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .contains("cancelled"));
    let calls = harness.store.llm_calls(10).await.unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].status, "cancelled");
    assert_eq!(harness.requests.load(Ordering::SeqCst), 1);
    harness.release.notify_waiters();
}

#[tokio::test]
async fn provider_error_ends_the_turn_error() {
    let harness = harness(ProviderMode::Error).await;
    let output = drive_turn(&harness, "request-error", None).await;
    assert!(output.text.is_empty());
    assert_eq!(terminal_code(&output), Some("unavailable"));
    let calls = harness.store.llm_calls(10).await.unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].status, "error");
}

#[tokio::test]
async fn generic_control_error_during_a_live_turn_does_not_terminate_it() {
    let harness = harness(ProviderMode::Hold).await;
    let output = drive_turn(
        &harness,
        "request-control-error",
        Some(TurnAction::ControlError),
    )
    .await;
    assert_eq!(output.text, "first second", "{:?}", output.terminal);
    assert!(output
        .terminal
        .as_ref()
        .is_some_and(|value| value.get("error").is_none()));
    assert_eq!(harness.requests.load(Ordering::SeqCst), 1);
    let calls = harness.store.llm_calls(10).await.unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].status, "completed");
}

#[tokio::test]
async fn empty_text_is_a_real_completed_turn() {
    let harness = harness(ProviderMode::Empty).await;
    let output = drive_turn(&harness, "request-empty", None).await;
    assert!(output.text.is_empty());
    assert!(output
        .terminal
        .as_ref()
        .is_some_and(|value| value.get("error").is_none()));
    let calls = harness.store.llm_calls(10).await.unwrap();
    assert_eq!(calls.len(), 2);
    assert!(calls.iter().all(|call| call.status == "completed"));
    assert_ne!(calls[0].invocation_id, calls[1].invocation_id);
    assert!(calls.iter().all(|call| call.invocation_id.len() == 36));
}

async fn poll_slice(harness: &Harness, request_id: &str, start: bool) -> Bytes {
    let body = connect::encode_message(&ai::BidiPollRequest {
        request_id: Some(ai::BidiRequestId {
            request_id: request_id.into(),
        }),
        start_request: Some(start),
    })
    .unwrap();
    let response = harness
        .client()
        .post(format!(
            "http://{}/agent.v1.AgentService/RunPoll",
            harness.address
        ))
        .header(header::CONTENT_TYPE, "application/connect+proto")
        .timeout(Duration::from_secs(10))
        .body(body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    response.bytes().await.unwrap()
}

#[tokio::test]
async fn parallel_build_simulated_append_and_replay_end_without_dispatch() {
    let harness = harness(ProviderMode::Text).await;
    let request_id = "parallel-build-simulated";
    let message = run_message_with_action(
        &harness.model_hash,
        user_message_action(
            "Build this plan",
            Some(pb::SimulatedMsgReason::BuildInParallel),
        ),
        Vec::new(),
    );

    tokio::join!(
        harness.append(request_id, 0, message.clone()),
        harness.append(request_id, 0, message.clone()),
    );
    let body = poll_slice(&harness, request_id, true).await;
    let frames = connect::decode_frames(&body).unwrap();
    let [(0, update), (0, eof), (connect::END_STREAM_FLAG, terminal)] = frames.as_slice() else {
        panic!("expected native turnEnded, Poll EOF and Connect terminal, got {frames:?}");
    };
    let update = ai::BidiPollResponse::decode(update.as_ref()).unwrap();
    let server_message =
        pb::AgentServerMessage::decode(hex::decode(update.data).unwrap().as_slice()).unwrap();
    assert!(matches!(
        server_message.message,
        Some(pb::agent_server_message::Message::InteractionUpdate(
            pb::InteractionUpdate {
                message: Some(pb::interaction_update::Message::TurnEnded(_)),
                ..
            }
        ))
    ));
    assert_eq!(
        ai::BidiPollResponse::decode(eof.as_ref()).unwrap().eof,
        Some(true)
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(terminal).unwrap(),
        serde_json::json!({})
    );

    harness.append(request_id, 0, message).await;
    assert_eq!(poll_slice(&harness, request_id, true).await, body);
    let response = harness.start_turn(request_id).await;
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let body = response.bytes().await.unwrap();
    let frames = connect::decode_frames(&body).unwrap();
    let [(0, update), (connect::END_STREAM_FLAG, terminal)] = frames.as_slice() else {
        panic!("expected native turnEnded and a Connect terminal, got {frames:?}");
    };
    let server_message = pb::AgentServerMessage::decode(update.as_ref()).unwrap();
    assert!(matches!(
        server_message.message,
        Some(pb::agent_server_message::Message::InteractionUpdate(
            pb::InteractionUpdate {
                message: Some(pb::interaction_update::Message::TurnEnded(_)),
                ..
            }
        ))
    ));
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(terminal).unwrap(),
        serde_json::json!({})
    );
    assert_eq!(
        harness.registry.bridge().pid().await,
        None,
        "the simulated Parallel Build append launched the Node bridge"
    );
    assert_eq!(harness.requests.load(Ordering::SeqCst), 0);
    assert!(harness
        .store
        .conversation_route("conversation-local-loop")
        .await
        .unwrap()
        .is_none());

    let plan = run_message_with_action(
        &harness.model_hash,
        pb::conversation_action::Action::ExecutePlanAction(pb::ExecutePlanAction {
            plan_file_content: Some("# Plan\n\nWrite a short hello world message.\n".into()),
            execution_mode: pb::AgentMode::Agent as i32,
            kickoff_message_id: Some("plan-kickoff".into()),
            ..Default::default()
        }),
        Vec::new(),
    );
    let output = tokio::time::timeout(
        Duration::from_secs(10),
        drive_message(&harness, "parallel-build-execute-plan", plan, None),
    )
    .await
    .expect("Build did not finish");
    assert_eq!(output.terminal, Some(serde_json::json!({})));
    assert_eq!(output.text, "hello world");
    assert_eq!(harness.requests.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn ordinary_build_text_is_dispatched() {
    let harness = harness(ProviderMode::Text).await;
    let message = run_message_with_action(
        &harness.model_hash,
        user_message_action("Build this plan", None),
        Vec::new(),
    );
    let output = tokio::time::timeout(
        Duration::from_secs(10),
        drive_message(&harness, "ordinary-build-text", message, None),
    )
    .await
    .expect("Build did not finish");
    assert_eq!(output.terminal, Some(serde_json::json!({})));
    assert_eq!(output.text, "hello world");
    assert_eq!(harness.requests.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn run_poll_replays_the_same_text_and_terminal() {
    let harness = harness(ProviderMode::Text).await;
    let streamed = drive_turn(&harness, "request-poll", None).await;
    assert_eq!(streamed.text, "hello world");
    let body = connect::encode_message(&ai::BidiPollRequest {
        request_id: Some(ai::BidiRequestId {
            request_id: "request-poll".into(),
        }),
        start_request: Some(true),
    })
    .unwrap();
    let response = harness
        .client()
        .post(format!(
            "http://{}/agent.v1.AgentService/RunPoll",
            harness.address
        ))
        .header(header::CONTENT_TYPE, "application/connect+proto")
        .body(body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let mut decoder = connect::FrameDecoder::default();
    let mut text = String::new();
    let mut saw_eof = false;
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        for (flags, payload) in decoder.push(&chunk.unwrap()).unwrap() {
            if flags & connect::END_STREAM_FLAG != 0 {
                continue;
            }
            let response = ai::BidiPollResponse::decode(payload.as_ref()).unwrap();
            if response.eof == Some(true) {
                saw_eof = true;
                continue;
            }
            if response.data.is_empty() {
                continue;
            }
            let message =
                pb::AgentServerMessage::decode(hex::decode(response.data).unwrap().as_slice())
                    .unwrap();
            if let Some(pb::agent_server_message::Message::InteractionUpdate(update)) =
                message.message
            {
                if let Some(pb::interaction_update::Message::TextDelta(delta)) = update.message {
                    text.push_str(&delta.text);
                }
            }
        }
    }
    assert_eq!(text, "hello world");
    assert!(saw_eof);
}

#[tokio::test]
async fn large_prefetched_blob_uses_the_same_real_text_path() {
    use sha2::{Digest, Sha256};
    let harness = harness(ProviderMode::Text).await;
    let payload = vec![7_u8; 1024 * 1024];
    let id = Sha256::digest(&payload).to_vec();
    let output = drive_message(
        &harness,
        "request-large-blob",
        run_message_with_blobs(
            &harness.model_hash,
            vec![pb::PreFetchedBlob { id, value: payload }],
        ),
        None,
    )
    .await;
    assert_eq!(output.text, "hello world", "{:?}", output.terminal);
    assert_eq!(harness.requests.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn invalid_prefetched_hash_fails_without_provider_dispatch() {
    let harness = harness(ProviderMode::Text).await;
    let output = drive_message(
        &harness,
        "request-invalid-blob",
        run_message_with_blobs(
            &harness.model_hash,
            vec![pb::PreFetchedBlob {
                id: vec![0; 32],
                value: vec![1, 2, 3],
            }],
        ),
        None,
    )
    .await;
    assert!(output.text.is_empty());
    assert!(output.terminal.as_ref().unwrap()["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .contains("does not match its bytes"));
    assert_eq!(harness.requests.load(Ordering::SeqCst), 0);
    assert!(harness.store.llm_calls(10).await.unwrap().is_empty());
}

#[tokio::test]
async fn node_crash_fails_the_old_lifecycle_and_a_new_request_starts_cleanly() {
    let harness = harness(ProviderMode::Hold).await;
    let output = drive_turn(&harness, "request-crash", Some(TurnAction::Crash)).await;
    assert_eq!(output.text, "first");
    assert_eq!(terminal_code(&output), Some("unavailable"));
    assert!(output.terminal.as_ref().unwrap()["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .contains("local-loop-unavailable"));
    let calls = harness.store.llm_calls(10).await.unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].status, "interrupted");
    let old_invocation = calls[0].invocation_id.clone();
    let handle = harness
        .registry
        .local("request-crash")
        .await
        .expect("crash terminal route is retained for replay");
    let mut replay = handle.subscribe().expect("terminal replay is available");
    let mut terminals = 0;
    loop {
        match tokio::time::timeout(Duration::from_secs(1), replay.recv()).await {
            Ok(Some(frame)) => {
                if connect::is_end_stream(&frame) {
                    terminals += 1;
                }
            }
            Ok(None) => break,
            Err(_) => panic!("crash replay did not close"),
        }
    }
    assert_eq!(terminals, 1, "process loss publishes exactly one terminal");

    let release_second = async {
        tokio::time::timeout(Duration::from_secs(10), async {
            while harness.requests.load(Ordering::SeqCst) < 2 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        harness.release.notify_waiters();
    };
    let (recovered, ()) = tokio::join!(
        drive_turn(&harness, "request-after-crash", None),
        release_second,
    );
    assert_eq!(recovered.text, "first second");
    assert!(recovered
        .terminal
        .as_ref()
        .is_some_and(|value| value.get("error").is_none()));
    let calls = harness.store.llm_calls(10).await.unwrap();
    assert_eq!(calls.len(), 2);
    assert!(calls.iter().any(|call| call.status == "interrupted"));
    let new_call = calls
        .iter()
        .find(|call| call.status == "completed")
        .unwrap();
    assert_ne!(new_call.invocation_id, old_invocation);
    assert_eq!(harness.requests.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn stdin_eof_cancels_active_work_without_marking_it_successful() {
    let harness = harness(ProviderMode::Hold).await;
    let output = drive_turn(&harness, "request-eof", Some(TurnAction::Eof)).await;
    assert_eq!(output.text, "first");
    assert_eq!(terminal_code(&output), Some("canceled"));
    let exit = tokio::time::timeout(
        Duration::from_secs(10),
        harness.registry.bridge().wait_exit(),
    )
    .await
    .unwrap()
    .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let calls = harness.store.llm_calls(10).await.unwrap();
            if calls.len() == 1 && calls[0].status != "running" {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let calls = harness.store.llm_calls(10).await.unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].status, "cancelled",
        "exit: {exit:?}; calls: {calls:?}"
    );
    harness.release.notify_waiters();
}

#[tokio::test]
async fn duplicate_first_append_is_idempotent_and_dispatches_one_turn() {
    let harness = harness(ProviderMode::Text).await;
    let message = run_message(&harness.model_hash);
    harness
        .append("request-duplicate-first", 0, message.clone())
        .await;
    harness.append("request-duplicate-first", 0, message).await;
    let output = drive_turn(&harness, "request-duplicate-first", None).await;
    assert_eq!(output.text, "hello world", "{:?}", output.terminal);
    assert_eq!(harness.requests.load(Ordering::SeqCst), 1);
    assert_eq!(harness.store.llm_calls(10).await.unwrap().len(), 1);
    harness
        .append(
            "request-duplicate-first",
            0,
            run_message(&harness.model_hash),
        )
        .await;
    assert_eq!(harness.requests.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn maximum_sized_first_append_uses_the_real_text_path() {
    use sha2::{Digest, Sha256};

    const MAX_BIDI_BODY: usize = 64 * 1024 * 1024;
    let harness = harness(ProviderMode::Text).await;
    let mut message = run_message_with_blobs(
        &harness.model_hash,
        vec![pb::PreFetchedBlob {
            id: Vec::new(),
            value: Vec::new(),
        }],
    );
    for _ in 0..4 {
        let current = connect::encode_message(&ai::BidiAppendRequest {
            request_id: Some(ai::BidiRequestId {
                request_id: "request-max-first".into(),
            }),
            append_seqno: 0,
            data: String::new(),
            data_binary: message.encode_to_vec(),
        })
        .unwrap()
        .len();
        let Some(pb::agent_client_message::Message::RunRequest(request)) = &mut message.message
        else {
            unreachable!()
        };
        let blob = &mut request.pre_fetched_blobs[0];
        let next_len = blob.value.len() as i128 + MAX_BIDI_BODY as i128 - current as i128;
        assert!(next_len >= 0, "message size adjustment overshot the target");
        blob.value.resize(usize::try_from(next_len).unwrap(), 9);
        blob.id = Sha256::digest(&blob.value).to_vec();
    }
    let body = connect::encode_message(&ai::BidiAppendRequest {
        request_id: Some(ai::BidiRequestId {
            request_id: "request-max-first".into(),
        }),
        append_seqno: 0,
        data: String::new(),
        data_binary: message.encode_to_vec(),
    })
    .unwrap();
    assert_eq!(body.len(), MAX_BIDI_BODY);
    let response = harness
        .client()
        .post(format!(
            "http://{}/aiserver.v1.BidiService/BidiAppend",
            harness.address
        ))
        .header(header::CONTENT_TYPE, "application/connect+proto")
        .body(body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let output = drive_turn(&harness, "request-max-first", None).await;
    assert_eq!(output.text, "hello world", "{:?}", output.terminal);
    assert_eq!(harness.requests.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn local_terminal_replay_expires_at_the_configured_retention_limit() {
    let harness = harness_with_retention(ProviderMode::Text, Duration::from_millis(25)).await;
    let output = drive_turn(&harness, "request-retained", None).await;
    assert_eq!(output.text, "hello world");
    let handle = harness.registry.local("request-retained").await.unwrap();
    assert!(handle.terminal().is_some());
    let mut replay = handle.subscribe().expect("terminal replay before expiry");
    assert!(replay.recv().await.is_some());

    tokio::time::timeout(Duration::from_secs(2), async {
        while harness.registry.local("request-retained").await.is_some() {
            tokio::task::yield_now().await;
        }
        while handle.terminal().is_some() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}
