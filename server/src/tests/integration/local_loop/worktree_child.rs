//! Best-of-n child pre-dispatch against the real Node bridge.
//!
//! The client is a small HTTP/1.1 Bidi/RunSSE driver; the provider is a local
//! SSE fixture. Rust worktree ownership, the real extracted Node runtime,
//! serveRun, hosted session, frame protocol, transport and SQLite are production
//! implementations.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use axum::{extract::State, http::header, response::IntoResponse, routing::post, Router};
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
        bridge::Bridge, inference::InferenceService, LocalLoop, Options as LocalLoopOptions,
    },
    network::NetworkClients,
    plugin::{PluginRegistry, PluginRuntime},
    provider::ProviderRouter,
    store::{Store, WorktreeState},
    worktree::{WorktreeManager, BEST_OF_N_SUBAGENT},
};
use futures_util::StreamExt;
use prost::Message;

use super::support;

const PROMPT_TEXT: &str = "best of n child";

struct Harness {
    _directory: tempfile::TempDir,
    store: Store,
    registry: TransportRegistry,
    model_hash: String,
    address: std::net::SocketAddr,
    requests: Arc<AtomicUsize>,
    server: tokio::task::JoinHandle<()>,
    provider_server: tokio::task::JoinHandle<()>,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.server.abort();
        self.provider_server.abort();
    }
}

#[derive(Clone)]
struct ProviderState {
    requests: Arc<AtomicUsize>,
}

async fn provider_chat(State(state): State<ProviderState>) -> axum::response::Response {
    state.requests.fetch_add(1, Ordering::SeqCst);
    (
        [(header::CONTENT_TYPE, "text/event-stream")],
        concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"child\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\" text\"},\"finish_reason\":\"stop\"}],",
            "\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":2,\"total_tokens\":5}}\n\n",
            "data: [DONE]\n\n",
        ),
    )
        .into_response()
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
    git(&repo, &["config", "user.email", "worktree@example.invalid"]);
    git(&repo, &["config", "user.name", "Worktree Tests"]);
    std::fs::write(repo.join("README.md"), "base\n").unwrap();
    git(&repo, &["add", "README.md"]);
    git(&repo, &["commit", "-q", "-m", "base"]);
    repo
}

async fn harness() -> Harness {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("worktree-child.db").display()
    ))
    .await
    .unwrap();
    let requests = Arc::new(AtomicUsize::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider_address = listener.local_addr().unwrap();
    let worker = Arc::clone(&requests);
    let provider_server = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new()
                .route("/v1/chat/completions", post(provider_chat))
                .with_state(ProviderState { requests: worker }),
        )
        .await
        .unwrap();
    });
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
    let bridge = Bridge::new(
        local_loop,
        "byok".into(),
        inference,
        cursor_server::local_loop::agent_tools::managed(store.clone()),
    );
    let registry = TransportRegistry::new(store.clone(), Some(plugins), bridge, provider);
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
        store,
        registry,
        model_hash,
        address,
        requests,
        server,
        provider_server,
    }
}

impl Harness {
    fn client(&self) -> reqwest::Client {
        reqwest::Client::builder().no_proxy().build().unwrap()
    }

    async fn append_status(
        &self,
        request_id: &str,
        seqno: i64,
        message: pb::AgentClientMessage,
    ) -> reqwest::StatusCode {
        self.append_status_with(&self.client(), request_id, seqno, message)
            .await
    }

    async fn append_status_with(
        &self,
        client: &reqwest::Client,
        request_id: &str,
        seqno: i64,
        message: pb::AgentClientMessage,
    ) -> reqwest::StatusCode {
        let append = ai::BidiAppendRequest {
            request_id: Some(ai::BidiRequestId {
                request_id: request_id.into(),
            }),
            append_seqno: seqno,
            data: String::new(),
            data_binary: message.encode_to_vec(),
        };
        let body = connect::encode_message(&append).unwrap();
        let response = client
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
        if !status.is_success() {
            eprintln!(
                "append {request_id} seqno {seqno} failed: {status} {}",
                response.text().await.unwrap_or_default()
            );
        }
        status
    }

