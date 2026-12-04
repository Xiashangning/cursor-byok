//! Durable storage through the real Node bridge.
//!
//! The provider is a local HTTP SSE server; Node, serveRun, the hosted
//! session, AgentHostStorage, the frame protocol, Rust transport, Calls store
//! and lifecycle supervision are the production implementations.

use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use axum::{extract::State, http::header, response::IntoResponse, routing::post, Router};
use bytes::Bytes;
use cursor_server::{
    local_loop::{
        agent_tools, bridge::Bridge, inference::InferenceService, metadata, LocalLoop,
        Options as LocalLoopOptions, StartTurn,
    },
    model::ModelConfig,
    network::NetworkClients,
    plugin::{PluginRegistry, PluginRuntime},
    provider::ProviderRouter,
    store::Store,
};
use prost::Message;
use serde_json::{json, Value};
use tokio::sync::Notify;

use super::support;

const PROMPT_TEXT: &str = "hello durable storage";
const ASSISTANT_TEXT: &str = "hello world";

#[derive(Clone, Copy)]
enum ProviderMode {
    Text,
    Hold,
}

struct Harness {
    _directory: tempfile::TempDir,
    data_dir: std::path::PathBuf,
    model: ModelConfig,
    store: Store,
    bridge: Bridge,
    requests: Arc<AtomicUsize>,
    bodies: Arc<Mutex<Vec<Value>>>,
    release: Arc<Notify>,
    provider_server: tokio::task::JoinHandle<()>,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.provider_server.abort();
    }
}

#[derive(Clone)]
struct ChatState {
    mode: ProviderMode,
    requests: Arc<AtomicUsize>,
    bodies: Arc<Mutex<Vec<Value>>>,
    release: Arc<Notify>,
}

async fn provider_server(
    mode: ProviderMode,
    requests: Arc<AtomicUsize>,
    bodies: Arc<Mutex<Vec<Value>>>,
    release: Arc<Notify>,
) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new()
        .route("/v1/chat/completions", post(chat))
        .with_state(ChatState {
            mode,
            requests,
            bodies,
            release,
        });
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (address, server)
}

async fn chat(State(state): State<ChatState>, body: String) -> axum::response::Response {
    state.requests.fetch_add(1, Ordering::SeqCst);
    if let Ok(value) = serde_json::from_str::<Value>(&body) {
        state.bodies.lock().unwrap().push(value);
    }
    match state.mode {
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
        ProviderMode::Hold => {
            let release = Arc::clone(&state.release);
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
            axum::body::Body::from_stream(stream).into_response()
        }
    }
}

async fn harness(mode: ProviderMode) -> Harness {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("local-loop.db").display()
    ))
    .await
    .unwrap();
    let requests = Arc::new(AtomicUsize::new(0));
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let release = Arc::new(Notify::new());
    let (provider_address, provider_server) = provider_server(
        mode,
        Arc::clone(&requests),
        Arc::clone(&bodies),
        Arc::clone(&release),
    )
    .await;
    let model = store
        .create_model(&support::openai_model_input("byok-model", None))
        .await
        .unwrap();
    let mut input = model.clone().into_input();
    input.base_url = format!("http://{provider_address}/v1/chat/completions");
    input.use_full_url = true;
    let model = store.update_model(&model.model_hash, &input).await.unwrap();
    let data_dir = directory.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let bridge = bridge_for(&store, &data_dir, directory.path()).await;
    Harness {
        _directory: directory,
        data_dir,
        model,
        store,
        bridge,
        requests,
        bodies,
        release,
        provider_server,
    }
}

async fn bridge_for(store: &Store, data_dir: &std::path::Path, root: &std::path::Path) -> Bridge {
    let local_loop = LocalLoop::new(LocalLoopOptions::new(
        data_dir,
        cursor_server::local_loop::assets_dir(),
    ));
    let runtime = PluginRuntime::at(root.join("plugins/runtime")).unwrap();
    let plugins =
        PluginRegistry::at(store.clone(), runtime, "0.1.0".into(), root.to_path_buf()).unwrap();
    let clients = NetworkClients::new(store.clone());
    let provider = Arc::new(ProviderRouter::new(
        store.clone(),
        plugins,
        clients,
        Duration::from_secs(30),
        Duration::from_secs(30),
    ));
    let inference = Arc::new(InferenceService::new(store.clone(), provider));
    Bridge::new(
        local_loop,
        "byok".into(),
        inference,
        agent_tools::built_in(),
    )
}

impl Harness {
    async fn restart(&mut self) {
        self.bridge.shutdown().await.unwrap();
        self.bridge = bridge_for(&self.store, &self.data_dir, self._directory.path()).await;
    }

