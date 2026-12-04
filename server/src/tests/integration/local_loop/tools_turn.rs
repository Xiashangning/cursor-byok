//! Real-Node tool, interaction, and client-Exec turns.
//!
//! The provider is a scripted local HTTP SSE server; the Cursor client is a
//! small HTTP/1.1 driver. The Node runtime, serveRun, hosted session, resource
//! lease, frame protocol, Rust transport, search backend, OutputHub, and Calls
//! store are the production implementations.

use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use axum::{
    extract::State, http::header, response::IntoResponse, routing::get, routing::post, Router,
};
use bytes::Buf;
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
        agent_tools::{AgentTools, WebTool, WebTools},
        bridge::{Bridge, ExecEvent},
        inference::InferenceService,
        LocalLoop, Options as LocalLoopOptions,
    },
    network::NetworkClients,
    plugin::{PluginRegistry, PluginRuntime},
    provider::ProviderRouter,
    search::{HtmlEngine, WebFetch, WebSearch},
    store::Store,
};
use futures_util::StreamExt;
use prost::Message;

use super::support;

const PROMPT_TEXT: &str = "use the requested tool";
const TOOL_RESULT_TEXT: &str = "tool result accepted";
const TASK_PROMPT: &str = "Client tool client child prompt";
const TASK_SUCCESS: &str = "Client tool client child finished";
const TASK_ERROR: &str = "Client tool client child failed";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Script {
    WebSearch,
    WebFetch,
    Read,
    AskQuestion,
    Shell,
    Task,
    TaskError,
}

struct Harness {
    _directory: tempfile::TempDir,
    script: Script,
    model_hash: String,
    store: Store,
    address: std::net::SocketAddr,
    provider_requests: Arc<Mutex<Vec<serde_json::Value>>>,
    search_hits: Arc<AtomicUsize>,
    tool_started: Option<Arc<tokio::sync::Notify>>,
    bridge: Bridge,
    registry: TransportRegistry,
    disconnect_on_tool: bool,
    retain_second_sse: bool,
    second_sse: Mutex<Option<reqwest::Response>>,
    shutdown_on_shell: bool,
    shutdown_task: Mutex<Option<tokio::task::JoinHandle<cursor_server::Result<()>>>>,
    exec_events: tokio::sync::Mutex<tokio::sync::mpsc::Receiver<ExecEvent>>,
    server: tokio::task::JoinHandle<()>,
    provider_server: tokio::task::JoinHandle<()>,
    search_server: tokio::task::JoinHandle<()>,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.server.abort();
        self.provider_server.abort();
        self.search_server.abort();
    }
}

#[derive(Clone)]
struct ProviderState {
    script: Script,
    requests: Arc<Mutex<Vec<serde_json::Value>>>,
}

async fn provider_chat(
    State(state): State<ProviderState>,
    body: String,
) -> axum::response::Response {
    let value: serde_json::Value = serde_json::from_str(&body).unwrap_or(serde_json::Value::Null);
    let tool_result = value
        .get("messages")
        .and_then(serde_json::Value::as_array)
        .and_then(|messages| messages.last())
        .and_then(|message| message.get("role"))
        .and_then(serde_json::Value::as_str)
        == Some("tool");
    state.requests.lock().unwrap().push(value);
    let payload = if tool_result {
        text_sse(TOOL_RESULT_TEXT)
    } else {
        tool_call_sse(state.script)
    };
    ([(header::CONTENT_TYPE, "text/event-stream")], payload).into_response()
}

fn text_sse(text: &str) -> String {
    format!(
        "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{text}\"}},\"finish_reason\":\"stop\"}}],\
\"usage\":{{\"prompt_tokens\":11,\"completion_tokens\":7,\"total_tokens\":18}}}}\n\ndata: [DONE]\n\n"
    )
}

