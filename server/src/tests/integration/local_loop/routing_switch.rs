//! Routing and active model switches through the real Node bridge.
//!
//! The provider is a local HTTP SSE server; Node, serveRun, host storage,
//! OutputHub, the frame protocol and the Calls store are production code.

use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use axum::{extract::State, http::header, response::IntoResponse, routing::post, Router};
use base64::Engine;
use bytes::Bytes;
use cursor_server::{
    api::cursor,
    cursor::{
        protocol::{
            connect,
            proto::{agent::v1 as pb, aiserver::v1 as ai},
        },
        services::knowledge::KnowledgeService,
        transport::TransportRegistry,
    },
    local_loop::{
        agent_tools, bridge::Bridge, inference::InferenceService, LocalLoop,
        Options as LocalLoopOptions,
    },
    model::{ModelConfig, ModelSelection},
    network::NetworkClients,
    plugin::{PluginRegistry, PluginRuntime},
    provider::ProviderRouter,
    store::{Store, WorktreeState},
    worktree::BEST_OF_N_SUBAGENT,
};
use futures_util::StreamExt;
use prost::Message;
use serde_json::{json, Value};
use tokio::sync::Notify;

use super::support;

const PROMPT: &str = "switch this conversation";

struct Harness {
    _directory: tempfile::TempDir,
    data_dir: std::path::PathBuf,
    model_a: ModelConfig,
    model_b: ModelConfig,
    model_c: ModelConfig,
    store: Store,
    registry: TransportRegistry,
    address: std::net::SocketAddr,
    official_address: std::net::SocketAddr,
    requests: Arc<AtomicUsize>,
    client_blobs: Mutex<HashMap<Vec<u8>, Vec<u8>>>,
    official_bodies: Arc<Mutex<Vec<Vec<u8>>>>,
    official_error: Arc<Mutex<Option<axum::http::StatusCode>>>,
    _official_hold: Arc<Notify>,
    server: tokio::task::JoinHandle<()>,
    provider: tokio::task::JoinHandle<()>,
    _official: tokio::task::JoinHandle<()>,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.server.abort();
        self.provider.abort();
    }
}

#[derive(Clone)]
struct ProviderState {
    requests: Arc<AtomicUsize>,
    bodies: Arc<Mutex<Vec<Value>>>,
    release: Arc<Notify>,
}

async fn provider(state: ProviderState) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new()
        .route("/v1/chat/completions", post(chat))
        .with_state(state);
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (address, server)
}

async fn chat(State(state): State<ProviderState>, body: String) -> axum::response::Response {
    state.requests.fetch_add(1, Ordering::SeqCst);
    let value: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    state.bodies.lock().unwrap().push(value.clone());
    let model = value
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if model.contains("upstream-a") {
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
        return axum::body::Body::from_stream(stream).into_response();
    }
    (
        [(header::CONTENT_TYPE, "text/event-stream")],
        concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\" world\"},\"finish_reason\":\"stop\"}],",
            "\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":7,\"total_tokens\":18}}\n\n",
            "data: [DONE]\n\n",
        )
        .to_owned(),
    )
        .into_response()
}

#[derive(Clone)]
struct OfficialState {
    bodies: Arc<Mutex<Vec<Vec<u8>>>>,
    hold: Arc<Notify>,
    error: Arc<Mutex<Option<axum::http::StatusCode>>>,
}

async fn official_upstream(
    state: OfficialState,
) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new().fallback(official_forward).with_state(state);
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (address, server)
}

async fn official_forward(
    State(state): State<OfficialState>,
    uri: axum::http::Uri,
    body: Bytes,
) -> axum::response::Response {
    state.bodies.lock().unwrap().push(body.to_vec());
    if uri.path().ends_with("/BidiAppend") {
        if let Some(status) = state.error.lock().unwrap().take() {
            return axum::response::Response::builder()
                .status(status)
                .body(axum::body::Body::from(
                    "official upstream rejected the switch",
                ))
                .unwrap();
        }
    }
    if uri.path().ends_with("/RunSSE") {
        let request = connect::decode_unary::<ai::BidiRequestId>(&body).ok();
        if request.is_some_and(|request| request.request_id == "remote-official-child") {
            let stream = async_stream::stream! {
                for text in ["official-first", "official-second"] {
                    let message = pb::AgentServerMessage {
                        message: Some(pb::agent_server_message::Message::InteractionUpdate(
                            pb::InteractionUpdate {
                                message: Some(pb::interaction_update::Message::TextDelta(
                                    pb::TextDeltaUpdate {
                                        text: text.into(),
                                        is_server_notice: false,
                                    },
                                )),
                                ..Default::default()
                            },
                        )),
                        ..Default::default()
                    };
                    yield Ok::<Bytes, std::io::Error>(connect::encode_message(&message).unwrap());
                }
                yield Ok(connect::encode_end_stream());
            };
            return axum::response::Response::builder()
                .status(200)
                .header(header::CONTENT_TYPE, "application/connect+proto")
                .body(axum::body::Body::from_stream(stream))
                .unwrap();
        }
        let hold = Arc::clone(&state.hold);
        let stream = async_stream::stream! {
            hold.notified().await;
            yield Ok::<Bytes, std::io::Error>(connect::encode_end_stream());
        };
        return axum::response::Response::builder()
            .status(200)
            .header(header::CONTENT_TYPE, "application/connect+proto")
            .body(axum::body::Body::from_stream(stream))
            .unwrap();
    }
    let mut response =
        axum::response::Response::new(axum::body::Body::from(Bytes::from_static(&[0, 0, 0, 0, 0])));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("application/connect+proto"),
    );
    response
}