    fn selection(&self) -> cursor_server::model::ModelSelection {
        cursor_server::model::ModelSelection::Local {
            id: self.model.model_hash.clone(),
            parameters: Default::default(),
        }
    }

    fn fingerprint(&self) -> String {
        metadata::ResolvedModel::new(self.selection(), Some(&self.model)).fingerprint
    }

    fn run_message(&self) -> Vec<u8> {
        let message = cursor_server::cursor::protocol::proto::agent::v1::AgentClientMessage {
            message: Some(
                cursor_server::cursor::protocol::proto::agent::v1::agent_client_message::Message::RunRequest(
                    cursor_server::cursor::protocol::proto::agent::v1::AgentRunRequest {
                        conversation_id: Some("conversation-storage".into()),
                        conversation_state: Some(
                            cursor_server::cursor::protocol::proto::agent::v1::ConversationStateStructure {
                                mode: Some(
                                    cursor_server::cursor::protocol::proto::agent::v1::AgentMode::Agent as i32,
                                ),
                                ..Default::default()
                            },
                        ),
                        action: Some(
                            cursor_server::cursor::protocol::proto::agent::v1::ConversationAction {
                                action: Some(
                                    cursor_server::cursor::protocol::proto::agent::v1::conversation_action::Action::UserMessageAction(
                                        cursor_server::cursor::protocol::proto::agent::v1::UserMessageAction {
                                            user_message: Some(
                                                cursor_server::cursor::protocol::proto::agent::v1::UserMessage {
                                                    text: PROMPT_TEXT.into(),
                                                    message_id: "user-1".into(),
                                                    ..Default::default()
                                                },
                                            ),
                                            ..Default::default()
                                        },
                                    ),
                                ),
                                ..Default::default()
                            },
                        ),
                        requested_model: Some(
                            cursor_server::cursor::protocol::proto::agent::v1::RequestedModel {
                                model_id: self.model.model_hash.clone(),
                                ..Default::default()
                            },
                        ),
                        model_details: Some(
                            cursor_server::cursor::protocol::proto::agent::v1::ModelDetails {
                                model_id: self.model.model_hash.clone(),
                                ..Default::default()
                            },
                        ),
                        ..Default::default()
                    },
                ),
            ),
        };
        message.encode_to_vec()
    }

    async fn start_turn(
        &self,
        request_id: &str,
    ) -> cursor_server::Result<cursor_server::local_loop::LocalTurn> {
        self.bridge
            .start_turn(StartTurn {
                request_id: request_id.into(),
                session_id: "conversation-storage".into(),
                turn_id: format!("turn-{request_id}"),
                raw_request: self.run_message(),
                model_selection: serde_json::to_value(self.selection()).unwrap(),
                model_config_fingerprint: self.fingerprint(),
                conversation_identity: json!({
                    "subagent_kind": null,
                    "parent_conversation_id": null,
                    "parent_tool_call_id": null,
                }),
                workspace_override: Value::Null,
                switch_revision: None,
            })
            .await
    }