fn tool_call_sse(script: Script) -> String {
    let (name, args) = match script {
        Script::WebSearch => ("WebSearch", r#"{"search_term":"cursor local loop"}"#),
        Script::WebFetch => ("WebFetch", r#"{"url":"http://127.0.0.1:9/private"}"#),
        Script::Read => ("ReadFile", r#"{"path":"/tmp/client-tools-fixture.txt"}"#),
        Script::Shell => (
            "Shell",
            r#"{"command":"echo client-tools","working_directory":"/tmp"}"#,
        ),
        Script::Task | Script::TaskError => (
            "Subagent",
            r#"{"description":"Client tool client child","prompt":"Client tool client child prompt","subagent_type":"generalPurpose"}"#,
        ),
        Script::AskQuestion => (
            "AskQuestion",
            r#"{"title":"Need input","questions":[{"id":"q1","prompt":"Continue?","options":[{"id":"yes","label":"Yes"},{"id":"no","label":"No"}]}]}"#,
        ),
    };
    format!(
        "data: {{\"choices\":[{{\"delta\":{{\"tool_calls\":[{{\"index\":0,\"id\":\"call-1\",\
\"type\":\"function\",\"function\":{{\"name\":\"{name}\",\"arguments\":{}}}}}]}},\
\"finish_reason\":\"tool_calls\"}}]}}\n\ndata: [DONE]\n\n",
        serde_json::to_string(args).unwrap()
    )
}

async fn search_fixture(State(hits): State<Arc<AtomicUsize>>) -> &'static str {
    hits.fetch_add(1, Ordering::SeqCst);
    "<html><body>\
     <div class=\"result\"><h2>Local loop docs</h2>\
     <a href=\"https://example.com/local-loop\">https://example.com/local-loop</a>\
     <p>Deterministic Client tool search result</p></div>\
     </body></html>"
}

async fn harness(script: Script) -> Harness {
    harness_with_tools(script, None, None).await
}

async fn harness_with_tools(
    script: Script,
    tools_override: Option<Arc<dyn AgentTools>>,
    tool_started: Option<Arc<tokio::sync::Notify>>,
) -> Harness {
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
    let provider_requests = Arc::new(Mutex::new(Vec::new()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider_address = listener.local_addr().unwrap();
    let provider_worker = Arc::clone(&provider_requests);
    let provider_server = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new()
                .route("/v1/chat/completions", post(provider_chat))
                .with_state(ProviderState {
                    script,
                    requests: provider_worker,
                }),
        )
        .await
        .unwrap();
    });
    let search_hits = Arc::new(AtomicUsize::new(0));
    let search_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let search_address = search_listener.local_addr().unwrap();
    let search_worker = Arc::clone(&search_hits);
    let search_server = tokio::spawn(async move {
        axum::serve(
            search_listener,
            Router::new()
                .route("/search", get(search_fixture))
                .with_state(search_worker),
        )
        .await
        .unwrap();
    });
    let model = store
        .create_model(&support::openai_model_input("byok-model", None))
        .await
        .unwrap();
    let model_hash = model.model_hash.clone();
    let mut input = model.into_input();
    input.base_url = format!("http://{provider_address}/v1/chat/completions");
    input.use_full_url = true;
    let model_hash = store
        .update_model(&model_hash, &input)
        .await
        .unwrap()
        .model_hash;

    let data_dir = directory.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let local_loop = LocalLoop::new(LocalLoopOptions::new(
        data_dir,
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
    let provider = Arc::new(ProviderRouter::new(
        store.clone(),
        plugins.clone(),
        clients.clone(),
        Duration::from_secs(30),
        Duration::from_secs(30),
    ));
    let inference = Arc::new(InferenceService::new(store.clone(), provider.clone()));
    let engine = HtmlEngine::new(
        "fixture",
        format!("http://{search_address}/search?q={{query}}"),
        "div.result",
        "h2",
        "a",
        "p",
    );
    let tools = Arc::new(WebTools::with_backends(
        WebSearch::with_engines([engine]),
        WebFetch::built_in(),
    ));
    let bridge = Bridge::new(
        local_loop,
        "byok".into(),
        inference,
        tools_override.unwrap_or(tools),
    );
    let exec_events = bridge.subscribe_exec();
    let registry = TransportRegistry::new(store.clone(), Some(plugins), bridge.clone(), provider);
    let app = cursor::router_with_proxy(
        registry.clone(),
        cursor::proxy::CursorProxy::for_test(clients, "http://127.0.0.1:1".into()),
        KnowledgeService::with_root(directory.path().join("rules")).unwrap(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    Harness {
        _directory: directory,
        script,
        model_hash,
        store,
        address,
        provider_requests,
        search_hits,
        tool_started,
        bridge,
        registry,
        disconnect_on_tool: false,
        retain_second_sse: false,
        second_sse: Mutex::new(None),
        shutdown_on_shell: false,
        shutdown_task: Mutex::new(None),
        exec_events: tokio::sync::Mutex::new(exec_events),
        server,
        provider_server,
        search_server,
    }
}

impl Harness {
    fn client(&self) -> reqwest::Client {
        reqwest::Client::builder().no_proxy().build().unwrap()
    }

    async fn append(&self, request_id: &str, seqno: i64, message: pb::AgentClientMessage) {
        let append = ai::BidiAppendRequest {
            request_id: Some(ai::BidiRequestId {
                request_id: request_id.into(),
            }),
            append_seqno: seqno,
            data: String::new(),
            data_binary: message.encode_to_vec(),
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

    async fn exec_events(&self) -> Vec<ExecEvent> {
        let mut receiver = self.exec_events.lock().await;
        let mut events = Vec::new();
        while let Ok(event) = receiver.try_recv() {
            events.push(event);
        }
        events
    }
}

fn run_message(model: &str, message_id: &str) -> pb::AgentClientMessage {
    pb::AgentClientMessage {
        message: Some(pb::agent_client_message::Message::RunRequest(
            pb::AgentRunRequest {
                conversation_id: Some("conversation-client-tools".into()),
                conversation_state: Some(pb::ConversationStateStructure::default()),
                action: Some(pb::ConversationAction {
                    action: Some(pb::conversation_action::Action::UserMessageAction(
                        pb::UserMessageAction {
                            user_message: Some(pb::UserMessage {
                                text: PROMPT_TEXT.into(),
                                message_id: message_id.into(),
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AskAnswer {
    Accept,
    Reject,
    Cancel,
}

#[derive(Default)]
struct TurnOutput {
    text: String,
    terminal: Option<serde_json::Value>,
    interactions: usize,
    execs: usize,
    search_approved: usize,
    subagent_server_wire: Vec<Vec<u8>>,
    subagent_client_wire: Vec<Vec<u8>>,
}

fn approved_search(id: u32) -> pb::AgentClientMessage {
    pb::AgentClientMessage {
        message: Some(pb::agent_client_message::Message::InteractionResponse(
            pb::InteractionResponse {
                id,
                result: Some(pb::interaction_response::Result::WebSearchRequestResponse(
                    pb::WebSearchRequestResponse {
                        result: Some(pb::web_search_request_response::Result::Approved(
                            pb::web_search_request_response::Approved {},
                        )),
                    },
                )),
            },
        )),
    }
}

fn approved_fetch(id: u32) -> pb::AgentClientMessage {
    pb::AgentClientMessage {
        message: Some(pb::agent_client_message::Message::InteractionResponse(
            pb::InteractionResponse {
                id,
                result: Some(pb::interaction_response::Result::WebFetchRequestResponse(
                    pb::WebFetchRequestResponse {
                        result: Some(pb::web_fetch_request_response::Result::Approved(
                            pb::web_fetch_request_response::Approved {},
                        )),
                    },
                )),
            },
        )),
    }
}

fn ask_question(id: u32, answer: AskAnswer) -> pb::AgentClientMessage {
    let result = match answer {
        AskAnswer::Accept => pb::ask_question_result::Result::Success(pb::AskQuestionSuccess {
            answers: vec![pb::ask_question_success::Answer {
                question_id: "q1".into(),
                selected_option_ids: vec!["yes".into()],
                freeform_text: String::new(),
            }],
        }),
        AskAnswer::Reject => pb::ask_question_result::Result::Rejected(pb::AskQuestionRejected {
            reason: "user rejected".into(),
        }),
        AskAnswer::Cancel => unreachable!("cancel is driven by run_cancel"),
    };
    pb::AgentClientMessage {
        message: Some(pb::agent_client_message::Message::InteractionResponse(
            pb::InteractionResponse {
                id,
                result: Some(
                    pb::interaction_response::Result::AskQuestionInteractionResponse(
                        pb::AskQuestionInteractionResponse {
                            result: Some(pb::AskQuestionResult {
                                result: Some(result),
                            }),
                        },
                    ),
                ),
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

fn read_result(id: u32, exec_id: &str) -> pb::AgentClientMessage {
    pb::AgentClientMessage {
        message: Some(pb::agent_client_message::Message::ExecClientMessage(
            pb::ExecClientMessage {
                id,
                exec_id: exec_id.into(),
                message: Some(pb::exec_client_message::Message::ReadResult(
                    pb::ReadResult {
                        result: Some(pb::read_result::Result::Success(pb::ReadSuccess {
                            path: "/tmp/client-tools-fixture.txt".into(),
                            total_lines: 1,
                            file_size: 20,
                            truncated: false,
                            output_blob_id: None,
                            range_applied: false,
                            sha256: None,
                            size_bytes: None,
                            output: Some(pb::read_success::Output::Content(
                                "Client tool fixture content".into(),
                            )),
                        })),
                    },
                )),
                ..Default::default()
            },
        )),
    }
}

fn subagent_result(id: u32, exec_id: &str, success: bool) -> pb::AgentClientMessage {
    let result = if success {
        pb::subagent_result::Result::Success(pb::SubagentSuccess {
            agent_id: "client-child-1".into(),
            final_message: Some(TASK_SUCCESS.into()),
            tool_call_count: 2,
            background_reason: pb::SubagentBackgroundReason::Unspecified as i32,
            transcript_path: Some("/tmp/client-child-1.jsonl".into()),
        })
    } else {
        pb::subagent_result::Result::Error(pb::SubagentError {
            agent_id: Some("client-child-1".into()),
            error: TASK_ERROR.into(),
        })
    };
    pb::AgentClientMessage {
        message: Some(pb::agent_client_message::Message::ExecClientMessage(
            pb::ExecClientMessage {
                id,
                exec_id: exec_id.into(),
                message: Some(pb::exec_client_message::Message::SubagentResult(
                    pb::SubagentResult {
                        result: Some(result),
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

async fn drive_turn(
    harness: &Harness,
    request_id: &str,
    _turn_id: &str,
    ask: Option<AskAnswer>,
    shell_abort: bool,
) -> TurnOutput {
    harness
        .append(request_id, 0, run_message(&harness.model_hash, request_id))
        .await;
    let response = harness.start_turn(request_id).await;
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let mut stream = response.bytes_stream();
    let mut decoder = connect::FrameDecoder::default();
    let mut seqno = 1i64;
    let mut output = TurnOutput::default();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.unwrap();
        for (flags, payload) in decoder.push(&chunk).unwrap() {
            if flags & connect::END_STREAM_FLAG != 0 {
                output.terminal = Some(if payload.is_empty() {
                    serde_json::json!({})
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
                    }
                }
                Some(pb::agent_server_message::Message::InteractionQuery(query)) => {
                    output.interactions += 1;
                    let response = match query.query {
                        Some(pb::interaction_query::Query::WebSearchRequestQuery(_)) => {
                            output.search_approved += 1;
                            approved_search(query.id)
                        }
                        Some(pb::interaction_query::Query::WebFetchRequestQuery(_)) => {
                            approved_fetch(query.id)
                        }
                        Some(pb::interaction_query::Query::AskQuestionInteractionQuery(_)) => {
                            let answer = ask.unwrap_or(AskAnswer::Accept);
                            if answer == AskAnswer::Cancel {
                                harness.append(request_id, seqno, cancel_message()).await;
                                seqno += 1;
                                continue;
                            }
                            ask_question(query.id, answer)
                        }
                        other => panic!("unexpected interaction query: {other:?}"),
                    };
                    harness.append(request_id, seqno, response).await;
                    seqno += 1;
                    if let Some(started) = &harness.tool_started {
                        started.notified().await;
                        if harness.disconnect_on_tool {
                            if harness.retain_second_sse {
                                let response = harness.start_turn(request_id).await;
                                *harness.second_sse.lock().unwrap() = Some(response);
                            }
                            return output;
                        }
                        harness.append(request_id, seqno, cancel_message()).await;
                        seqno += 1;
                    }
                }
                Some(pb::agent_server_message::Message::ExecServerMessage(exec)) => {
                    output.execs += 1;
                    let response = match exec.message {
                        Some(pb::exec_server_message::Message::RequestContextArgs(_)) => {
                            request_context_result(exec.id)
                        }
                        Some(pb::exec_server_message::Message::ReadArgs(_)) => {
                            read_result(exec.id, &exec.exec_id)
                        }
                        Some(pb::exec_server_message::Message::SubagentArgs(_)) => {
                            output.subagent_server_wire.push(payload.to_vec());
                            let response = subagent_result(
                                exec.id,
                                &exec.exec_id,
                                harness.script != Script::TaskError,
                            );
                            output.subagent_client_wire.push(response.encode_to_vec());
                            response
                        }
                        Some(pb::exec_server_message::Message::ShellArgs(_))
                        | Some(pb::exec_server_message::Message::ShellStreamArgs(_)) => {
                            if harness.disconnect_on_tool {
                                return output;
                            }
                            if harness.shutdown_on_shell {
                                let bridge = harness.bridge.clone();
                                *harness.shutdown_task.lock().unwrap() =
                                    Some(tokio::spawn(async move { bridge.shutdown().await }));
                                continue;
                            }
                            if shell_abort {
                                harness.append(request_id, seqno, cancel_message()).await;
                                seqno += 1;
                                continue;
                            }
                            pb::AgentClientMessage {
                                message: Some(
                                    pb::agent_client_message::Message::ExecClientControlMessage(
                                        pb::ExecClientControlMessage {
                                            message: Some(
                                                pb::exec_client_control_message::Message::StreamClose(
                                                    pb::ExecClientStreamClose { id: exec.id },
                                                ),
                                            ),
                                        },
                                    ),
                                ),
                            }
                        }
                        other => panic!("unexpected exec args: {other:?}"),
                    };
                    harness.append(request_id, seqno, response).await;
                    seqno += 1;
                }
                Some(pb::agent_server_message::Message::ExecServerControlMessage(control)) => {
                    if let Some(pb::exec_server_control_message::Message::Abort(abort)) =
                        control.message
                    {
                        let response = pb::AgentClientMessage {
                            message: Some(
                                pb::agent_client_message::Message::ExecClientControlMessage(
                                    pb::ExecClientControlMessage {
                                        message: Some(
                                            pb::exec_client_control_message::Message::StreamClose(
                                                pb::ExecClientStreamClose { id: abort.id },
                                            ),
                                        ),
                                    },
                                ),
                            ),
                        };
                        harness.append(request_id, seqno, response).await;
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

fn completed(output: &TurnOutput) -> bool {
    output
        .terminal
        .as_ref()
        .is_some_and(|value| value.get("error").is_none())
}

fn last_provider_request(harness: &Harness) -> serde_json::Value {
    harness
        .provider_requests
        .lock()
        .unwrap()
        .last()
        .cloned()
        .expect("provider was called")
}

fn message_field(wire: &[u8], wanted: u32) -> Vec<u8> {
    let mut remaining = wire;
    while remaining.has_remaining() {
        let (field, wire_type) = prost::encoding::decode_key(&mut remaining).unwrap();
        if field == wanted {
            assert_eq!(wire_type, prost::encoding::WireType::LengthDelimited);
            let length = prost::encoding::decode_varint(&mut remaining).unwrap() as usize;
            assert!(remaining.remaining() >= length);
            return remaining[..length].to_vec();
        }
        prost::encoding::skip_field(
            wire_type,
            field,
            &mut remaining,
            prost::encoding::DecodeContext::default(),
        )
        .unwrap();
    }
    panic!("missing protobuf field {wanted}");
}

fn assert_subagent_tag_28(wire: &[u8]) {
    let mut remaining = wire;
    let mut tags = Vec::new();
    while remaining.has_remaining() {
        let (field, wire_type) = prost::encoding::decode_key(&mut remaining).unwrap();
        tags.push(field);
        if field == 28 {
            assert_eq!(wire_type, prost::encoding::WireType::LengthDelimited);
        }
        prost::encoding::skip_field(
            wire_type,
            field,
            &mut remaining,
            prost::encoding::DecodeContext::default(),
        )
        .unwrap();
    }
    assert_eq!(tags.into_iter().filter(|field| *field == 28).count(), 1);
}

fn decode_subagent_server(wire: &[u8]) -> pb::ExecServerMessage {
    let message = pb::AgentServerMessage::decode(wire).unwrap();
    assert!(matches!(
        message.message,
        Some(pb::agent_server_message::Message::ExecServerMessage(_))
    ));
    // AgentServerMessage.exec_server_message is field 2; its original nested
    // bytes must carry SubagentArgs as field 28, not merely decode to a similar
    // value after a test-side reserialization.
    let exec_wire = message_field(wire, 2);
    assert_subagent_tag_28(&exec_wire);
    let exec = pb::ExecServerMessage::decode(exec_wire.as_slice()).unwrap();
    exec
}

fn decode_subagent_client(wire: &[u8]) -> pb::ExecClientMessage {
    let message = pb::AgentClientMessage::decode(wire).unwrap();
    assert!(matches!(
        message.message,
        Some(pb::agent_client_message::Message::ExecClientMessage(_))
    ));
    let exec_wire = message_field(wire, 2);
    assert_subagent_tag_28(&exec_wire);
    let exec = pb::ExecClientMessage::decode(exec_wire.as_slice()).unwrap();
    exec
}

async fn assert_task_round_trip(script: Script, request_id: &str) {
    let harness = harness(script).await;
    let output = drive_turn(&harness, request_id, "turn-task", None, false).await;
    assert!(completed(&output), "{:?}", output.terminal);
    assert_eq!(output.text, TOOL_RESULT_TEXT);
    assert_eq!(output.subagent_server_wire.len(), 1);
    assert_eq!(output.subagent_client_wire.len(), 1);

    let server = decode_subagent_server(&output.subagent_server_wire[0]);
    let expected_server = server.clone();
    assert!(server.id > 0);
    assert!(server.span_context.is_some());
    assert_eq!(server.accept_hook_additional_contexts, Some(false));
    let Some(pb::exec_server_message::Message::SubagentArgs(args)) = server.message else {
        panic!("expected subagent args")
    };
    assert_eq!(args.tool_call_id, "call-1");
    assert_eq!(args.subagent_type, "generalPurpose");
    assert_eq!(args.model_id, harness.model_hash);
    assert_eq!(args.prompt, TASK_PROMPT);
    assert!(!args.readonly);
    assert_eq!(
        args.parent_conversation_id.as_deref(),
        Some("conversation-client-tools")
    );
    assert_eq!(
        args.environment,
        pb::SubagentExecutionEnvironment::Local as i32
    );
    assert!(args.resume_agent_id.is_none());

    let client = decode_subagent_client(&output.subagent_client_wire[0]);
    let expected_client = client.clone();
    assert_eq!(client.id, server.id);
    assert_eq!(client.exec_id, server.exec_id);
    let Some(pb::exec_client_message::Message::SubagentResult(result)) = client.message else {
        panic!("expected subagent result")
    };
    match (script, result.result) {
        (Script::Task, Some(pb::subagent_result::Result::Success(success))) => {
            assert_eq!(success.agent_id, "client-child-1");
            assert_eq!(success.final_message.as_deref(), Some(TASK_SUCCESS));
            assert_eq!(success.tool_call_count, 2);
            assert_eq!(
                success.transcript_path.as_deref(),
                Some("/tmp/client-child-1.jsonl")
            );
        }
        (Script::TaskError, Some(pb::subagent_result::Result::Error(error))) => {
            assert_eq!(error.agent_id.as_deref(), Some("client-child-1"));
            assert_eq!(error.error, TASK_ERROR);
        }
        other => panic!("unexpected subagent outcome: {other:?}"),
    }

    let task_events = harness
        .exec_events()
        .await
        .into_iter()
        .filter(|event| match event.direction.as_str() {
            "to_client" => pb::AgentServerMessage::decode(event.data.as_slice())
                .ok()
                .and_then(|message| message.message)
                .is_some_and(|message| {
                    matches!(
                        message,
                        pb::agent_server_message::Message::ExecServerMessage(
                            pb::ExecServerMessage {
                                message: Some(pb::exec_server_message::Message::SubagentArgs(_)),
                                ..
                            }
                        )
                    )
                }),
            "from_client" => pb::AgentClientMessage::decode(event.data.as_slice())
                .ok()
                .and_then(|message| message.message)
                .is_some_and(|message| {
                    matches!(
                        message,
                        pb::agent_client_message::Message::ExecClientMessage(
                            pb::ExecClientMessage {
                                message: Some(pb::exec_client_message::Message::SubagentResult(_)),
                                ..
                            }
                        )
                    )
                }),
            _ => false,
        })
        .collect::<Vec<_>>();
    assert_eq!(task_events.len(), 2);
    assert_eq!(task_events[0].direction, "to_client");
    assert_eq!(
        decode_subagent_server(&task_events[0].data),
        expected_server
    );
    assert_eq!(task_events[1].direction, "from_client");
    assert_eq!(
        decode_subagent_client(&task_events[1].data),
        expected_client
    );
    assert!(!task_events[0].turn_id.is_empty());
    for event in &task_events {
        assert_eq!(event.session_id, "conversation-client-tools");
        assert_eq!(event.request_id, request_id);
        assert_eq!(event.turn_id, task_events[0].turn_id);
    }

    let requests = harness.provider_requests.lock().unwrap();
    assert_eq!(requests.len(), 2, "only the two parent model calls");
    assert!(!requests.iter().any(|request| request
        .to_string()
        .contains("managed local loop does not build in-process child AgentConfig")));
    let tool_message = requests[1]["messages"].as_array().unwrap().last().unwrap();
    assert_eq!(tool_message["role"], "tool");
    let content = tool_message["content"].to_string();
    let expected = if script == Script::Task {
        TASK_SUCCESS
    } else {
        TASK_ERROR
    };
    assert!(content.contains(expected), "{content}");
}

#[tokio::test]
async fn task_uses_client_subagent_exec_and_returns_success_to_the_parent_model() {
    assert_task_round_trip(Script::Task, "request-task-success").await;
}

#[tokio::test]
async fn task_client_subagent_error_returns_to_the_parent_model_without_a_child_run() {
    assert_task_round_trip(Script::TaskError, "request-task-error").await;
}

#[tokio::test]
async fn web_search_tool_runs_through_rust_search_and_returns_to_the_model() {
    let harness = harness(Script::WebSearch).await;
    let output = drive_turn(
        &harness,
        "request-web-search",
        "turn-web-search",
        None,
        false,
    )
    .await;
    assert!(completed(&output), "{:?}", output.terminal);
    assert_eq!(output.text, TOOL_RESULT_TEXT);
    assert_eq!(harness.search_hits.load(Ordering::SeqCst), 1);
    assert_eq!(harness.provider_requests.lock().unwrap().len(), 2);
    let last = last_provider_request(&harness);
    let tool_message = last["messages"].as_array().unwrap().last().unwrap();
    assert_eq!(tool_message["role"], "tool");
    let content = tool_message["content"].to_string();
    assert!(
        content.contains("https://example.com/local-loop"),
        "{content}"
    );
    assert!(
        content.contains("Deterministic Client tool search result"),
        "{content}"
    );
}

#[tokio::test]
async fn web_fetch_private_url_is_rejected_before_any_network_call() {
    let harness = harness(Script::WebFetch).await;
    let output = drive_turn(&harness, "request-web-fetch", "turn-web-fetch", None, false).await;
    assert!(completed(&output), "{:?}", output.terminal);
    assert_eq!(output.text, TOOL_RESULT_TEXT);
    assert_eq!(harness.provider_requests.lock().unwrap().len(), 2);
    let last = last_provider_request(&harness);
    let tool_message = last["messages"].as_array().unwrap().last().unwrap();
    assert_eq!(tool_message["role"], "tool");
    let content = tool_message["content"].to_string();
    assert!(content.contains("localhost"), "{content}");
}

#[tokio::test]
async fn client_exec_read_round_trips_to_the_next_model_turn() {
    let harness = harness(Script::Read).await;
    let output = drive_turn(&harness, "request-read", "turn-read", None, false).await;
    assert!(completed(&output), "{:?}", output.terminal);
    assert_eq!(output.text, TOOL_RESULT_TEXT);
    assert!(output.execs >= 2, "request-context plus read exec");
    let last = last_provider_request(&harness);
    let tool_message = last["messages"].as_array().unwrap().last().unwrap();
    assert_eq!(tool_message["role"], "tool");
    assert!(
        tool_message["content"]
            .to_string()
            .contains("Client tool fixture content"),
        "{}",
        tool_message["content"]
    );
    let calls = last["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "assistant")
        .flat_map(|message| message["tool_calls"].as_array().into_iter().flatten())
        .collect::<Vec<_>>();
    assert_eq!(
        calls.len(),
        1,
        "argument deltas must not create a phantom call: {calls:?}"
    );
    assert_eq!(calls[0]["id"], "call-1");
    assert_eq!(calls[0]["function"]["name"], "ReadFile");
}

#[tokio::test]
async fn ask_question_accept_and_reject_reach_the_model() {
    for (answer, suffix) in [(AskAnswer::Accept, "accept"), (AskAnswer::Reject, "reject")] {
        let harness = harness(Script::AskQuestion).await;
        let request = format!("request-ask-{suffix}");
        let turn = format!("turn-ask-{suffix}");
        let output = drive_turn(&harness, &request, &turn, Some(answer), false).await;
        assert!(completed(&output), "{:?}", output.terminal);
        assert_eq!(output.text, TOOL_RESULT_TEXT);
        assert_eq!(output.interactions, 1);
        assert_eq!(harness.provider_requests.lock().unwrap().len(), 2);
        let last = last_provider_request(&harness);
        let tool_message = last["messages"].as_array().unwrap().last().unwrap();
        assert_eq!(tool_message["role"], "tool");
        let content = tool_message["content"].to_string();
        if answer == AskAnswer::Accept {
            assert!(content.contains("yes"), "{content}");
        } else {
            assert!(content.contains("rejected"), "{content}");
        }
    }
}

#[tokio::test]
async fn cancelling_a_pending_ask_question_settles_the_turn_as_cancelled() {
    let harness = harness(Script::AskQuestion).await;
    let output = drive_turn(
        &harness,
        "request-ask-cancel",
        "turn-ask-cancel",
        Some(AskAnswer::Cancel),
        false,
    )
    .await;
    assert_eq!(
        terminal_code(&output),
        Some("canceled"),
        "{:?}",
        output.terminal
    );
}

#[tokio::test]
async fn shell_stream_close_is_a_client_control_event_and_the_turn_completes() {
    let harness = harness(Script::Shell).await;
    let output = drive_turn(
        &harness,
        "request-shell-close",
        "turn-shell-close",
        None,
        false,
    )
    .await;
    assert!(completed(&output), "{:?}", output.terminal);
    assert_eq!(output.text, TOOL_RESULT_TEXT);
    assert!(output.execs >= 2, "request-context plus shell exec");
    let last = last_provider_request(&harness);
    let tool_message = last["messages"].as_array().unwrap().last().unwrap();
    assert_eq!(tool_message["role"], "tool");
}

#[tokio::test]
async fn shell_abort_uses_the_server_control_and_settles_cancelled() {
    let harness = harness(Script::Shell).await;
    let output = drive_turn(
        &harness,
        "request-shell-abort",
        "turn-shell-abort",
        None,
        true,
    )
    .await;
    assert_eq!(
        terminal_code(&output),
        Some("canceled"),
        "{:?}",
        output.terminal
    );
}

#[tokio::test]
async fn two_turns_in_one_session_keep_the_session_and_its_lease() {
    let harness = harness(Script::WebSearch).await;
    let first = drive_turn(&harness, "request-multi-1", "turn-multi-1", None, false).await;
    assert!(completed(&first), "{:?}", first.terminal);
    let second = drive_turn(&harness, "request-multi-2", "turn-multi-2", None, false).await;
    assert!(completed(&second), "{:?}", second.terminal);
    assert_eq!(harness.search_hits.load(Ordering::SeqCst), 2);
    assert_eq!(harness.provider_requests.lock().unwrap().len(), 4);
    let routes = harness
        .store
        .conversation_route("conversation-client-tools")
        .await
        .unwrap()
        .expect("route exists");
    assert_eq!(routes.route, cursor_server::store::RouteKind::Local);
}

struct PendingWebTool {
    started: Arc<tokio::sync::Notify>,
    dropped: Arc<tokio::sync::Notify>,
}

impl AgentTools for PendingWebTool {
    fn run(
        &self,
        _: WebTool,
        _: Vec<u8>,
    ) -> futures_util::future::BoxFuture<'static, cursor_server::Result<Vec<u8>>> {
        struct Dropped(Arc<tokio::sync::Notify>);
        impl Drop for Dropped {
            fn drop(&mut self) {
                self.0.notify_one();
            }
        }
        let started = self.started.clone();
        let dropped = Dropped(self.dropped.clone());
        Box::pin(async move {
            let _guard = dropped;
            started.notify_one();
            std::future::pending().await
        })
    }
}

#[tokio::test]
async fn cancelling_web_search_drops_the_rust_backend_future() {
    let started = Arc::new(tokio::sync::Notify::new());
    let dropped = Arc::new(tokio::sync::Notify::new());
    let tools = Arc::new(PendingWebTool {
        started: started.clone(),
        dropped: dropped.clone(),
    });
    let harness = harness_with_tools(Script::WebSearch, Some(tools), Some(started)).await;
    let output = tokio::time::timeout(
        Duration::from_secs(15),
        drive_turn(
            &harness,
            "cancel-web-future",
            "turn-web-cancel",
            None,
            false,
        ),
    )
    .await
    .expect("cancelled tool turn must settle");
    assert_eq!(terminal_code(&output), Some("canceled"));
    tokio::time::timeout(Duration::from_secs(2), dropped.notified())
        .await
        .expect("Rust tool future remained alive after client cancellation");
}

#[tokio::test]
async fn shutdown_keeps_client_exec_channel_open_until_abort_is_acknowledged() {
    let mut harness = harness(Script::Shell).await;
    harness.shutdown_on_shell = true;
    let output = tokio::time::timeout(
        Duration::from_secs(15),
        drive_turn(&harness, "shutdown-shell", "shutdown-turn", None, false),
    )
    .await
    .expect("shutdown must drain the client tool cancellation");
    assert_eq!(terminal_code(&output), Some("canceled"));
    let shutdown = harness.shutdown_task.lock().unwrap().take().unwrap();
    tokio::time::timeout(Duration::from_secs(10), shutdown)
        .await
        .expect("Node must exit after tool acknowledgement")
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn dropping_the_last_sse_client_cancels_a_pending_web_tool_and_settles_the_run() {
    let started = Arc::new(tokio::sync::Notify::new());
    let dropped = Arc::new(tokio::sync::Notify::new());
    let tools = Arc::new(PendingWebTool {
        started: started.clone(),
        dropped: dropped.clone(),
    });
    let mut harness = harness_with_tools(Script::WebSearch, Some(tools), Some(started)).await;
    harness.disconnect_on_tool = true;
    drive_turn(
        &harness,
        "disconnected-web",
        "turn-disconnected-web",
        None,
        false,
    )
    .await;
    tokio::time::timeout(Duration::from_secs(2), dropped.notified())
        .await
        .expect("disconnected client left Rust tool future running");
    let handle = harness.registry.local("disconnected-web").await.unwrap();
    tokio::time::timeout(Duration::from_secs(8), handle.wait_terminal())
        .await
        .expect("disconnected Run never settled");
    assert!(handle.terminal().is_some());
    assert!(!handle.has_subscribers());
    let replay = harness
        .start_turn("disconnected-web")
        .await
        .bytes()
        .await
        .unwrap();
    let frames = connect::decode_frames(&replay).unwrap();
    let (_, terminal) = frames.last().unwrap();
    let terminal: serde_json::Value = serde_json::from_slice(terminal).unwrap();
    assert_eq!(terminal["error"]["code"], "canceled");
    assert_eq!(
        harness.provider_requests.lock().unwrap().len(),
        1,
        "reconnect must not repeat inference"
    );
}

#[tokio::test]
async fn disconnecting_one_sse_observer_keeps_the_other_observers_tool_alive() {
    let started = Arc::new(tokio::sync::Notify::new());
    let dropped = Arc::new(tokio::sync::Notify::new());
    let tools = Arc::new(PendingWebTool {
        started: started.clone(),
        dropped: dropped.clone(),
    });
    let mut harness = harness_with_tools(Script::WebSearch, Some(tools), Some(started)).await;
    harness.disconnect_on_tool = true;
    harness.retain_second_sse = true;
    drive_turn(&harness, "two-observers", "turn-two-observers", None, false).await;
    let handle = harness.registry.local("two-observers").await.unwrap();
    let response = harness.second_sse.lock().unwrap().take().unwrap();
    let mut stream = response.bytes_stream();
    let mut decoder = connect::FrameDecoder::default();
    let mut heartbeats = 0;
    tokio::time::timeout(Duration::from_secs(8), async {
        while heartbeats < 2 {
            let bytes = stream
                .next()
                .await
                .expect("surviving stream closed")
                .unwrap();
            for (flags, payload) in decoder.push(&bytes).unwrap() {
                assert_eq!(
                    flags & connect::END_STREAM_FLAG,
                    0,
                    "first disconnect ended the live observer"
                );
                let message = pb::AgentServerMessage::decode(payload.as_ref()).unwrap();
                if matches!(
                    message.message,
                    Some(pb::agent_server_message::Message::InteractionUpdate(
                        pb::InteractionUpdate {
                            message: Some(pb::interaction_update::Message::Heartbeat(_)),
                            ..
                        }
                    ))
                ) {
                    heartbeats += 1;
                }
            }
        }
    })
    .await
    .expect("surviving observer did not receive periodic heartbeat");
    assert!(!handle.is_terminal());
    drop(stream);
    tokio::time::timeout(Duration::from_secs(2), dropped.notified())
        .await
        .expect("last observer did not cancel its tool");
}

#[tokio::test]
async fn client_disconnection_settles_pending_shell_exec_before_shutdown() {
    let mut harness = harness(Script::Shell).await;
    harness.disconnect_on_tool = true;
    drive_turn(
        &harness,
        "disconnected-shell",
        "turn-disconnected-shell",
        None,
        false,
    )
    .await;
    let handle = harness.registry.local("disconnected-shell").await.unwrap();
    tokio::time::timeout(Duration::from_secs(8), handle.wait_terminal())
        .await
        .expect("disconnected Shell Run must settle");
    tokio::time::timeout(Duration::from_secs(3), harness.bridge.shutdown())
        .await
        .expect("the cancelled Exec must not retain the hosted session")
        .unwrap();
}