async fn harness() -> Harness {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("cursor_server=debug")
        .with_test_writer()
        .try_init();
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("switch.db").display()
    ))
    .await
    .unwrap();
    let requests = Arc::new(AtomicUsize::new(0));
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let release = Arc::new(Notify::new());
    let (address, provider_server) = provider(ProviderState {
        requests: Arc::clone(&requests),
        bodies,
        release: Arc::clone(&release),
    })
    .await;
    let official_bodies = Arc::new(Mutex::new(Vec::new()));
    let official_hold = Arc::new(Notify::new());
    let official_error = Arc::new(Mutex::new(None));
    let (official_address, official) = official_upstream(OfficialState {
        bodies: Arc::clone(&official_bodies),
        hold: Arc::clone(&official_hold),
        error: Arc::clone(&official_error),
    })
    .await;
    let model_a = local_model(&store, "model-a", "upstream-a", address).await;
    let model_b = local_model(&store, "model-b", "upstream-b", address).await;
    let model_c = local_model(&store, "model-c", "upstream-c", address).await;
    let data_dir = directory.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let local_loop = LocalLoop::new(LocalLoopOptions::new(
        data_dir.clone(),
        cursor_server::local_loop::assets_dir(),
    ));
    let runtime = PluginRuntime::at(directory.path().join("plugins/runtime")).unwrap();
    let plugins = PluginRegistry::at(
        store.clone(),
        runtime,
        "0.1.0".into(),
        directory.path().to_path_buf(),
    )
    .unwrap();
    let clients = NetworkClients::new(store.clone());
    let provider_router = Arc::new(ProviderRouter::new(
        store.clone(),
        plugins.clone(),
        clients.clone(),
        Duration::from_secs(30),
        Duration::from_secs(30),
    ));
    let inference = Arc::new(InferenceService::new(
        store.clone(),
        provider_router.clone(),
    ));
    let bridge = Bridge::new(
        local_loop,
        "byok".into(),
        inference,
        agent_tools::managed(store.clone()),
    );
    let registry = TransportRegistry::new(store.clone(), Some(plugins), bridge, provider_router)
        .with_retention(Duration::from_secs(600));
    let app = cursor::router_with_proxy(
        registry.clone(),
        cursor::proxy::CursorProxy::for_test(clients, format!("http://{official_address}")),
        KnowledgeService::with_root(directory.path().join("rules")).unwrap(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Harness {
        _directory: directory,
        data_dir,
        model_a,
        model_b,
        model_c,
        store,
        registry,
        address: addr,
        official_address,
        requests,
        client_blobs: Mutex::new(HashMap::new()),
        official_bodies,
        official_error,
        _official_hold: official_hold,
        server,
        provider: provider_server,
        _official: official,
    }
}

async fn local_model(
    store: &Store,
    hash: &str,
    upstream: &str,
    address: std::net::SocketAddr,
) -> ModelConfig {
    let mut input = support::openai_model_input(hash, None);
    input.model_id = upstream.into();
    input.base_url = format!("http://{address}/v1/chat/completions");
    input.use_full_url = true;
    support::create_model(store, &input).await
}

impl Harness {
    async fn restart(&mut self) {
        self.registry.bridge().shutdown().await.unwrap();
        self.server.abort();
        let root = self._directory.path();
        let local_loop = LocalLoop::new(LocalLoopOptions::new(
            self.data_dir.clone(),
            cursor_server::local_loop::assets_dir(),
        ));
        let runtime = PluginRuntime::at(root.join("plugins/runtime")).unwrap();
        let plugins = PluginRegistry::at(
            self.store.clone(),
            runtime,
            "0.1.0".into(),
            root.to_path_buf(),
        )
        .unwrap();
        let clients = NetworkClients::new(self.store.clone());
        let provider_router = Arc::new(ProviderRouter::new(
            self.store.clone(),
            plugins.clone(),
            clients.clone(),
            Duration::from_secs(30),
            Duration::from_secs(30),
        ));
        let inference = Arc::new(InferenceService::new(
            self.store.clone(),
            provider_router.clone(),
        ));
        let bridge = Bridge::new(
            local_loop,
            "byok".into(),
            inference,
            agent_tools::managed(self.store.clone()),
        );
        let registry =
            TransportRegistry::new(self.store.clone(), Some(plugins), bridge, provider_router)
                .with_retention(Duration::from_secs(600));
        let app = cursor::router_with_proxy(
            registry.clone(),
            cursor::proxy::CursorProxy::for_test(
                clients,
                format!("http://{}", self.official_address),
            ),
            KnowledgeService::with_root(root.join("rules")).unwrap(),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        self.address = listener.local_addr().unwrap();
        self.registry = registry;
        self.server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    }

    fn client(&self) -> reqwest::Client {
        reqwest::Client::builder().no_proxy().build().unwrap()
    }

    fn run_message(&self, model: &str) -> pb::AgentClientMessage {
        pb::AgentClientMessage {
            message: Some(pb::agent_client_message::Message::RunRequest(
                pb::AgentRunRequest {
                    conversation_id: Some("conversation-switch".into()),
                    conversation_state: Some(pb::ConversationStateStructure::default()),
                    action: Some(pb::ConversationAction {
                        action: Some(pb::conversation_action::Action::UserMessageAction(
                            pb::UserMessageAction {
                                user_message: Some(pb::UserMessage {
                                    text: PROMPT.into(),
                                    message_id: format!("user-{model}"),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            },
                        )),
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
                    ..Default::default()
                },
            )),
        }
    }

    fn run_message_without_model(&self) -> pb::AgentClientMessage {
        pb::AgentClientMessage {
            message: Some(pb::agent_client_message::Message::RunRequest(
                pb::AgentRunRequest {
                    conversation_id: Some("conversation-switch".into()),
                    conversation_state: Some(pb::ConversationStateStructure::default()),
                    action: Some(pb::ConversationAction {
                        action: Some(pb::conversation_action::Action::UserMessageAction(
                            pb::UserMessageAction {
                                user_message: Some(pb::UserMessage {
                                    text: PROMPT.into(),
                                    message_id: "user-no-model".into(),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            },
                        )),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )),
        }
    }

    async fn append(
        &self,
        request_id: &str,
        seqno: i64,
        message: pb::AgentClientMessage,
    ) -> reqwest::Response {
        if let Some(pb::agent_client_message::Message::RunRequest(request)) = &message.message {
            let mut blobs = self.client_blobs.lock().unwrap();
            for blob in &request.pre_fetched_blobs {
                blobs.insert(blob.id.clone(), blob.value.clone());
            }
        }
        self.append_bytes(request_id, seqno, message.encode_to_vec())
            .await
    }

    async fn append_bytes(
        &self,
        request_id: &str,
        seqno: i64,
        payload: Vec<u8>,
    ) -> reqwest::Response {
        let append = ai::BidiAppendRequest {
            request_id: Some(ai::BidiRequestId {
                request_id: request_id.into(),
            }),
            append_seqno: seqno,
            data: String::new(),
            data_binary: payload,
        };
        let body = connect::encode_message(&append).unwrap();
        self.client()
            .post(format!(
                "http://{}/aiserver.v1.BidiService/BidiAppend",
                self.address
            ))
            .header(header::CONTENT_TYPE, "application/connect+proto")
            .body(body)
            .send()
            .await
            .unwrap()
    }

    async fn append_with_upstream(
        &self,
        request_id: &str,
        seqno: i64,
        message: pb::AgentClientMessage,
        upstream: &str,
    ) -> reqwest::Response {
        let append = ai::BidiAppendRequest {
            request_id: Some(ai::BidiRequestId {
                request_id: request_id.into(),
            }),
            append_seqno: seqno,
            data: String::new(),
            data_binary: message.encode_to_vec(),
        };
        let body = connect::encode_message(&append).unwrap();
        self.client()
            .post(format!(
                "http://{}/aiserver.v1.BidiService/BidiAppend",
                self.address
            ))
            .header(header::CONTENT_TYPE, "application/connect+proto")
            .header("x-server-upstream-url", upstream)
            .body(body)
            .send()
            .await
            .unwrap()
    }

    async fn append_body(
        &self,
        request_id: &str,
        seqno: i64,
        payload: Vec<u8>,
    ) -> (reqwest::Response, Vec<u8>) {
        let append = ai::BidiAppendRequest {
            request_id: Some(ai::BidiRequestId {
                request_id: request_id.into(),
            }),
            append_seqno: seqno,
            data: String::new(),
            data_binary: payload,
        };
        let body = connect::encode_message(&append).unwrap().to_vec();
        let response = self
            .client()
            .post(format!(
                "http://{}/aiserver.v1.BidiService/BidiAppend",
                self.address
            ))
            .header(header::CONTENT_TYPE, "application/connect+proto")
            .body(body.clone())
            .send()
            .await
            .unwrap();
        (response, body)
    }

    async fn append_ok(&self, request_id: &str, seqno: i64, message: pb::AgentClientMessage) {
        let response = self.append(request_id, seqno, message).await;
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        assert_eq!(status, reqwest::StatusCode::OK, "append failed: {body}");
    }

    async fn start(&self, request_id: &str) -> reqwest::Response {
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

#[derive(Default)]
struct Output {
    text: String,
    terminal: Option<Value>,
    checkpoint_updates: usize,
    active: Option<ClientStream>,
}

struct ClientStream {
    stream: futures_util::stream::BoxStream<'static, std::result::Result<Bytes, reqwest::Error>>,
    decoder: connect::FrameDecoder,
    pending: VecDeque<(u8, Bytes)>,
    seqno: i64,
}

fn context_result(id: u32) -> pb::AgentClientMessage {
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

fn client_kv_result(harness: &Harness, kv: pb::KvServerMessage) -> pb::AgentClientMessage {
    let mut blobs = harness.client_blobs.lock().unwrap();
    let message = match kv.message {
        Some(pb::kv_server_message::Message::GetBlobArgs(args)) => {
            pb::kv_client_message::Message::GetBlobResult(pb::GetBlobResult {
                blob_data: blobs.get(&args.blob_id).cloned(),
                error: None,
            })
        }
        Some(pb::kv_server_message::Message::SetBlobArgs(args)) => {
            blobs.insert(args.blob_id, args.blob_data);
            pb::kv_client_message::Message::SetBlobResult(pb::SetBlobResult { error: None })
        }
        _ => panic!("unexpected KV request"),
    };
    pb::AgentClientMessage {
        message: Some(pb::agent_client_message::Message::KvClientMessage(
            pb::KvClientMessage {
                id: kv.id,
                message: Some(message),
            },
        )),
    }
}

async fn drive(
    harness: &Harness,
    request_id: &str,
    response: reqwest::Response,
    stop_after_text: Option<usize>,
) -> Output {
    drive_stream(
        harness,
        request_id,
        ClientStream {
            stream: response.bytes_stream().boxed(),
            decoder: connect::FrameDecoder::default(),
            pending: VecDeque::new(),
            seqno: 1,
        },
        stop_after_text,
    )
    .await
}

async fn resume_output(harness: &Harness, request_id: &str, mut partial: Output) -> Output {
    drive_stream(
        harness,
        request_id,
        partial.active.take().expect("partial stream"),
        None,
    )
    .await
}

async fn drive_stream(
    harness: &Harness,
    request_id: &str,
    mut client: ClientStream,
    stop_after_text: Option<usize>,
) -> Output {
    let mut output = Output::default();
    loop {
        if client.pending.is_empty() {
            let Some(chunk) = client.stream.next().await else {
                return output;
            };
            client
                .pending
                .extend(client.decoder.push(&chunk.unwrap()).unwrap());
        }
        while let Some((flags, payload)) = client.pending.pop_front() {
            if flags & connect::END_STREAM_FLAG != 0 {
                output.terminal = Some(if payload.is_empty() {
                    json!({})
                } else {
                    serde_json::from_slice(&payload).unwrap_or_default()
                });
                return output;
            }
            let message = pb::AgentServerMessage::decode(payload.as_ref()).unwrap();
            match message.message {
                Some(pb::agent_server_message::Message::InteractionUpdate(update)) => {
                    if let Some(pb::interaction_update::Message::TextDelta(delta)) = update.message
                    {
                        output.text.push_str(&delta.text);
                        if stop_after_text.is_some_and(|limit| output.text.len() >= limit) {
                            output.active = Some(client);
                            return output;
                        }
                    }
                }
                Some(pb::agent_server_message::Message::ConversationCheckpointUpdate(_)) => {
                    output.checkpoint_updates += 1;
                }
                Some(pb::agent_server_message::Message::ExecServerMessage(exec)) => {
                    if matches!(
                        exec.message,
                        Some(pb::exec_server_message::Message::RequestContextArgs(_))
                    ) {
                        harness
                            .append_ok(request_id, client.seqno, context_result(exec.id))
                            .await;
                        client.seqno += 1;
                    }
                }
                Some(pb::agent_server_message::Message::KvServerMessage(kv)) => {
                    harness
                        .append_ok(request_id, client.seqno, client_kv_result(harness, kv))
                        .await;
                    client.seqno += 1;
                }
                _ => {}
            }
        }
    }
}

async fn drive_with_blobs(
    harness: &Harness,
    request_id: &str,
    response: reqwest::Response,
    blobs: &std::collections::HashMap<String, Vec<u8>>,
) -> Output {
    {
        let mut client = harness.client_blobs.lock().unwrap();
        for (id, bytes) in blobs {
            client.insert(hex::decode(id).unwrap(), bytes.clone());
        }
    }
    drive(harness, request_id, response, None).await
}

#[tokio::test]
async fn local_to_local_switch_cancels_the_old_turn_and_dispatches_the_target() {
    let harness = harness().await;
    let old = "request-old";
    harness
        .append_ok(old, 0, harness.run_message(&harness.model_a.model_hash))
        .await;
    let old_response = harness.start(old).await;
    assert_eq!(old_response.status(), reqwest::StatusCode::OK);
    let old_partial = drive(&harness, old, old_response, Some("first".len())).await;
    assert_eq!(old_partial.text, "first");

    let new = "request-new";
    let (append, old_terminal) = tokio::join!(
        harness.append(new, 0, harness.run_message(&harness.model_b.model_hash)),
        resume_output(&harness, old, old_partial),
    );
    let status = append.status();
    let body = append.text().await.unwrap_or_default();
    assert_eq!(
        status,
        reqwest::StatusCode::OK,
        "switch append failed: {body}"
    );

    assert!(
        old_terminal.checkpoint_updates >= 1,
        "old stream must carry the cancellation checkpoint: {:?}",
        old_terminal.terminal
    );
    assert_eq!(
        old_terminal
            .terminal
            .as_ref()
            .and_then(|value| value.get("error"))
            .and_then(|error| error.get("code"))
            .and_then(Value::as_str),
        Some("canceled"),
        "old terminal: {:?}",
        old_terminal.terminal
    );

    let new_output = drive(&harness, new, harness.start(new).await, None).await;
    assert_eq!(new_output.text, "hello world");
    assert!(
        new_output
            .terminal
            .as_ref()
            .is_some_and(|value| value.get("error").is_none()),
        "new terminal: {:?}",
        new_output.terminal
    );

    let route = harness
        .store
        .conversation_route("conversation-switch")
        .await
        .unwrap()
        .expect("route exists");
    assert_eq!(route.route, cursor_server::store::RouteKind::Local);
    assert_eq!(route.model_selection.id(), harness.model_b.model_hash);

    let calls = harness.store.llm_calls(10).await.unwrap();
    assert_eq!(calls.len(), 2, "each provider invocation is one Call");
    assert!(calls.iter().any(|call| call.status == "cancelled"));
    assert!(calls.iter().any(|call| call.status == "completed"));
}

#[tokio::test]
async fn http_append_during_an_active_switch_conflicts_before_target_dispatch() {
    let harness = harness().await;
    let old = "request-http-race-old";
    harness
        .append_ok(old, 0, harness.run_message(&harness.model_a.model_hash))
        .await;
    let old_response = harness.start(old).await;
    assert_eq!(old_response.status(), reqwest::StatusCode::OK);
    let old_partial = drive(&harness, old, old_response, Some("first".len())).await;
    assert_eq!(old_partial.text, "first");

    let first = harness.append(
        "request-http-race-b",
        0,
        harness.run_message(&harness.model_b.model_hash),
    );
    let competing = async {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if harness
                    .registry
                    .switches()
                    .state("conversation-switch")
                    .is_some()
                {
                    return;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the first HTTP append admits its switch");
        harness
            .append(
                "request-http-race-c",
                0,
                harness.run_message(&harness.model_c.model_hash),
            )
            .await
    };
    let (first, competing, old_terminal) =
        tokio::join!(first, competing, resume_output(&harness, old, old_partial),);
    let first_status = first.status();
    let first_body = first.text().await.unwrap_or_default();
    assert_eq!(
        first_status,
        reqwest::StatusCode::OK,
        "first switch failed: {first_body}"
    );
    assert!(!competing.status().is_success());
    assert!(competing
        .text()
        .await
        .unwrap_or_default()
        .contains("switch-conflict"));
    assert!(harness
        .registry
        .local("request-http-race-c")
        .await
        .is_none());
    assert!(terminal_is_cancelled(&old_terminal));

    let output = drive(
        &harness,
        "request-http-race-b",
        harness.start("request-http-race-b").await,
        None,
    )
    .await;
    assert_eq!(output.text, "hello world");
}

#[tokio::test]
async fn restart_without_model_continues_the_persisted_projection() {
    let mut harness = harness().await;
    let first = "request-restart-1";
    harness
        .append_ok(first, 0, harness.run_message(&harness.model_b.model_hash))
        .await;
    let output = drive(&harness, first, harness.start(first).await, None).await;
    assert_eq!(output.text, "hello world");

    harness.restart().await;
    let second = "request-restart-2";
    let message = harness.run_message_without_model();
    harness.append_ok(second, 0, message).await;
    let output = drive(&harness, second, harness.start(second).await, None).await;
    assert_eq!(
        output.text, "hello world",
        "terminal: {:?}",
        output.terminal
    );
    assert!(output
        .terminal
        .as_ref()
        .is_some_and(|value| value.get("error").is_none()));
    let route = harness
        .store
        .conversation_route("conversation-switch")
        .await
        .unwrap()
        .expect("route survives restart");
    assert_eq!(route.model_selection.id(), harness.model_b.model_hash);
    assert_eq!(harness.requests.load(Ordering::SeqCst), 2);
}

fn cancellation_state(
    request_id: &str,
) -> (pb::ConversationStateStructure, Vec<pb::PreFetchedBlob>) {
    use sha2::{Digest, Sha256};
    let user = pb::UserMessage {
        text: "prior question".into(),
        message_id: "prior-user".into(),
        ..Default::default()
    }
    .encode_to_vec();
    let user_hash = Sha256::digest(&user).to_vec();
    let mut agent = Vec::new();
    agent.push(0x0a); // field 1 user_message (blob id)
    agent.push(user_hash.len() as u8);
    agent.extend_from_slice(&user_hash);
    agent.push(0x1a); // field 3 request_id
    agent.push(request_id.len() as u8);
    agent.extend_from_slice(request_id.as_bytes());
    let mut turn = Vec::new();
    turn.push(0x0a);
    turn.push(agent.len() as u8);
    turn.extend_from_slice(&agent);
    let hash = Sha256::digest(&turn).to_vec();
    (
        pb::ConversationStateStructure {
            turns: vec![hash.clone()],
            ..Default::default()
        },
        vec![
            pb::PreFetchedBlob {
                id: hash,
                value: turn,
            },
            pb::PreFetchedBlob {
                id: user_hash,
                value: user,
            },
        ],
    )
}

fn official_append_body(body: &[u8]) -> pb::AgentRunRequest {
    let append: ai::BidiAppendRequest = connect::decode_unary(body).unwrap();
    let message = pb::AgentClientMessage::decode(append.data_binary.as_slice()).unwrap();
    match message.message.unwrap() {
        pb::agent_client_message::Message::RunRequest(request) => request,
        other => panic!("expected a RunRequest, got {other:?}"),
    }
}

async fn wait_for_bodies(harness: &Harness, count: usize) {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if harness.official_bodies.lock().unwrap().len() >= count {
                return;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn local_to_official_export_keeps_client_history() {
    let harness = harness().await;
    let local = "request-local-done";
    harness
        .append_ok(local, 0, harness.run_message(&harness.model_b.model_hash))
        .await;
    let output = drive(&harness, local, harness.start(local).await, None).await;
    assert_eq!(output.text, "hello world");
    assert!(
        output.checkpoint_updates > 0,
        "the runtime has Local output beyond the client snapshot used below"
    );

    let official = "request-official";
    let (client_state, client_blobs) = cancellation_state("client-snapshot");
    let message = with_conversation_state(
        harness.run_message("official-target"),
        client_state.clone(),
        client_blobs.clone(),
    );
    let response = harness.append(official, 0, message).await;
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    assert_eq!(
        status,
        reqwest::StatusCode::OK,
        "official switch failed: {body}"
    );
    wait_for_bodies(&harness, 1).await;

    let captured = {
        let bodies = harness.official_bodies.lock().unwrap();
        official_append_body(bodies.last().expect("an Official BidiAppend body"))
    };
    assert_eq!(
        captured
            .requested_model
            .as_ref()
            .map(|model| model.model_id.as_str()),
        Some("official-target")
    );
    assert_eq!(
        captured
            .model_details
            .as_ref()
            .map(|model| model.model_id.as_str()),
        Some("official-target")
    );
    assert_eq!(
        captured.conversation_state.as_ref(),
        Some(&client_state),
        "export_latest history must not replace the client snapshot with early Local output"
    );
    assert_eq!(
        captured.pre_fetched_blobs.as_slice(),
        client_blobs.as_slice(),
        "the Official blob closure must come from the client snapshot"
    );
    for blob in &captured.pre_fetched_blobs {
        use sha2::Digest;
        let hash = sha2::Sha256::digest(&blob.value).to_vec();
        assert_eq!(blob.id, hash, "Official prefetched blob hash mismatch");
    }
    let route = harness
        .store
        .conversation_route("conversation-switch")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(route.route, cursor_server::store::RouteKind::Official);
    assert_eq!(route.model_selection.id(), "official-target");
}

#[tokio::test]
async fn local_to_official_active_keeps_client_history() {
    let harness = harness().await;
    let old = "request-local-active";
    harness
        .append_ok(old, 0, harness.run_message(&harness.model_a.model_hash))
        .await;
    let old_response = harness.start(old).await;
    assert_eq!(old_response.status(), reqwest::StatusCode::OK);
    let partial = drive(&harness, old, old_response, Some("first".len())).await;
    assert_eq!(partial.text, "first");

    let (client_state, client_blobs) = cancellation_state("client-snapshot");
    let message = with_conversation_state(
        harness.run_message("official-target"),
        client_state.clone(),
        client_blobs.clone(),
    );
    let (response, old_terminal) = tokio::join!(
        harness.append("request-official-after-local", 0, message),
        resume_output(&harness, old, partial)
    );
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    assert_eq!(status, reqwest::StatusCode::OK, "switch failed: {body}");
    wait_for_bodies(&harness, 1).await;

    assert_eq!(
        old_terminal
            .terminal
            .as_ref()
            .and_then(|value| value.get("error"))
            .and_then(|error| error.get("code"))
            .and_then(Value::as_str),
        Some("canceled"),
        "old Local terminal: {:?}",
        old_terminal.terminal
    );
    assert!(
        old_terminal.checkpoint_updates > 0,
        "the completion contains cancelled source output absent from the client snapshot"
    );
    let captured = {
        let bodies = harness.official_bodies.lock().unwrap();
        official_append_body(bodies.last().expect("an Official BidiAppend body"))
    };
    assert_eq!(
        captured
            .model_details
            .as_ref()
            .map(|model| model.model_id.as_str()),
        Some("official-target")
    );
    assert_eq!(
        captured.conversation_state.as_ref(),
        Some(&client_state),
        "switch completion history must not replace the client snapshot with early notifications"
    );
    assert_eq!(
        captured.pre_fetched_blobs.as_slice(),
        client_blobs.as_slice(),
        "the Official blob closure must come from the client snapshot"
    );
}

#[tokio::test]
async fn official_http_error_preserves_the_response_route_and_retry() {
    let harness = harness().await;
    let first = "request-http-status-a";
    harness
        .append_ok(first, 0, harness.run_message("official-a"))
        .await;
    wait_for_bodies(&harness, 1).await;

    *harness.official_error.lock().unwrap() = Some(axum::http::StatusCode::UNAUTHORIZED);
    let (state, blobs) = cancellation_state(first);
    let message = with_conversation_state(harness.run_message("official-b"), state, blobs);
    let response = harness
        .append("request-http-status-b1", 0, message.clone())
        .await;
    assert_eq!(response.status(), reqwest::StatusCode::UNAUTHORIZED);
    assert_eq!(
        response.text().await.unwrap(),
        "official upstream rejected the switch"
    );

    let projection = harness
        .store
        .conversation_route("conversation-switch")
        .await
        .unwrap()
        .expect("old route remains durable");
    assert_eq!(projection.model_selection.id(), "official-a");
    let switch = harness
        .registry
        .switches()
        .state("conversation-switch")
        .expect("HTTP rejection keeps the switch retryable");
    assert_eq!(
        switch.phase,
        cursor_server::cursor::switch::SwitchPhase::RetryRequired
    );
    assert_eq!(switch.ticket.revision, 1);
    assert_eq!(
        switch
            .source
            .as_ref()
            .map(|source| source.request_id.as_str()),
        Some(first)
    );

    harness
        .append_ok("request-http-status-b2", 0, message)
        .await;
    wait_for_bodies(&harness, 3).await;
    let captured = {
        let bodies = harness.official_bodies.lock().unwrap();
        official_append_body(bodies.last().expect("successful retry body"))
    };
    assert_eq!(
        captured
            .model_details
            .as_ref()
            .map(|model| model.model_id.as_str()),
        Some("official-b")
    );
    assert!(harness
        .registry
        .switches()
        .state("conversation-switch")
        .is_none());
    assert_eq!(
        harness
            .store
            .conversation_route("conversation-switch")
            .await
            .unwrap()
            .unwrap()
            .model_selection
            .id(),
        "official-b"
    );
}

#[tokio::test]
async fn official_to_official_rewrites_the_target_model() {
    let harness = harness().await;
    let first = "request-official-a";
    harness
        .append_ok(first, 0, harness.run_message("official-a"))
        .await;
    wait_for_bodies(&harness, 1).await;
    let second = "request-official-b";
    let (state, blobs) = cancellation_state(first);
    let mut message = harness.run_message("official-b");
    if let Some(pb::agent_client_message::Message::RunRequest(request)) = message.message.as_mut() {
        request.conversation_state = Some(state);
        request.pre_fetched_blobs = blobs;
    }
    harness.append_ok(second, 0, message).await;
    wait_for_bodies(&harness, 2).await;
    let captured = {
        let bodies = harness.official_bodies.lock().unwrap();
        official_append_body(bodies.last().expect("an Official BidiAppend body"))
    };
    assert_eq!(
        captured
            .model_details
            .as_ref()
            .map(|model| model.model_id.as_str()),
        Some("official-b")
    );
    let route = harness
        .store
        .conversation_route("conversation-switch")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(route.model_selection.id(), "official-b");
}

#[tokio::test]
async fn official_to_local_idle_opens_a_local_target_without_a_barrier() {
    let harness = harness().await;
    let official = "request-official-idle";
    harness
        .append_ok(official, 0, harness.run_message("official-idle"))
        .await;
    wait_for_bodies(&harness, 1).await;

    let local = "request-local-after-official";
    let (state, blobs) = cancellation_state(official);
    let mut message = harness.run_message(&harness.model_b.model_hash);
    if let Some(pb::agent_client_message::Message::RunRequest(request)) = message.message.as_mut() {
        request.conversation_state = Some(state);
        request.pre_fetched_blobs = blobs;
    }
    harness.append_ok(local, 0, message).await;
    let output = drive(&harness, local, harness.start(local).await, None).await;
    assert_eq!(
        output.text, "hello world",
        "terminal: {:?}",
        output.terminal
    );
    let route = harness
        .store
        .conversation_route("conversation-switch")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(route.route, cursor_server::store::RouteKind::Local);
    assert_eq!(route.model_selection.id(), harness.model_b.model_hash);
}

#[tokio::test]
async fn official_to_active_local_can_switch_again_with_one_turn_identity() {
    let harness = Arc::new(harness().await);
    let warm = "request-identity-warm";
    harness
        .append_ok(warm, 0, harness.run_message(&harness.model_b.model_hash))
        .await;
    assert_eq!(
        drive(&harness, warm, harness.start(warm).await, None)
            .await
            .text,
        "hello world"
    );

    let official = "request-identity-official";
    harness
        .append_ok(official, 0, harness.run_message("official-a"))
        .await;
    wait_for_bodies(&harness, 1).await;
    let official_response = harness.start(official).await;
    assert_eq!(official_response.status(), reqwest::StatusCode::OK);
    let official_task = tokio::spawn(async move {
        let mut stream = official_response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            chunk.unwrap();
        }
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while !harness.registry.official_busy(official).await {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("Official source becomes active");

    let local = "request-identity-local";
    let (state, blobs) = cancellation_state(official);
    let message = with_conversation_state(
        harness.run_message(&harness.model_a.model_hash),
        state,
        blobs,
    );
    let append = harness.append(local, 0, message);
    let drive_target = async {
        tokio::time::timeout(Duration::from_secs(10), async {
            while harness.registry.local(local).await.is_none() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("Local pre-dispatch route");
        drive(
            &harness,
            local,
            harness.start(local).await,
            Some("first".len()),
        )
        .await
    };
    let (append_response, local_partial, _) = tokio::join!(append, drive_target, official_task);
    let status = append_response.status();
    let body = append_response.text().await.unwrap_or_default();
    assert_eq!(
        status,
        reqwest::StatusCode::OK,
        "Local switch failed: {body}"
    );
    assert_eq!(local_partial.text, "first");
    let local_handle = harness
        .registry
        .local(local)
        .await
        .expect("active Local target");
    assert!(!local_handle.is_terminal());
    let local_turn_id = local_handle.turn_id().to_owned();

    let next = "request-identity-next";
    let resume_harness = Arc::clone(&harness);
    let old_task =
        tokio::spawn(async move { resume_output(&resume_harness, local, local_partial).await });
    let response = harness
        .append(next, 0, harness.run_message(&harness.model_b.model_hash))
        .await;
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    assert_eq!(
        status,
        reqwest::StatusCode::OK,
        "the active Local target must accept another switch using its recorded turn {local_turn_id}: {body}"
    );
    let old_terminal = tokio::time::timeout(Duration::from_secs(10), old_task)
        .await
        .expect("old Local target settles")
        .unwrap();
    assert!(terminal_is_cancelled(&old_terminal));

    let output = drive(&harness, next, harness.start(next).await, None).await;
    assert_eq!(
        output.text, "hello world",
        "terminal: {:?}",
        output.terminal
    );
    assert_eq!(harness.requests.load(Ordering::SeqCst), 3);
    let next_handle = harness
        .registry
        .local(next)
        .await
        .expect("next Local source");
    assert_ne!(next_handle.turn_id(), local_turn_id);
    let route = harness
        .store
        .conversation_route("conversation-switch")
        .await
        .unwrap()
        .expect("route exists");
    assert_eq!(route.model_selection.id(), harness.model_b.model_hash);
}

#[tokio::test]
async fn official_to_official_active_cancels_the_old_stream_and_rewrites_the_target() {
    let harness = harness().await;
    let old = "request-official-active";
    harness
        .append_ok(old, 0, harness.run_message("official-a"))
        .await;
    wait_for_bodies(&harness, 1).await;
    let old_response = harness.start(old).await;
    assert_eq!(old_response.status(), reqwest::StatusCode::OK);
    assert!(
        harness.registry.is_official(old).await,
        "official marker must exist after the first append"
    );
    assert!(
        harness.registry.official_busy(old).await,
        "official response body must be active after RunSSE headers"
    );
    let mut old_stream = old_response.bytes_stream();
    let old_task = tokio::spawn(async move {
        let mut bytes = Vec::new();
        while let Some(chunk) = old_stream.next().await {
            bytes.extend_from_slice(&chunk.unwrap());
        }
        bytes
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if harness.registry.official_busy(old).await {
                return;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();

    let (state, blobs) = cancellation_state(old);
    let mut message = harness.run_message("official-b");
    if let Some(pb::agent_client_message::Message::RunRequest(request)) = message.message.as_mut() {
        request.conversation_state = Some(state);
        request.pre_fetched_blobs = blobs;
    }
    harness.append_ok("request-official-next", 0, message).await;
    wait_for_bodies(&harness, 2).await;

    let old_bytes = tokio::time::timeout(Duration::from_secs(10), old_task)
        .await
        .unwrap()
        .unwrap();
    let mut decoder = connect::FrameDecoder::default();
    let mut old_terminal = None;
    for (flags, payload) in decoder.push(&old_bytes).unwrap() {
        if flags & connect::END_STREAM_FLAG != 0 {
            old_terminal = Some(if payload.is_empty() {
                json!({})
            } else {
                serde_json::from_slice(&payload).unwrap_or_default()
            });
        }
    }
    assert_eq!(
        old_terminal
            .as_ref()
            .and_then(|value| value.get("error"))
            .and_then(|error| error.get("code"))
            .and_then(Value::as_str),
        Some("canceled"),
        "old Official terminal: {old_terminal:?}"
    );
    let captured = {
        let bodies = harness.official_bodies.lock().unwrap();
        official_append_body(bodies.last().expect("an Official BidiAppend body"))
    };
    assert_eq!(
        captured
            .model_details
            .as_ref()
            .map(|model| model.model_id.as_str()),
        Some("official-b")
    );
}

#[tokio::test]
async fn export_latest_barrier_returns_the_committed_history() {
    let harness = harness().await;
    let request = "request-export";
    harness
        .append_ok(request, 0, harness.run_message(&harness.model_b.model_hash))
        .await;
    let output = drive(&harness, request, harness.start(request).await, None).await;
    assert_eq!(output.text, "hello world");
    let frame = harness
        .registry
        .bridge()
        .checkpoint_barrier(
            Some("request-export-check"),
            Some("conversation-switch"),
            Some("turn-export-check"),
            "11111111-1111-4111-8111-111111111111",
            1,
            "export_latest",
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        frame.frame.kind(),
        cursor_server::local_loop::FrameType::CheckpointResult
    );
    let history = frame.frame.binary().expect("export result carries history");
    assert!(!history.is_empty());
    assert!(
        !frame.blobs.is_empty(),
        "export must carry the blob closure"
    );
    let state =
        pb::ConversationStateStructure::decode(history).expect("export history is canonical");
    assert!(!state.turns.is_empty());
    assert!(frame.frame.string("last_event_id").is_some());
}

#[tokio::test]
async fn checkpoint_blob_round_trips_through_the_client_kv_channel() {
    use sha2::{Digest, Sha256};
    let harness = harness().await;
    let warm = "request-c7-warm";
    harness
        .append_ok(warm, 0, harness.run_message(&harness.model_b.model_hash))
        .await;
    assert_eq!(
        drive(&harness, warm, harness.start(warm).await, None)
            .await
            .text,
        "hello world"
    );
    let turn = vec![0x0a, 0x03, 1, 2, 3];
    let hash = Sha256::digest(&turn).to_vec();
    let state = pb::ConversationStateStructure {
        turns: vec![hash],
        ..Default::default()
    };
    let history = state.encode_to_vec();
    let handle = cursor_server::cursor::transport::TransportHandle::pending(
        "request-c7",
        "conversation-c7",
        "turn-c7",
    );
    let guard = harness
        .registry
        .switches()
        .open_blob_route(cursor_server::cursor::switch::BlobRoute {
            handle: handle.clone(),
        })
        .await;
    let mut output = handle.subscribe().expect("pre-dispatch replay");
    let client = {
        let handle = handle.clone();
        tokio::spawn(async move {
            let frame = output.recv().await.expect("checkpoint_blob request");
            let message: pb::AgentServerMessage = connect::decode_unary(&frame).unwrap();
            let Some(pb::agent_server_message::Message::KvServerMessage(kv)) = message.message
            else {
                panic!("expected a KV GetBlob request");
            };
            assert!(matches!(
                kv.message,
                Some(pb::kv_server_message::Message::GetBlobArgs(_))
            ));
            let response = pb::AgentClientMessage {
                message: Some(pb::agent_client_message::Message::KvClientMessage(
                    pb::KvClientMessage {
                        id: kv.id,
                        message: Some(pb::kv_client_message::Message::GetBlobResult(
                            pb::GetBlobResult {
                                blob_data: Some(turn),
                                error: None,
                            },
                        )),
                    },
                )),
            };
            handle
                .send_client_message(response.encode_to_vec())
                .await
                .unwrap();
            true
        })
    };
    let selection = serde_json::to_value(ModelSelection::Local {
        id: harness.model_b.model_hash.clone(),
        parameters: Default::default(),
    })
    .unwrap();
    let open = json!({
        "allow_create": true,
        "retry_context": "switch",
        "data_base64": base64::engine::general_purpose::STANDARD.encode(&history),
        "model_selection": selection,
        "model_config_fingerprint": harness_registry_fingerprint(&harness),
        "conversation_identity": {
            "subagent_kind": null,
            "parent_conversation_id": null,
            "parent_tool_call_id": null,
        },
        "workspace_override": null,
    });
    let result = tokio::time::timeout(
        Duration::from_secs(20),
        harness.registry.bridge().checkpoint_barrier(
            Some("request-c7"),
            Some("conversation-c7"),
            Some("turn-c7"),
            "11111111-1111-4111-8111-111111111112",
            1,
            "reconcile_client",
            Some(json!({
                "switch_id": "11111111-1111-4111-8111-111111111112",
                "request_id": "old-request",
                "turn_id": "old-turn",
                "reason": "model-switch",
            })),
            Some(open),
        ),
    )
    .await
    .expect("barrier completes")
    .unwrap();
    assert_eq!(
        result.frame.kind(),
        cursor_server::local_loop::FrameType::CheckpointResult
    );
    assert!(
        result.frame.bridge_error().is_some(),
        "invalid synthetic turn must fail after the blob round trip"
    );
    assert!(client.await.unwrap());
    drop(guard);
}

fn harness_registry_fingerprint(harness: &Harness) -> String {
    let selection = ModelSelection::Local {
        id: harness.model_b.model_hash.clone(),
        parameters: Default::default(),
    };
    cursor_server::local_loop::metadata::ResolvedModel::new(selection, Some(&harness.model_b))
        .fingerprint
}

#[tokio::test]
async fn local_to_official_to_local_reopens_the_closed_session() {
    let harness = harness().await;
    let first = "request-lol-1";
    harness
        .append_ok(first, 0, harness.run_message(&harness.model_b.model_hash))
        .await;
    assert_eq!(
        drive(&harness, first, harness.start(first).await, None)
            .await
            .text,
        "hello world"
    );

    let official = "request-lol-official";
    harness
        .append_ok(official, 0, harness.run_message("official-lol"))
        .await;
    wait_for_bodies(&harness, 1).await;

    let back = "request-lol-2";
    let (state, blobs) = cancellation_state(official);
    let mut message = harness.run_message(&harness.model_b.model_hash);
    if let Some(pb::agent_client_message::Message::RunRequest(request)) = message.message.as_mut() {
        request.conversation_state = Some(state);
        request.pre_fetched_blobs = blobs;
    }
    harness.append_ok(back, 0, message).await;
    let output = drive(&harness, back, harness.start(back).await, None).await;
    assert_eq!(
        output.text, "hello world",
        "terminal: {:?}",
        output.terminal
    );
    let route = harness
        .store
        .conversation_route("conversation-switch")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(route.route, cursor_server::store::RouteKind::Local);
}

#[tokio::test]
async fn checkpoint_blob_missing_is_a_typed_error_not_an_empty_blob() {
    use sha2::{Digest, Sha256};
    let harness = harness().await;
    let warm = "request-c7-missing-warm";
    harness
        .append_ok(warm, 0, harness.run_message(&harness.model_b.model_hash))
        .await;
    assert_eq!(
        drive(&harness, warm, harness.start(warm).await, None)
            .await
            .text,
        "hello world"
    );
    let turn = vec![0x0a, 0x03, 1, 2, 3];
    let hash = Sha256::digest(&turn).to_vec();
    let history = pb::ConversationStateStructure {
        turns: vec![hash],
        ..Default::default()
    }
    .encode_to_vec();
    let handle = cursor_server::cursor::transport::TransportHandle::pending(
        "request-c7-missing",
        "conversation-c7-missing",
        "turn-c7-missing",
    );
    let guard = harness
        .registry
        .switches()
        .open_blob_route(cursor_server::cursor::switch::BlobRoute {
            handle: handle.clone(),
        })
        .await;
    let mut output = handle.subscribe().expect("pre-dispatch replay");
    let client = {
        let handle = handle.clone();
        tokio::spawn(async move {
            let frame = output.recv().await.expect("checkpoint_blob request");
            let message: pb::AgentServerMessage = connect::decode_unary(&frame).unwrap();
            let Some(pb::agent_server_message::Message::KvServerMessage(kv)) = message.message
            else {
                panic!("expected a KV request");
            };
            let response = pb::AgentClientMessage {
                message: Some(pb::agent_client_message::Message::KvClientMessage(
                    pb::KvClientMessage {
                        id: kv.id,
                        message: Some(pb::kv_client_message::Message::GetBlobResult(
                            pb::GetBlobResult {
                                blob_data: None,
                                error: Some(pb::Error {
                                    message: "client does not have this blob".into(),
                                }),
                            },
                        )),
                    },
                )),
            };
            handle
                .send_client_message(response.encode_to_vec())
                .await
                .unwrap();
        })
    };
    let selection = serde_json::to_value(ModelSelection::Local {
        id: harness.model_b.model_hash.clone(),
        parameters: Default::default(),
    })
    .unwrap();
    let open = json!({
        "allow_create": true,
        "retry_context": "switch",
        "data_base64": base64::engine::general_purpose::STANDARD.encode(&history),
        "model_selection": selection,
        "model_config_fingerprint": harness_registry_fingerprint(&harness),
        "conversation_identity": {
            "subagent_kind": null,
            "parent_conversation_id": null,
            "parent_tool_call_id": null,
        },
        "workspace_override": null,
    });
    let result = harness
        .registry
        .bridge()
        .checkpoint_barrier(
            Some("request-c7-missing"),
            Some("conversation-c7-missing"),
            Some("turn-c7-missing"),
            "11111111-1111-4111-8111-111111111113",
            1,
            "reconcile_client",
            Some(json!({
                "switch_id": "11111111-1111-4111-8111-111111111113",
                "request_id": "old-missing",
                "turn_id": "old-missing",
                "reason": "model-switch",
            })),
            Some(open),
        )
        .await
        .unwrap();
    client.await.unwrap();
    assert_eq!(
        result.frame.bridge_error().map(|error| error.code),
        Some("checkpoint-blob-missing".to_owned()),
        "barrier: {:?}",
        result.frame.bridge_error()
    );
    drop(guard);
}

#[tokio::test]
async fn ordinary_local_prepare_gets_missing_blobs_through_the_client_kv_route() {
    let harness = harness().await;
    let (state, blobs) = cancellation_state("old-client-request");
    let mut blob_map = std::collections::HashMap::new();
    for blob in &blobs {
        blob_map.insert(
            blob.id
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>(),
            blob.value.clone(),
        );
    }
    let mut message = harness.run_message(&harness.model_b.model_hash);
    if let Some(pb::agent_client_message::Message::RunRequest(request)) = message.message.as_mut() {
        request.conversation_state = Some(state);
        request.pre_fetched_blobs.clear();
    }
    let request_id = "request-local-kv";
    let append = harness.append(request_id, 0, message);
    let drive_future = async {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if harness.registry.local(request_id).await.is_some() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .expect("Local pre-dispatch route");
        let response = harness.start(request_id).await;
        drive_with_blobs(&harness, request_id, response, &blob_map).await
    };
    let (append_response, output) = tokio::join!(append, drive_future);
    assert_eq!(append_response.status(), reqwest::StatusCode::OK);
    assert_eq!(
        output.text, "hello world",
        "terminal: {:?}",
        output.terminal
    );
    assert!(output
        .terminal
        .as_ref()
        .is_some_and(|value| value.get("error").is_none()));
}

#[tokio::test]
async fn auto_continuation_without_legacy_details_rewrites_default_before_local_execution() {
    let harness = harness().await;
    let first = "request-auto-1";
    harness
        .append_ok(first, 0, harness.run_message(&harness.model_b.model_hash))
        .await;
    let output = drive(&harness, first, harness.start(first).await, None).await;
    assert_eq!(output.text, "hello world");

    let mut resumed = harness.run_message(&harness.model_b.model_hash);
    let Some(pb::agent_client_message::Message::RunRequest(request)) = resumed.message.as_mut()
    else {
        unreachable!("run_message builds a RunRequest");
    };
    request.requested_model.as_mut().unwrap().model_id = "default".into();
    request.model_details = None;

    let second = "request-auto-2";
    harness.append_ok(second, 0, resumed).await;
    let output = drive(&harness, second, harness.start(second).await, None).await;
    assert_eq!(output.text, "hello world");
    assert!(output
        .terminal
        .as_ref()
        .is_some_and(|value| value.get("error").is_none()));
    assert_eq!(harness.requests.load(Ordering::SeqCst), 2);
    assert!(harness
        .registry
        .switches()
        .state("conversation-switch")
        .is_none());
}

#[tokio::test]
async fn same_model_continuation_reuses_the_route_without_a_switch() {
    let harness = harness().await;
    let first = "request-same-1";
    harness
        .append_ok(first, 0, harness.run_message(&harness.model_b.model_hash))
        .await;
    let output = drive(&harness, first, harness.start(first).await, None).await;
    assert_eq!(output.text, "hello world");
    let first_turn_id = harness
        .registry
        .local(first)
        .await
        .expect("first Local source")
        .turn_id()
        .to_owned();

    let second = "request-same-2";
    harness
        .append_ok(second, 0, harness.run_message(&harness.model_b.model_hash))
        .await;
    let output = drive(&harness, second, harness.start(second).await, None).await;
    assert_eq!(output.text, "hello world");
    assert!(output
        .terminal
        .as_ref()
        .is_some_and(|value| value.get("error").is_none()));
    assert_eq!(harness.requests.load(Ordering::SeqCst), 2);
    let second_turn_id = harness
        .registry
        .local(second)
        .await
        .expect("second Local source")
        .turn_id()
        .to_owned();
    assert_ne!(second_turn_id, first_turn_id);
    assert!(
        harness
            .registry
            .switches()
            .state("conversation-switch")
            .is_none(),
        "same-model turns never allocate a switch"
    );
}

fn git(repo: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("LC_ALL", "C")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn repository(root: &Path) -> PathBuf {
    let repo = root.join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.email", "routing@example.invalid"]);
    git(&repo, &["config", "user.name", "Routing Tests"]);
    std::fs::write(repo.join("README.md"), "base\n").unwrap();
    git(&repo, &["add", "README.md"]);
    git(&repo, &["commit", "-q", "-m", "base"]);
    repo
}

fn child_message(
    model: &str,
    conversation: &str,
    workspace: &str,
    tool_call_id: &str,
) -> pb::AgentClientMessage {
    let mut runs = HashMap::new();
    runs.insert(
        tool_call_id.to_owned(),
        pb::SubagentRunState {
            parent_tool_call_id: tool_call_id.into(),
            subagent_id: Some(conversation.into()),
            environment: pb::SubagentExecutionEnvironment::Local as i32,
            status: pb::SubagentRunStatus::Running as i32,
            ..Default::default()
        },
    );
    pb::AgentClientMessage {
        message: Some(pb::agent_client_message::Message::RunRequest(
            pb::AgentRunRequest {
                conversation_id: Some(conversation.into()),
                conversation_state: Some(pb::ConversationStateStructure {
                    previous_workspace_uris: vec![workspace.into()],
                    subagent_runs_by_parent_tool_call_id: runs,
                    mode: Some(pb::AgentMode::Agent as i32),
                    ..Default::default()
                }),
                action: Some(pb::ConversationAction {
                    action: Some(pb::conversation_action::Action::UserMessageAction(
                        pb::UserMessageAction {
                            user_message: Some(pb::UserMessage {
                                text: PROMPT.into(),
                                message_id: "user-child".into(),
                                ..Default::default()
                            }),
                            ..Default::default()
                        },
                    )),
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
                subagent_type_name: Some(BEST_OF_N_SUBAGENT.into()),
                transcript_parent_conversation_id: Some("parent".into()),
                ..Default::default()
            },
        )),
    }
}

fn with_conversation_state(
    mut message: pb::AgentClientMessage,
    state: pb::ConversationStateStructure,
    blobs: Vec<pb::PreFetchedBlob>,
) -> pb::AgentClientMessage {
    if let Some(pb::agent_client_message::Message::RunRequest(request)) = message.message.as_mut() {
        request.conversation_state = Some(state);
        request.pre_fetched_blobs = blobs;
    }
    message
}

fn terminal_is_cancelled(output: &Output) -> bool {
    output
        .terminal
        .as_ref()
        .and_then(|value| value.get("error"))
        .and_then(|error| error.get("code"))
        .and_then(Value::as_str)
        == Some("canceled")
}

#[tokio::test]
async fn official_remote_child_atomically_hands_off_and_reconnects_run_sse() {
    fn shell_result(id: u32, exec_id: String, stdout: String) -> pb::AgentClientMessage {
        pb::AgentClientMessage {
            message: Some(pb::agent_client_message::Message::ExecClientMessage(
                pb::ExecClientMessage {
                    id,
                    exec_id,
                    message: Some(pb::exec_client_message::Message::ShellResult(
                        pb::ShellResult {
                            result: Some(pb::shell_result::Result::Success(pb::ShellSuccess {
                                exit_code: 0,
                                stdout,
                                ..Default::default()
                            })),
                            ..Default::default()
                        },
                    )),
                    ..Default::default()
                },
            )),
        }
    }

    let harness = harness().await;
    let request_id = "remote-official-child";
    let root = PathBuf::from("/remote/repo");
    let plan = cursor_server::worktree::Worktrees::plan(request_id, &root, true);
    let head = "b".repeat(40);
    let commands = Arc::new(Mutex::new(Vec::new()));
    let append = harness.append(
        request_id,
        0,
        child_message(
            "official-remote",
            request_id,
            "ssh://example.invalid/remote/repo",
            "remote-official-tool",
        ),
    );
    let old_stream = async {
        let response = harness.start(request_id).await;
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let mut stream = response.bytes_stream();
        let mut decoder = connect::FrameDecoder::default();
        let mut seqno = 1;
        let mut terminals = Vec::new();
        'old: while let Some(chunk) = stream.next().await {
            for (flags, payload) in decoder.push(&chunk.unwrap()).unwrap() {
                if flags & connect::END_STREAM_FLAG != 0 {
                    terminals.push(serde_json::from_slice::<Value>(&payload).unwrap());
                    break 'old;
                }
                let message = pb::AgentServerMessage::decode(payload.as_ref()).unwrap();
                let Some(pb::agent_server_message::Message::ExecServerMessage(exec)) =
                    message.message
                else {
                    continue;
                };
                let Some(pb::exec_server_message::Message::ShellArgs(args)) = exec.message else {
                    continue;
                };
                let command = args
                    .command
                    .strip_prefix("LC_ALL=C git ")
                    .unwrap()
                    .to_owned();
                commands.lock().unwrap().push(command.clone());
                let stdout = match command.as_str() {
                    "rev-parse HEAD" => format!("{head}\n"),
                    "worktree list --porcelain" => format!(
                        "worktree {}\nHEAD {}\nbranch refs/heads/{}\n\n",
                        plan.path.display(),
                        head,
                        plan.branch
                    ),
                    value if value.starts_with("for-each-ref ") => format!("{head}\n"),
                    _ => String::new(),
                };
                harness
                    .append_ok(
                        request_id,
                        seqno,
                        shell_result(exec.id, exec.exec_id, stdout),
                    )
                    .await;
                seqno += 1;
            }
        }
        terminals
    };
    let (append_response, old_terminals) = tokio::join!(append, old_stream);
    assert_eq!(append_response.status(), reqwest::StatusCode::OK);
    assert_eq!(old_terminals.len(), 1);
    assert_eq!(
        old_terminals[0]
            .get("error")
            .and_then(|error| error.get("code"))
            .and_then(Value::as_str),
        Some("unavailable")
    );
    assert!(harness.registry.is_official(request_id).await);
    assert!(harness.registry.local(request_id).await.is_none());

    let response = harness.start(request_id).await;
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let mut stream = response.bytes_stream();
    let mut decoder = connect::FrameDecoder::default();
    let mut text = Vec::new();
    let mut terminals = 0;
    while let Some(chunk) = stream.next().await {
        for (flags, payload) in decoder.push(&chunk.unwrap()).unwrap() {
            if flags & connect::END_STREAM_FLAG != 0 {
                terminals += 1;
                continue;
            }
            let message = pb::AgentServerMessage::decode(payload.as_ref()).unwrap();
            if let Some(pb::agent_server_message::Message::InteractionUpdate(update)) =
                message.message
            {
                if let Some(pb::interaction_update::Message::TextDelta(delta)) = update.message {
                    text.push(delta.text);
                }
            }
        }
    }
    assert_eq!(text, ["official-first", "official-second"]);
    assert_eq!(terminals, 1);
    let commands = commands.lock().unwrap();
    for expected in [
        "worktree add",
        "worktree list --porcelain",
        "rev-parse HEAD",
    ] {
        assert!(commands.iter().any(|command| command.starts_with(expected)));
    }
}

#[tokio::test]
async fn active_local_to_official_to_local_reopens_and_adopts_the_session() {
    tokio::time::timeout(Duration::from_secs(15), async {
        let harness = harness().await;
        let old = "request-triple-local";
        harness
            .append_ok(old, 0, harness.run_message(&harness.model_a.model_hash))
            .await;
        let old_response = harness.start(old).await;
        assert_eq!(old_response.status(), reqwest::StatusCode::OK);
        let partial = drive(&harness, old, old_response, Some("first".len())).await;
        assert_eq!(partial.text, "first");

        // Active Local → Official: the old turn is settled and its hosted session
        // is closed before the rewrite.
        let official = "request-triple-official";
        let (_, old_terminal) = tokio::join!(
            harness.append_ok(official, 0, harness.run_message("official-triple")),
            resume_output(&harness, old, partial),
        );
        wait_for_bodies(&harness, 1).await;
        assert!(
            terminal_is_cancelled(&old_terminal),
            "old Local terminal: {:?}",
            old_terminal.terminal
        );

        // Keep the Official source active for the return trip.
        let official_response = harness.start(official).await;
        assert_eq!(official_response.status(), reqwest::StatusCode::OK);
        tokio::time::timeout(Duration::from_secs(5), async {
            while !harness.registry.official_busy(official).await {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("official source becomes active");

        let back = "request-triple-local-again";
        let (state, blobs) = cancellation_state(official);
        let mut blob_map = HashMap::new();
        for blob in &blobs {
            blob_map.insert(
                blob.id
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<String>(),
                blob.value.clone(),
            );
        }
        let message = with_conversation_state(
            harness.run_message(&harness.model_b.model_hash),
            state,
            blobs,
        );
        // The reconcile barrier fetches the client's canonical closure over the
        // target request's KV channel, exactly like a real client reconnect.
        let append = harness.append(back, 0, message);
        let drive_future = async {
            tokio::time::timeout(Duration::from_secs(10), async {
                while harness.registry.local(back).await.is_none() {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            })
            .await
            .expect("Local pre-dispatch route");
            let response = harness.start(back).await;
            drive_with_blobs(&harness, back, response, &blob_map).await
        };
        let (append_response, output) = tokio::join!(append, drive_future);
        assert_eq!(
            append_response.status(),
            reqwest::StatusCode::OK,
            "return switch failed: {}",
            append_response.text().await.unwrap_or_default()
        );
        assert_eq!(
            output.text, "hello world",
            "terminal: {:?}",
            output.terminal
        );
        assert!(output
            .terminal
            .as_ref()
            .is_some_and(|value| value.get("error").is_none()));
        assert!(
            output.checkpoint_updates > 0,
            "the reopened session must write its new checkpoint"
        );
        let route = harness
            .store
            .conversation_route("conversation-switch")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(route.route, cursor_server::store::RouteKind::Local);
        assert_eq!(route.model_selection.id(), harness.model_b.model_hash);
        assert!(
            harness
                .registry
                .switches()
                .state("conversation-switch")
                .is_none(),
            "a completed return leaves no retry gate"
        );
    })
    .await
    .expect("active switch must finish while the client serves KV");
}

#[tokio::test]
async fn official_dispatch_failure_retries_the_same_switch_and_succeeds() {
    let mut harness = harness().await;
    let first = "request-df-a";
    harness
        .append_ok(first, 0, harness.run_message("official-a"))
        .await;
    wait_for_bodies(&harness, 1).await;

    let (state, blobs) = cancellation_state(first);
    let message = with_conversation_state(harness.run_message("official-b"), state, blobs);
    let response = harness
        .append_with_upstream("request-df-b1", 0, message.clone(), "http://127.0.0.1:1")
        .await;
    assert!(
        !response.status().is_success(),
        "a failed target dispatch must fail the append"
    );
    let switch = harness
        .registry
        .switches()
        .state("conversation-switch")
        .expect("a failed dispatch keeps the switch");
    assert_eq!(
        switch.phase,
        cursor_server::cursor::switch::SwitchPhase::RetryRequired
    );
    assert_eq!(switch.ticket.revision, 1);
    let projection = harness
        .store
        .conversation_route("conversation-switch")
        .await
        .unwrap()
        .expect("the old route remains durable");
    assert_eq!(
        projection.model_selection.id(),
        "official-a",
        "an unaccepted Official target must not replace the durable model"
    );

    // Restart clears the in-memory retry gate. The old valid projection is
    // what makes the explicit target retry safe after restart.
    harness.restart().await;
    harness.append_ok("request-df-b2", 0, message).await;
    wait_for_bodies(&harness, 2).await;
    let captured = {
        let bodies = harness.official_bodies.lock().unwrap();
        official_append_body(bodies.last().expect("an Official BidiAppend body"))
    };
    assert_eq!(
        captured
            .model_details
            .as_ref()
            .map(|model| model.model_id.as_str()),
        Some("official-b")
    );
    assert!(captured
        .conversation_state
        .as_ref()
        .is_some_and(|state| !state.turns.is_empty()));
    assert!(harness
        .registry
        .switches()
        .state("conversation-switch")
        .is_none());
    assert_eq!(
        harness
            .store
            .conversation_route("conversation-switch")
            .await
            .unwrap()
            .unwrap()
            .model_selection
            .id(),
        "official-b"
    );
}

#[tokio::test]
async fn restart_then_explicit_official_switch_recovers_the_source_identity() {
    let mut harness = harness().await;
    let first = "request-restart-official-a";
    harness
        .append_ok(first, 0, harness.run_message("official-a"))
        .await;
    wait_for_bodies(&harness, 1).await;
    harness.restart().await;

    let (state, blobs) = cancellation_state(first);
    let message = with_conversation_state(harness.run_message("official-b"), state, blobs);
    let response = harness
        .append("request-restart-official-b", 0, message)
        .await;
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    assert_eq!(
        status,
        reqwest::StatusCode::OK,
        "restart switch failed: {body}"
    );
    wait_for_bodies(&harness, 2).await;
    let captured = {
        let bodies = harness.official_bodies.lock().unwrap();
        official_append_body(bodies.last().expect("an Official BidiAppend body"))
    };
    assert_eq!(
        captured
            .model_details
            .as_ref()
            .map(|model| model.model_id.as_str()),
        Some("official-b")
    );
    assert!(captured
        .conversation_state
        .as_ref()
        .is_some_and(|state| !state.turns.is_empty()));
    assert!(
        harness
            .registry
            .switches()
            .state("conversation-switch")
            .is_none(),
        "the recovered identity must not leave a retry gate"
    );
    assert_eq!(
        harness
            .store
            .conversation_route("conversation-switch")
            .await
            .unwrap()
            .unwrap()
            .model_selection
            .id(),
        "official-b"
    );
}

#[tokio::test]
async fn local_to_local_idle_reuses_the_session_without_a_cancellation() {
    let harness = harness().await;
    let first = "request-idle-local-1";
    harness
        .append_ok(first, 0, harness.run_message(&harness.model_b.model_hash))
        .await;
    assert_eq!(
        drive(&harness, first, harness.start(first).await, None)
            .await
            .text,
        "hello world"
    );

    let second = "request-idle-local-2";
    harness
        .append_ok(second, 0, harness.run_message(&harness.model_c.model_hash))
        .await;
    let output = drive(&harness, second, harness.start(second).await, None).await;
    assert_eq!(
        output.text, "hello world",
        "terminal: {:?}",
        output.terminal
    );
    assert_eq!(harness.requests.load(Ordering::SeqCst), 2);
    let calls = harness.store.llm_calls(10).await.unwrap();
    assert_eq!(calls.len(), 2);
    assert!(
        calls.iter().all(|call| call.status == "completed"),
        "an idle Local source is not cancelled: {:?}",
        calls.iter().map(|call| &call.status).collect::<Vec<_>>()
    );
    assert_eq!(
        harness
            .store
            .conversation_route("conversation-switch")
            .await
            .unwrap()
            .unwrap()
            .model_selection
            .id(),
        harness.model_c.model_hash
    );
}

fn varint(mut value: u64) -> Vec<u8> {
    let mut bytes = Vec::new();
    while value >= 0x80 {
        bytes.push((value as u8 & 0x7f) | 0x80);
        value >>= 7;
    }
    bytes.push(value as u8);
    bytes
}

#[tokio::test]
async fn same_model_official_continuation_forwards_raw_bytes_unchanged() {
    use prost::Message as _;
    let harness = harness().await;
    let first = "request-raw-official-1";
    harness
        .append_ok(first, 0, harness.run_message("official-raw"))
        .await;
    wait_for_bodies(&harness, 1).await;

    let mut message = harness.run_message("official-raw");
    if let Some(pb::agent_client_message::Message::RunRequest(request)) = message.message.as_mut() {
        let mut state = pb::ConversationStateStructure::default();
        for index in 0..2048u32 {
            let mut hash = vec![0u8; 32];
            hash[..4].copy_from_slice(&index.to_be_bytes());
            state.turns.push(hash);
        }
        state.root_prompt_messages_json = vec![br#"{"role":"user","content":"raw"}"#.to_vec()];
        request.conversation_state = Some(state);
    }
    let mut payload = message.encode_to_vec();
    // A field the 3.27 schema does not know: forwarding must keep it intact.
    payload.extend(varint((111 << 3) | 2));
    payload.extend(varint(5));
    payload.extend_from_slice(b"raw!!");
    let (response, body) = harness
        .append_body("request-raw-official-2", 0, payload)
        .await;
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    wait_for_bodies(&harness, 2).await;
    let forwarded = harness
        .official_bodies
        .lock()
        .unwrap()
        .last()
        .cloned()
        .expect("a forwarded Official append");
    assert_eq!(
        forwarded, body,
        "a same-model Official continuation must not re-encode the request"
    );
    assert!(harness
        .registry
        .switches()
        .state("conversation-switch")
        .is_none());
}

#[tokio::test]
async fn best_of_n_child_model_switch_pauses_and_resumes_the_worktree() {
    let harness = harness().await;
    let repo = repository(harness._directory.path());
    let workspace = format!("file://{}", repo.display());
    harness
        .append_ok(
            "child-switch-a",
            0,
            child_message(
                &harness.model_a.model_hash,
                "child-switch",
                &workspace,
                "tool-switch",
            ),
        )
        .await;
    let running = harness.start("child-switch-a").await;
    assert_eq!(running.status(), reqwest::StatusCode::OK);
    let partial = drive(&harness, "child-switch-a", running, Some("first".len())).await;
    assert_eq!(partial.text, "first");
    let row = harness
        .store
        .worktree("child-switch")
        .await
        .unwrap()
        .expect("the child worktree exists");
    assert_eq!(row.state(), WorktreeState::Active);
    assert_eq!(row.active_request_id.as_deref(), Some("child-switch-a"));

    let (_, old_terminal) = tokio::join!(
        harness.append_ok(
            "child-switch-b",
            0,
            child_message(
                &harness.model_b.model_hash,
                "child-switch",
                &workspace,
                "tool-switch",
            ),
        ),
        resume_output(&harness, "child-switch-a", partial)
    );
    let switched = harness
        .store
        .worktree("child-switch")
        .await
        .unwrap()
        .expect("the resumed worktree exists");
    assert_eq!(switched.state(), WorktreeState::Active);
    assert_eq!(
        switched.active_request_id.as_deref(),
        Some("child-switch-b")
    );

    let output = drive(
        &harness,
        "child-switch-b",
        harness.start("child-switch-b").await,
        None,
    )
    .await;
    assert_eq!(
        output.text, "hello world",
        "terminal: {:?}",
        output.terminal
    );
    assert!(
        terminal_is_cancelled(&old_terminal),
        "the old child turn is the cancelled source: {:?}",
        old_terminal.terminal
    );
    let route = harness
        .store
        .conversation_route("child-switch")
        .await
        .unwrap()
        .expect("the child route exists");
    assert_eq!(route.model_selection.id(), harness.model_b.model_hash);
    assert_eq!(route.subagent_kind.as_deref(), Some(BEST_OF_N_SUBAGENT));
}

#[tokio::test]
async fn missing_inner_blob_blocks_official_dispatch_and_retry_succeeds() {
    let harness = harness().await;
    let first = "request-f3-a";
    harness
        .append_ok(first, 0, harness.run_message("official-a"))
        .await;
    wait_for_bodies(&harness, 1).await;

    let (state, blobs) = cancellation_state(first);
    // Keep the turn blob only; the user message it references is missing.
    let turn_only = vec![blobs[0].clone()];
    let message =
        with_conversation_state(harness.run_message("official-b"), state.clone(), turn_only);
    let response = harness.append("request-f3-b1", 0, message).await;
    assert!(
        !response.status().is_success(),
        "an unclosed canonical history must not reach Official"
    );
    assert_eq!(
        harness.official_bodies.lock().unwrap().len(),
        1,
        "nothing may be forwarded before the closure is complete"
    );
    assert_eq!(
        harness
            .registry
            .switches()
            .state("conversation-switch")
            .map(|state| state.phase),
        Some(cursor_server::cursor::switch::SwitchPhase::RetryRequired)
    );

    let retry = with_conversation_state(harness.run_message("official-b"), state, blobs);
    harness.append_ok("request-f3-b2", 0, retry).await;
    wait_for_bodies(&harness, 2).await;
    let captured = {
        let bodies = harness.official_bodies.lock().unwrap();
        official_append_body(bodies.last().expect("an Official BidiAppend body"))
    };
    assert_eq!(
        captured
            .model_details
            .as_ref()
            .map(|model| model.model_id.as_str()),
        Some("official-b")
    );
    for blob in &captured.pre_fetched_blobs {
        use sha2::Digest;
        assert_eq!(blob.id, sha2::Sha256::digest(&blob.value).to_vec());
    }
}