    async fn run_turn(&self, request_id: &str) -> (String, Option<Value>) {
        let turn = self.start_turn(request_id).await.unwrap();
        let mut text = String::new();
        let mut terminal = None;
        while let Some(frame) = turn.next().await {
            match frame.kind() {
                cursor_server::local_loop::FrameType::ServerMessage => {
                    let message = cursor_server::cursor::protocol::proto::agent::v1::AgentServerMessage::decode(
                        frame.binary().unwrap_or_default(),
                    )
                    .unwrap();
                    match message.message {
                        Some(cursor_server::cursor::protocol::proto::agent::v1::agent_server_message::Message::InteractionUpdate(update)) => {
                            if let Some(cursor_server::cursor::protocol::proto::agent::v1::interaction_update::Message::TextDelta(delta)) = update.message {
                                text.push_str(&delta.text);
                            }
                        }
                        Some(cursor_server::cursor::protocol::proto::agent::v1::agent_server_message::Message::ExecServerMessage(exec)) => {
                            if matches!(
                                exec.message,
                                Some(cursor_server::cursor::protocol::proto::agent::v1::exec_server_message::Message::RequestContextArgs(_))
                            ) {
                                let response = cursor_server::cursor::protocol::proto::agent::v1::AgentClientMessage {
                                    message: Some(
                                        cursor_server::cursor::protocol::proto::agent::v1::agent_client_message::Message::ExecClientMessage(
                                            cursor_server::cursor::protocol::proto::agent::v1::ExecClientMessage {
                                                id: exec.id,
                                                message: Some(
                                                    cursor_server::cursor::protocol::proto::agent::v1::exec_client_message::Message::RequestContextResult(
                                                        cursor_server::cursor::protocol::proto::agent::v1::RequestContextResult {
                                                            result: Some(
                                                                cursor_server::cursor::protocol::proto::agent::v1::request_context_result::Result::Success(
                                                                    cursor_server::cursor::protocol::proto::agent::v1::RequestContextSuccess {
                                                                        request_context: Some(
                                                                            cursor_server::cursor::protocol::proto::agent::v1::RequestContext {
                                                                                env: Some(
                                                                                    cursor_server::cursor::protocol::proto::agent::v1::RequestContextEnv {
                                                                                        os_version: "test".into(),
                                                                                        workspace_paths: Vec::new(),
                                                                                        shell: "/bin/sh".into(),
                                                                                        time_zone: "UTC".into(),
                                                                                        project_folder: "/tmp".into(),
                                                                                        ..Default::default()
                                                                                    },
                                                                                ),
                                                                                rules_info_complete: Some(true),
                                                                                env_info_complete: Some(true),
                                                                                repository_info_complete: Some(true),
                                                                                custom_subagents_info_complete: Some(true),
                                                                                mcp_info_complete: Some(true),
                                                                                git_repo_info_complete: Some(true),
                                                                                ..Default::default()
                                                                            },
                                                                        ),
                                                                        served_from_disk_cache: None,
                                                                    },
                                                                ),
                                                            ),
                                                        },
                                                    ),
                                                ),
                                                ..Default::default()
                                            },
                                        ),
                                    ),
                                };
                                turn.send_client_message(response.encode_to_vec()).await.unwrap();
                            }
                        }
                        Some(cursor_server::cursor::protocol::proto::agent::v1::agent_server_message::Message::KvServerMessage(kv)) => {
                            let response = match kv.message {
                                Some(cursor_server::cursor::protocol::proto::agent::v1::kv_server_message::Message::SetBlobArgs(_)) => {
                                    cursor_server::cursor::protocol::proto::agent::v1::AgentClientMessage {
                                        message: Some(
                                            cursor_server::cursor::protocol::proto::agent::v1::agent_client_message::Message::KvClientMessage(
                                                cursor_server::cursor::protocol::proto::agent::v1::KvClientMessage {
                                                    id: kv.id,
                                                    message: Some(
                                                        cursor_server::cursor::protocol::proto::agent::v1::kv_client_message::Message::SetBlobResult(
                                                            cursor_server::cursor::protocol::proto::agent::v1::SetBlobResult { error: None },
                                                        ),
                                                    ),
                                                },
                                            ),
                                        ),
                                    }
                                }
                                Some(cursor_server::cursor::protocol::proto::agent::v1::kv_server_message::Message::GetBlobArgs(_)) => {
                                    let root = serde_json::to_vec(&json!({"role": "user", "content": PROMPT_TEXT})).unwrap();
                                    cursor_server::cursor::protocol::proto::agent::v1::AgentClientMessage {
                                        message: Some(
                                            cursor_server::cursor::protocol::proto::agent::v1::agent_client_message::Message::KvClientMessage(
                                                cursor_server::cursor::protocol::proto::agent::v1::KvClientMessage {
                                                    id: kv.id,
                                                    message: Some(
                                                        cursor_server::cursor::protocol::proto::agent::v1::kv_client_message::Message::GetBlobResult(
                                                            cursor_server::cursor::protocol::proto::agent::v1::GetBlobResult {
                                                                blob_data: Some(root),
                                                                error: None,
                                                            },
                                                        ),
                                                    ),
                                                },
                                            ),
                                        ),
                                    }
                                }
                                None => continue,
                            };
                            turn.send_client_message(response.encode_to_vec()).await.unwrap();
                        }
                        _ => {}
                    }
                }
                cursor_server::local_loop::FrameType::TurnEnd => {
                    let mut value = serde_json::Map::new();
                    value.insert(
                        "status".into(),
                        Value::String(frame.string("status").unwrap_or_default().to_owned()),
                    );
                    if let Some(error) = frame.field("error").filter(|error| !error.is_null()) {
                        value.insert("error".into(), error.clone());
                    }
                    terminal = Some(Value::Object(value));
                    break;
                }
                _ => {}
            }
        }
        (text, terminal)
    }
}