    async fn start_turn_with(
        &self,
        client: &reqwest::Client,
        request_id: &str,
    ) -> reqwest::Response {
        let body = connect::encode_message(&ai::BidiRequestId {
            request_id: request_id.into(),
        })
        .unwrap();
        client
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
                                text: PROMPT_TEXT.into(),
                                message_id: "user-1".into(),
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

fn remote_shell_result(
    id: u32,
    exec_id: String,
    code: i32,
    stdout: String,
) -> pb::AgentClientMessage {
    let result = if code == 0 {
        pb::shell_result::Result::Success(pb::ShellSuccess {
            exit_code: code,
            stdout,
            ..Default::default()
        })
    } else {
        pb::shell_result::Result::Failure(pb::ShellFailure {
            exit_code: code,
            ..Default::default()
        })
    };
    pb::AgentClientMessage {
        message: Some(pb::agent_client_message::Message::ExecClientMessage(
            pb::ExecClientMessage {
                id,
                exec_id,
                message: Some(pb::exec_client_message::Message::ShellResult(
                    pb::ShellResult {
                        result: Some(result),
                        ..Default::default()
                    },
                )),
                ..Default::default()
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
                        ..Default::default()
                    },
                )),
                ..Default::default()
            },
        )),
    }
}

#[tokio::test]
async fn invalid_child_workspace_fails_before_model_dispatch() {
    let harness = harness().await;
    let plain = harness._directory.path().join("plain");
    std::fs::create_dir(&plain).unwrap();
    let workspace = format!("file://{}", plain.display());
    let status = harness
        .append_status(
            "child-invalid",
            0,
            child_message(&harness.model_hash, "child-invalid", &workspace, "tool-1"),
        )
        .await;
    assert!(!status.is_success(), "invalid workspace must not dispatch");
    assert_eq!(harness.requests.load(Ordering::SeqCst), 0);
    assert!(harness
        .store
        .worktree("child-invalid")
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn admission_rejection_removes_the_prepared_child_and_never_publishes_a_route() {
    let harness = harness().await;
    let repo = repository(harness._directory.path());
    let workspace = format!("file://{}", repo.display());
    let mut message = child_message(
        &harness.model_hash,
        "child-rejected",
        &workspace,
        "tool-rejected",
    );
    if let Some(pb::agent_client_message::Message::RunRequest(request)) = message.message.as_mut() {
        request.action = None;
    }
    let client = harness.client();
    let status = harness
        .append_status_with(&client, "child-rejected", 0, message)
        .await;
    assert_eq!(status, reqwest::StatusCode::BAD_REQUEST);
    assert_eq!(harness.requests.load(Ordering::SeqCst), 0);
    assert!(
        harness
            .store
            .worktree("child-rejected")
            .await
            .unwrap()
            .is_none(),
        "a rejected admission must abandon the prepared worktree"
    );
    assert!(harness
        .store
        .conversation_route("child-rejected")
        .await
        .unwrap()
        .is_none());
    assert!(harness.registry.local("child-rejected").await.is_none());
}

async fn run_remote_child_cancel(
    fail_cleanup: bool,
) -> (Harness, String, Vec<String>, Option<serde_json::Value>) {
    let harness = harness().await;
    // Reuse one client: per-append client setup blocks the current-thread test
    // runtime long enough for the child turn to finish before cancel arrives.
    let client = harness.client();
    let request_id = "child-remote-http";
    let conversation_id = "child-remote-http";
    let root = PathBuf::from("/remote/repo");
    let plan = cursor_server::worktree::Worktrees::plan(conversation_id, &root, true);
    let head = "a".repeat(40);
    let commands = Arc::new(Mutex::new(Vec::new()));
    let append = harness.append_status_with(
        &client,
        request_id,
        0,
        child_message(
            &harness.model_hash,
            conversation_id,
            "ssh://example.invalid/remote/repo",
            "remote-tool",
        ),
    );
    let drive = async {
        let response = harness.start_turn_with(&client, request_id).await;
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let mut stream = response.bytes_stream();
        let mut decoder = connect::FrameDecoder::default();
        let mut seqno = 1;
        let mut cancelled = false;
        let mut terminal = None;
        'output: while let Some(chunk) = stream.next().await {
            let chunk = chunk.unwrap();
            for (flags, payload) in decoder.push(&chunk).unwrap() {
                if flags & connect::END_STREAM_FLAG != 0 {
                    terminal = Some(serde_json::from_slice::<serde_json::Value>(&payload).unwrap());
                    break 'output;
                }
                let message = pb::AgentServerMessage::decode(payload.as_ref()).unwrap();
                match message.message {
                    Some(pb::agent_server_message::Message::ExecServerMessage(exec)) => {
                        match exec.message {
                            Some(pb::exec_server_message::Message::ShellArgs(args)) => {
                                let command = args
                                    .command
                                    .strip_prefix("LC_ALL=C git ")
                                    .unwrap()
                                    .to_owned();
                                commands.lock().unwrap().push(command.clone());
                                let (code, stdout) = match command.as_str() {
                                    "rev-parse HEAD" => (0, format!("{head}\n")),
                                    "worktree list --porcelain" => (
                                        0,
                                        format!(
                                            "worktree {}\nHEAD {}\nbranch refs/heads/{}\n\n",
                                            plan.path.display(),
                                            head,
                                            plan.branch
                                        ),
                                    ),
                                    value
                                        if fail_cleanup && value.starts_with("worktree remove") =>
                                    {
                                        (1, String::new())
                                    }
                                    value if value.starts_with("for-each-ref ") => {
                                        (0, format!("{head}\n"))
                                    }
                                    _ => (0, String::new()),
                                };
                                let status = harness
                                    .append_status_with(
                                        &client,
                                        request_id,
                                        seqno,
                                        remote_shell_result(exec.id, exec.exec_id, code, stdout),
                                    )
                                    .await;
                                assert_eq!(status, reqwest::StatusCode::OK);
                                seqno += 1;
                            }
                            Some(pb::exec_server_message::Message::RequestContextArgs(_)) => {
                                let status = harness
                                    .append_status_with(
                                        &client,
                                        request_id,
                                        seqno,
                                        request_context_result(exec.id),
                                    )
                                    .await;
                                assert_eq!(status, reqwest::StatusCode::OK);
                                seqno += 1;
                            }
                            _ => {}
                        }
                    }
                    Some(pb::agent_server_message::Message::KvServerMessage(kv)) => {
                        let response = match kv.message {
                            Some(pb::kv_server_message::Message::SetBlobArgs(_)) => {
                                pb::AgentClientMessage {
                                    message: Some(
                                        pb::agent_client_message::Message::KvClientMessage(
                                            pb::KvClientMessage {
                                                id: kv.id,
                                                message: Some(
                                                    pb::kv_client_message::Message::SetBlobResult(
                                                        pb::SetBlobResult { error: None },
                                                    ),
                                                ),
                                            },
                                        ),
                                    ),
                                }
                            }
                            Some(pb::kv_server_message::Message::GetBlobArgs(_)) => {
                                let blob = serde_json::to_vec(&serde_json::json!({
                                    "role": "user",
                                    "content": PROMPT_TEXT,
                                }))
                                .unwrap();
                                pb::AgentClientMessage {
                                    message: Some(
                                        pb::agent_client_message::Message::KvClientMessage(
                                            pb::KvClientMessage {
                                                id: kv.id,
                                                message: Some(
                                                    pb::kv_client_message::Message::GetBlobResult(
                                                        pb::GetBlobResult {
                                                            blob_data: Some(blob),
                                                            error: None,
                                                        },
                                                    ),
                                                ),
                                            },
                                        ),
                                    ),
                                }
                            }
                            _ => continue,
                        };
                        let status = harness
                            .append_status_with(&client, request_id, seqno, response)
                            .await;
                        assert_eq!(status, reqwest::StatusCode::OK);
                        seqno += 1;
                    }
                    Some(pb::agent_server_message::Message::InteractionUpdate(update))
                        if matches!(
                            update.message,
                            Some(pb::interaction_update::Message::TextDelta(_))
                        ) && !cancelled =>
                    {
                        cancelled = true;
                        let status = harness
                            .append_status_with(&client, request_id, seqno, cancel_message())
                            .await;
                        assert_eq!(status, reqwest::StatusCode::OK);
                        seqno += 1;
                    }
                    _ => {}
                }
            }
        }
        assert!(
            cancelled,
            "remote child ended before text: terminal={terminal:?}, commands={commands:?}"
        );
        assert_eq!(
            terminal
                .as_ref()
                .and_then(|value| value.get("error"))
                .and_then(|error| error.get("code"))
                .and_then(serde_json::Value::as_str),
            Some("canceled")
        );
        terminal
    };
    let (status, terminal) = tokio::join!(append, drive);
    assert_eq!(status, reqwest::StatusCode::OK);
    let commands = commands.lock().unwrap().clone();
    (harness, conversation_id.to_owned(), commands, terminal)
}

#[tokio::test]
async fn remote_child_prepares_and_cleans_up_through_http_bidi_and_ordered_inbox() {
    let (harness, conversation_id, commands, _terminal) = run_remote_child_cancel(false).await;
    let cleanup = tokio::time::timeout(Duration::from_secs(5), async {
        while harness
            .store
            .worktree(&conversation_id)
            .await
            .unwrap()
            .is_some()
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(
        cleanup.is_ok(),
        "remote cleanup must settle; row={:?}, commands={commands:?}",
        harness.store.worktree(&conversation_id).await.unwrap()
    );
    for expected in [
        "worktree add",
        "worktree list --porcelain",
        "status --porcelain",
        "worktree remove",
        "for-each-ref",
        "branch -D",
    ] {
        assert!(
            commands.iter().any(|command| command.starts_with(expected)),
            "missing {expected}: {commands:?}"
        );
    }
}

#[tokio::test]
async fn remote_child_cleanup_failure_retains_ownership_for_reconciliation() {
    let (harness, conversation_id, commands, terminal) = run_remote_child_cancel(true).await;
    assert_eq!(
        terminal
            .as_ref()
            .and_then(|value| value.get("error"))
            .and_then(|error| error.get("code"))
            .and_then(serde_json::Value::as_str),
        Some("canceled"),
        "cleanup failure must not change the client execution terminal"
    );
    assert!(commands
        .iter()
        .any(|command| command.starts_with("worktree remove")));
    assert!(
        !commands
            .iter()
            .any(|command| command.starts_with("branch -D")),
        "failed cleanup must stop before branch removal: {commands:?}"
    );
    let row = harness
        .store
        .worktree(&conversation_id)
        .await
        .unwrap()
        .expect("failed cleanup must retain the ownership row");
    assert_eq!(row.state(), WorktreeState::Incomplete);
    assert!(row.active_request_id.is_none());

    let manager = WorktreeManager::from_store(harness.store.clone()).unwrap();
    let report = manager.reconcile_startup().await.unwrap();
    assert_eq!(report.kept, 1);
    assert!(
        report
            .unverified
            .iter()
            .any(|entry| entry.starts_with(&conversation_id)),
        "{report:?}"
    );
    let retained = harness
        .store
        .worktree(&conversation_id)
        .await
        .unwrap()
        .expect("startup reconciliation retains the row for manual resolution");
    assert_eq!(retained.state(), WorktreeState::Incomplete);
}

#[tokio::test]
async fn local_best_of_n_child_prepares_and_settles_through_the_real_bridge() {
    let harness = harness().await;
    // Reuse one client: per-append client setup blocks the current-thread test
    // runtime long enough for the child turn to finish before cancel arrives.
    let client = harness.client();
    let repo = repository(harness._directory.path());
    let workspace = format!("file://{}", repo.display());
    let mut message = child_message(&harness.model_hash, "child-local", &workspace, "tool-1");
    if let Some(pb::agent_client_message::Message::RunRequest(request)) = message.message.as_mut() {
        request
            .conversation_state
            .as_mut()
            .unwrap()
            .previous_workspace_uris
            .clear();
        let Some(pb::conversation_action::Action::UserMessageAction(action)) =
            request.action.as_mut().unwrap().action.as_mut()
        else {
            panic!("user action")
        };
        action.request_context = Some(pb::RequestContext {
            env: Some(pb::RequestContextEnv {
                workspace_paths: vec![repo.to_string_lossy().into_owned()],
                ..Default::default()
            }),
            ..Default::default()
        });
    }
    let status = harness
        .append_status_with(&client, "child-local", 0, message)
        .await;
    assert_eq!(status, reqwest::StatusCode::OK);

    let row = harness
        .store
        .worktree("child-local")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.current_parent_tool_call_id, "tool-1");
    assert_eq!(row.active_request_id.as_deref(), Some("child-local"));
    assert!(Path::new(&row.worktree_path).is_dir());
    let route = harness
        .store
        .conversation_route("child-local")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(route.subagent_kind.as_deref(), Some(BEST_OF_N_SUBAGENT));

    let response = harness.start_turn_with(&client, "child-local").await;
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let mut stream = response.bytes_stream();
    let mut decoder = connect::FrameDecoder::default();
    let mut seqno = 1i64;
    let mut cancelled = false;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.unwrap();
        for (flags, payload) in decoder.push(&chunk).unwrap() {
            if flags & connect::END_STREAM_FLAG != 0 {
                assert!(
                    serde_json::from_slice::<serde_json::Value>(&payload)
                        .ok()
                        .and_then(|value| value.get("error").cloned())
                        .is_some(),
                    "cancelled child must end with a terminal error: {:?}",
                    String::from_utf8_lossy(&payload)
                );
                break;
            }
            let message = pb::AgentServerMessage::decode(payload.as_ref()).unwrap();
            match message.message {
                Some(pb::agent_server_message::Message::ExecServerMessage(exec)) => {
                    if matches!(
                        exec.message,
                        Some(pb::exec_server_message::Message::RequestContextArgs(_))
                    ) {
                        harness
                            .append_status_with(
                                &client,
                                "child-local",
                                seqno,
                                request_context_result(exec.id),
                            )
                            .await;
                        seqno += 1;
                    }
                }
                Some(pb::agent_server_message::Message::KvServerMessage(kv)) => match kv.message {
                    Some(pb::kv_server_message::Message::SetBlobArgs(_)) => {
                        let ack = pb::AgentClientMessage {
                            message: Some(pb::agent_client_message::Message::KvClientMessage(
                                pb::KvClientMessage {
                                    id: kv.id,
                                    message: Some(pb::kv_client_message::Message::SetBlobResult(
                                        pb::SetBlobResult { error: None },
                                    )),
                                },
                            )),
                        };
                        harness
                            .append_status_with(&client, "child-local", seqno, ack)
                            .await;
                        seqno += 1;
                    }
                    Some(pb::kv_server_message::Message::GetBlobArgs(_)) => {
                        let blob = serde_json::to_vec(&serde_json::json!({
                            "role": "user",
                            "content": PROMPT_TEXT,
                        }))
                        .unwrap();
                        let response = pb::AgentClientMessage {
                            message: Some(pb::agent_client_message::Message::KvClientMessage(
                                pb::KvClientMessage {
                                    id: kv.id,
                                    message: Some(pb::kv_client_message::Message::GetBlobResult(
                                        pb::GetBlobResult {
                                            blob_data: Some(blob),
                                            error: None,
                                        },
                                    )),
                                },
                            )),
                        };
                        harness
                            .append_status_with(&client, "child-local", seqno, response)
                            .await;
                        seqno += 1;
                    }
                    None => {}
                },
                Some(pb::agent_server_message::Message::InteractionUpdate(update))
                    if matches!(
                        update.message,
                        Some(pb::interaction_update::Message::TextDelta(_))
                    ) && !cancelled =>
                {
                    cancelled = true;
                    harness
                        .append_status_with(&client, "child-local", seqno, cancel_message())
                        .await;
                    seqno += 1;
                }
                _ => {}
            }
        }
        if cancelled && harness.requests.load(Ordering::SeqCst) > 0 {
            break;
        }
    }
    assert!(cancelled);
    assert!(harness.requests.load(Ordering::SeqCst) >= 1);
    for _ in 0..100 {
        if harness
            .store
            .worktree("child-local")
            .await
            .unwrap()
            .is_none()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(harness
        .store
        .worktree("child-local")
        .await
        .unwrap()
        .is_none());
    assert!(!Path::new(&row.worktree_path).exists());
}

#[tokio::test]
async fn node_crash_retains_worktree_ownership_until_startup_reconciles_it() {
    let harness = harness().await;
    let repo = repository(harness._directory.path());
    let workspace = format!("file://{}", repo.display());
    let status = harness
        .append_status(
            "child-crash",
            0,
            child_message(&harness.model_hash, "child-crash", &workspace, "tool-1"),
        )
        .await;
    assert_eq!(status, reqwest::StatusCode::OK);
    let row = harness
        .store
        .worktree("child-crash")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.active_request_id.as_deref(), Some("child-crash"));

    let pid = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(pid) = harness.registry.bridge().pid().await {
                break pid;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("Node never started");
    unsafe {
        libc::kill(pid as i32, libc::SIGKILL);
    }
    tokio::time::timeout(
        Duration::from_secs(5),
        harness.registry.bridge().wait_exit(),
    )
    .await
    .expect("Node was not reaped")
    .unwrap();

    let retained = harness
        .store
        .worktree("child-crash")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        retained.active_request_id.as_deref(),
        Some("child-crash"),
        "process loss must retain ownership for startup reconciliation"
    );
    assert!(Path::new(&retained.worktree_path).is_dir());

    let manager = WorktreeManager::from_store(harness.store.clone()).unwrap();
    let report = manager.reconcile_startup().await.unwrap();
    assert_eq!(report.removed, 0);
    let recovered = harness
        .store
        .worktree("child-crash")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(recovered.state(), WorktreeState::Incomplete);
    assert!(recovered.active_request_id.is_none());
    assert!(Path::new(&recovered.worktree_path).is_dir());
}