#[tokio::test]
async fn restart_reopens_the_durable_session_with_the_client_checkpoint() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("cursor_server=info")
        .with_test_writer()
        .try_init();
    let mut harness = harness(ProviderMode::Text).await;
    let (text, terminal) = harness.run_turn("request-1").await;
    assert_eq!(text, ASSISTANT_TEXT, "terminal: {terminal:?}");
    assert!(terminal
        .as_ref()
        .is_some_and(|value| value.get("error").is_none()));
    let session_dir = harness
        .data_dir
        .join("local-loop/sessions/conversation-storage");
    assert!(session_dir.join("session.sqlite").is_file());
    assert!(session_dir.join("meta.json").is_file());
    assert_eq!(harness.requests.load(Ordering::SeqCst), 1);

    harness.restart().await;
    let (text, terminal) = harness.run_turn("request-2").await;
    assert_eq!(text, ASSISTANT_TEXT, "terminal: {terminal:?}");
    assert!(terminal
        .as_ref()
        .is_some_and(|value| value.get("error").is_none()));
    assert_eq!(harness.requests.load(Ordering::SeqCst), 2);
    let bodies = harness.bodies.lock().unwrap();
    let messages = bodies[1].get("messages").and_then(Value::as_array).unwrap();
    assert!(messages.iter().any(|message| {
        message
            .get("content")
            .and_then(Value::as_str)
            .is_some_and(|content| content.contains(PROMPT_TEXT))
    }));
    assert!(!messages.iter().any(|message| {
        message
            .get("content")
            .and_then(Value::as_str)
            .is_some_and(|content| content.contains(ASSISTANT_TEXT))
    }));
}

#[tokio::test]
async fn crash_recovery_waits_for_the_gate_before_the_next_lifecycle_call() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("cursor_server=info")
        .with_test_writer()
        .try_init();
    let harness = Arc::new(harness(ProviderMode::Hold).await);
    harness.bridge.block_recovery_for_test();
    let run_harness = Arc::clone(&harness);
    let run = tokio::spawn(async move { run_harness.run_turn("request-crash").await });
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if harness.requests.load(Ordering::SeqCst) == 1 {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let pid = harness.bridge.pid().await.expect("running node");
    unsafe {
        libc::kill(pid as i32, libc::SIGKILL);
    }
    let _ = tokio::time::timeout(Duration::from_secs(20), run).await;
    assert_eq!(harness.requests.load(Ordering::SeqCst), 1);

    let second = harness.run_turn("request-after-crash");
    tokio::pin!(second);
    tokio::time::timeout(Duration::from_millis(400), async {
        tokio::select! {
            _ = &mut second => panic!("the second turn must wait for the recovery gate"),
            _ = tokio::time::sleep(Duration::from_millis(300)) => {}
        }
    })
    .await
    .unwrap();
    assert_eq!(
        harness.requests.load(Ordering::SeqCst),
        1,
        "a new provider call started before the old lifecycle recovery finished"
    );
    harness.bridge.release_recovery_for_test();
    let release_harness = Arc::clone(&harness);
    let release_provider = tokio::spawn(async move {
        tokio::time::timeout(Duration::from_secs(20), async {
            while release_harness.requests.load(Ordering::SeqCst) < 2 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        release_harness.release.notify_waiters();
    });
    let (text, terminal) = tokio::time::timeout(Duration::from_secs(20), second)
        .await
        .unwrap();
    release_provider.await.unwrap();
    assert_eq!(text, "first second", "terminal: {terminal:?}");
    assert!(terminal
        .as_ref()
        .is_some_and(|value| value.get("error").is_none()));
    assert_eq!(harness.requests.load(Ordering::SeqCst), 2);
    let calls = harness.store.llm_calls(10).await.unwrap();
    assert_eq!(calls.len(), 2);
    assert!(calls.iter().any(|call| call.status == "interrupted"));
    assert!(calls.iter().any(|call| call.status == "completed"));
}

#[tokio::test]
async fn recovery_timeout_fails_the_new_turn_without_starting_another_lifecycle() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("cursor_server=info")
        .with_test_writer()
        .try_init();
    let mut harness = harness(ProviderMode::Hold).await;
    harness.bridge.block_recovery_for_test();
    harness
        .bridge
        .set_recovery_timeout_for_test(Duration::from_millis(200));
    let harness = Arc::new(harness);
    let run_harness = Arc::clone(&harness);
    let run = tokio::spawn(async move { run_harness.run_turn("request-timeout").await });
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if harness.requests.load(Ordering::SeqCst) == 1 {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let pid = harness.bridge.pid().await.expect("running node");
    unsafe {
        libc::kill(pid as i32, libc::SIGKILL);
    }
    let _ = tokio::time::timeout(Duration::from_secs(20), run).await;
    assert_eq!(harness.requests.load(Ordering::SeqCst), 1);

    let error = match harness.start_turn("request-after-timeout").await {
        Ok(_) => panic!("the timed-out recovery must fail the turn"),
        Err(error) => error,
    };
    assert!(
        error.to_string().contains("local-loop-recovery-timeout"),
        "unexpected error: {error}"
    );
    assert_eq!(
        harness.requests.load(Ordering::SeqCst),
        1,
        "a timed-out recovery must not start a new provider call"
    );
    harness.bridge.release_recovery_for_test();
}
