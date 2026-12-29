use super::*;
use crate::cursor::protocol::proto::{agent::v1 as agent, aiserver::v1 as ai};
use crate::cursor::transport::TransportRegistry;
use crate::model::ModelInvocation;
use crate::provider::{Provider, ProviderStream};
use axum::http::HeaderMap;
use prost::Message;
use std::collections::HashMap;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

struct NoProvider;

impl Provider for NoProvider {
    fn stream(&self, _: ModelInvocation, _: CancellationToken) -> ProviderStream {
        panic!("identity resolution must not call the provider")
    }
}

async fn registry() -> TransportRegistry {
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    TransportRegistry::test_new(store, Arc::new(NoProvider))
}

fn decoded(
    request: agent::AgentRunRequest,
    request_id: &str,
    parent_tool_call_id: Option<&str>,
) -> bidi::DecodedAppend {
    let message = agent::AgentClientMessage {
        message: Some(agent::agent_client_message::Message::RunRequest(request)),
    };
    let append = ai::BidiAppendRequest {
        data: hex::encode(message.encode_to_vec()),
        request_id: Some(ai::BidiRequestId {
            request_id: request_id.into(),
        }),
        append_seqno: 0,
        data_binary: Vec::new(),
    };
    let mut headers = HeaderMap::new();
    if let Some(tool_call) = parent_tool_call_id {
        headers.insert("x-parent-agent-tool-call-id", tool_call.parse().unwrap());
    }
    bidi::decode_with_headers(&append, &headers).unwrap()
}

fn append(request_id: &str, seqno: i64, message: agent::AgentClientMessage) -> bidi::DecodedAppend {
    let append = ai::BidiAppendRequest {
        data: hex::encode(message.encode_to_vec()),
        request_id: Some(ai::BidiRequestId {
            request_id: request_id.into(),
        }),
        append_seqno: seqno,
        data_binary: Vec::new(),
    };
    bidi::decode_with_headers(&append, &HeaderMap::new()).unwrap()
}

fn child_request(kind: &str, parent: &str) -> agent::AgentRunRequest {
    agent::AgentRunRequest {
        subagent_type_name: Some(kind.into()),
        transcript_parent_conversation_id: Some(parent.into()),
        ..Default::default()
    }
}

#[tokio::test]
async fn ordinary_subagent_identity_uses_the_parent_header() {
    let registry = registry().await;
    let root = decoded(agent::AgentRunRequest::default(), "parent-request", None);
    conversation_identity(None, &root, &registry, "parent-conversation")
        .await
        .unwrap();

    let child = decoded(
        child_request("generalPurpose", "parent-conversation"),
        "child-request",
        Some("call-parent"),
    );
    assert_eq!(
        conversation_identity(None, &child, &registry, "child-conversation")
            .await
            .unwrap(),
        serde_json::json!({
            "subagent_kind": "generalPurpose",
            "parent_conversation_id": "parent-conversation",
            "parent_tool_call_id": "call-parent",
            "root_conversation_id": "parent-conversation",
        })
    );
}

#[tokio::test]
async fn grandchild_identity_derives_the_parent_root() {
    let registry = registry().await;
    let root = decoded(agent::AgentRunRequest::default(), "root-request", None);
    conversation_identity(None, &root, &registry, "root-conversation")
        .await
        .unwrap();

    let child = decoded(
        child_request("generalPurpose", "root-conversation"),
        "child-request",
        Some("call-child"),
    );
    conversation_identity(None, &child, &registry, "child-conversation")
        .await
        .unwrap();

    let grandchild = decoded(
        child_request("generalPurpose", "child-conversation"),
        "grandchild-request",
        Some("call-grandchild"),
    );
    let identity = conversation_identity(None, &grandchild, &registry, "grandchild-conversation")
        .await
        .unwrap();
    assert_eq!(identity["parent_conversation_id"], "child-conversation");
    assert_eq!(identity["root_conversation_id"], "root-conversation");
}

#[tokio::test]
async fn incomplete_child_identity_is_reported_instead_of_becoming_a_root() {
    let registry = registry().await;
    let missing_parent = decoded(
        agent::AgentRunRequest {
            subagent_type_name: Some("generalPurpose".into()),
            ..Default::default()
        },
        "child-request",
        Some("call-parent"),
    );
    let error = conversation_identity(None, &missing_parent, &registry, "child-conversation")
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("conversation-identity-incomplete: child session child-conversation"),
        "{error}"
    );

    let missing_tool_call = decoded(
        child_request("generalPurpose", "parent-conversation"),
        "child-request",
        None,
    );
    let error = conversation_identity(None, &missing_tool_call, &registry, "child-conversation")
        .await
        .unwrap_err();
    assert!(error.to_string().contains("parent_tool_call_id"), "{error}");
}

#[tokio::test]
async fn child_identity_reads_the_state_tool_call_when_the_header_is_absent() {
    let registry = registry().await;
    let root = decoded(agent::AgentRunRequest::default(), "root-request", None);
    conversation_identity(None, &root, &registry, "parent-conversation")
        .await
        .unwrap();

    let mut request = child_request("generalPurpose", "parent-conversation");
    request.conversation_state = Some(agent::ConversationStateStructure {
        subagent_runs_by_parent_tool_call_id: HashMap::from([(
            "call-child".into(),
            agent::SubagentRunState {
                subagent_id: Some("child-conversation".into()),
                ..Default::default()
            },
        )]),
        ..Default::default()
    });
    let child = decoded(request, "child-request", None);
    let identity = conversation_identity(None, &child, &registry, "child-conversation")
        .await
        .unwrap();
    assert_eq!(identity["parent_tool_call_id"], "call-child");
    assert_eq!(identity["root_conversation_id"], "parent-conversation");
}

#[tokio::test]
async fn root_session_identity_stays_null_and_registers_its_root() {
    let registry = registry().await;
    let root = decoded(agent::AgentRunRequest::default(), "root-request", None);
    assert_eq!(
        conversation_identity(None, &root, &registry, "root-conversation")
            .await
            .unwrap(),
        serde_json::json!({
            "subagent_kind": null,
            "parent_conversation_id": null,
            "parent_tool_call_id": null,
            "root_conversation_id": null,
        })
    );
    assert_eq!(
        registry
            .record_lineage("root-conversation", None)
            .unwrap()
            .root_conversation_id,
        "root-conversation"
    );
}

#[tokio::test]
async fn renderer_child_resolves_parent_from_the_parent_request_route() {
    let registry = registry().await;
    registry.record_lineage("root", None).unwrap();
    registry.record_lineage("parent", Some("root")).unwrap();
    let parent = TransportHandle::pending("parent-request", "parent", "parent-turn");
    registry.insert_local(parent.clone()).await;
    parent.fail_terminal("parent has settled").await;

    let mut child = decoded(
        agent::AgentRunRequest {
            subagent_type_name: Some("shell".into()),
            ..Default::default()
        },
        "child-request",
        Some("parent-tool"),
    );
    child.parent_request_id = Some("parent-request".into());
    let identity = conversation_identity(None, &child, &registry, "child")
        .await
        .unwrap();
    assert_eq!(
        identity,
        serde_json::json!({
            "subagent_kind": "shell",
            "parent_conversation_id": "parent",
            "parent_tool_call_id": "parent-tool",
            "root_conversation_id": "root",
        })
    );
}

#[tokio::test]
async fn conflicting_parent_request_and_transcript_are_rejected() {
    let registry = registry().await;
    registry
        .insert_local(TransportHandle::pending(
            "parent-request",
            "parent",
            "parent-turn",
        ))
        .await;
    let mut child = decoded(
        child_request("shell", "different-parent"),
        "child-request",
        Some("parent-tool"),
    );
    child.parent_request_id = Some("parent-request".into());
    let error = conversation_identity(None, &child, &registry, "child")
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("conversation-identity-inconsistent"),
        "{error}"
    );
}

#[tokio::test]
async fn unknown_parent_request_does_not_create_a_root_child() {
    let registry = registry().await;
    let mut child = decoded(
        agent::AgentRunRequest {
            subagent_type_name: Some("shell".into()),
            ..Default::default()
        },
        "child-request",
        Some("parent-tool"),
    );
    child.parent_request_id = Some("unknown-parent-request".into());
    let error = conversation_identity(None, &child, &registry, "child")
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("missing parent_conversation_id"),
        "{error}"
    );
}

#[tokio::test]
async fn resumed_child_resolves_stale_parent_request_from_current_parent_checkpoint() {
    let registry = registry().await;
    let parent = decoded(
        agent::AgentRunRequest {
            conversation_state: Some(agent::ConversationStateStructure {
                subagent_runs_by_parent_tool_call_id: HashMap::from([(
                    "spawn-tool".into(),
                    agent::SubagentRunState {
                        subagent_id: Some("child".into()),
                        ..Default::default()
                    },
                )]),
                ..Default::default()
            }),
            ..Default::default()
        },
        "current-parent-request",
        None,
    );
    conversation_identity(None, &parent, &registry, "parent")
        .await
        .unwrap();
    let mut child = decoded(
        agent::AgentRunRequest {
            subagent_type_name: Some("shell".into()),
            ..Default::default()
        },
        "child-resume",
        Some("resume-tool"),
    );
    child.parent_request_id = Some("prior-parent-request".into());
    let identity = conversation_identity(None, &child, &registry, "child")
        .await
        .unwrap();
    assert_eq!(identity["parent_conversation_id"], "parent");
    assert_eq!(identity["root_conversation_id"], "parent");
    assert_eq!(identity["parent_tool_call_id"], "resume-tool");
}

#[tokio::test]
async fn child_wakeup_without_lineage_fields_keeps_the_registered_identity() {
    let registry = registry().await;
    registry.record_lineage("parent", None).unwrap();
    let first = decoded(
        child_request("generalPurpose", "parent"),
        "first-child-request",
        Some("spawn-tool"),
    );
    let expected = conversation_identity(None, &first, &registry, "child")
        .await
        .unwrap();
    let wakeup = decoded(
        agent::AgentRunRequest {
            action: Some(agent::ConversationAction {
                action: Some(
                    agent::conversation_action::Action::BackgroundTaskCompletionAction(
                        Default::default(),
                    ),
                ),
                ..Default::default()
            }),
            ..Default::default()
        },
        "child-wakeup-request",
        None,
    );
    assert_eq!(
        conversation_identity(None, &wakeup, &registry, "child")
            .await
            .unwrap(),
        expected
    );
}

#[tokio::test]
async fn a_known_child_cannot_change_its_parent_or_kind() {
    let registry = registry().await;
    let first = decoded(
        child_request("generalPurpose", "parent"),
        "first-child-request",
        Some("spawn-tool"),
    );
    conversation_identity(None, &first, &registry, "child")
        .await
        .unwrap();
    for (kind, parent) in [("shell", "parent"), ("generalPurpose", "other-parent")] {
        let changed = decoded(
            child_request(kind, parent),
            "changed-request",
            Some("resume-tool"),
        );
        let error = conversation_identity(None, &changed, &registry, "child")
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("conversation-identity-inconsistent"),
            "{error}"
        );
    }
}

#[tokio::test]
async fn native_worktree_child_resolves_parent_headers_before_workspace_creation() {
    let registry = registry().await;
    registry
        .insert_local(TransportHandle::pending(
            "parent-run",
            "parent",
            "parent-turn",
        ))
        .await;
    let request = agent::AgentRunRequest {
        conversation_id: Some("child".into()),
        subagent_type_name: Some(worktree::BEST_OF_N_SUBAGENT.into()),
        conversation_state: Some(agent::ConversationStateStructure {
            previous_workspace_uris: vec!["file:///tmp/fixture".into()],
            ..Default::default()
        }),
        ..Default::default()
    };
    let mut child = decoded(request, "child-run", Some("native-task"));
    child.parent_request_id = Some("parent-run".into());
    let prepared = best_of_n_child_for_append(&registry, &child)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(prepared.identity.parent_conversation_id, "parent");
    assert_eq!(prepared.identity.parent_tool_call_id, "native-task");
    assert_eq!(
        prepared.workspace,
        worktree::WorkspaceKind::Local(std::path::PathBuf::from("/tmp/fixture"))
    );
}
#[tokio::test]
async fn switch_target_input_identity_failure_marks_the_switch_retryable() {
    let registry = registry().await;
    let worktrees = WorktreeManager::new(registry.store().clone(), std::env::temp_dir(), None);
    let child = decoded(
        child_request("generalPurpose", "parent-conversation"),
        "child-request",
        None,
    );
    let selection = crate::model::ModelSelection::Local {
        id: "model-b".into(),
        parameters: Default::default(),
    };
    let switches = registry.switches();
    let first = switches
        .begin("child-conversation", selection.clone())
        .unwrap();
    let error = match switch_to_local(
        &registry,
        &worktrees,
        &child,
        "child-conversation".into(),
        selection.clone(),
        None,
        first.clone(),
    )
    .await
    {
        Ok(_) => panic!("invalid identity must fail before target dispatch"),
        Err(error) => error,
    };
    assert!(
        error
            .to_string()
            .contains("conversation-identity-incomplete"),
        "{error}"
    );
    let state = switches.state("child-conversation").unwrap();
    assert_eq!(
        state.phase,
        crate::cursor::switch::SwitchPhase::RetryRequired
    );
    let retry = switches.begin("child-conversation", selection).unwrap();
    assert_eq!(retry.switch_id, first.switch_id);
    assert_eq!(retry.revision, 2);
}

fn cancel_action_with_pending_resolution() -> agent::AgentClientMessage {
    agent::AgentClientMessage {
        message: Some(agent::agent_client_message::Message::ConversationAction(
            agent::ConversationAction {
                action: Some(agent::conversation_action::Action::CancelAction(
                    agent::CancelAction {
                        reason: "user".into(),
                        interrupted_pending_tool_call_resolutions: Some(
                            agent::InterruptedPendingToolCallResolutions {
                                resolutions: vec![agent::InterruptedPendingToolCallResolution {
                                    tool_call_id: "task-call-1".into(),
                                    resolution: Some(
                                        agent::interrupted_pending_tool_call_resolution::Resolution::TaskResult(
                                            agent::TaskResult {
                                                result: Some(agent::task_result::Result::Success(
                                                    agent::TaskSuccess {
                                                        agent_id: Some("child-session".into()),
                                                        ..Default::default()
                                                    },
                                                )),
                                            },
                                        ),
                                    ),
                                }],
                            },
                        ),
                    },
                )),
                ..Default::default()
            },
        )),
    }
}

#[tokio::test]
async fn ordered_client_cancel_is_forwarded_verbatim_without_a_control_cancel() {
    use std::time::Duration;

    let handle = TransportHandle::pending("request-order", "session-order", "turn-order");
    handle.inbox().mark_initial(0);
    let sent = Arc::new(std::sync::Mutex::new(Vec::new()));
    let send = {
        let sent = Arc::clone(&sent);
        Arc::new(
            move |bytes: Vec<u8>| -> futures_util::future::BoxFuture<'static, crate::Result<()>> {
                let sent = Arc::clone(&sent);
                Box::pin(async move {
                    sent.lock().unwrap().push(bytes);
                    Ok(())
                })
            },
        ) as crate::local_loop::bridge::test::ClientSend
    };
    let (turn, _frames) = crate::local_loop::bridge::test::turn(
        registry().await.bridge().clone(),
        "request-order",
        "session-order",
        "turn-order",
        send,
    );
    handle.attach(Arc::new(turn)).await;

    let prior = append(
        "request-order",
        1,
        agent::AgentClientMessage {
            message: Some(agent::agent_client_message::Message::ClientHeartbeat(
                Default::default(),
            )),
        },
    );
    let cancel_message = cancel_action_with_pending_resolution();
    let cancel_bytes = cancel_message.encode_to_vec();
    let cancel = append("request-order", 2, cancel_message);
    assert_eq!(cancel.payload, cancel_bytes);
    let prior_bytes = prior.payload.clone();

    let cancel_delivery = {
        let handle = Arc::clone(&handle);
        tokio::spawn(async move { deliver(&handle, &cancel).await })
    };
    tokio::time::timeout(Duration::from_secs(1), async {
        while !handle.inbox().was_accepted(2) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the out-of-order cancel is buffered");

    assert!(
        handle.cancel_reasons_for_test().is_empty(),
        "an undelivered cancel must not cancel the turn"
    );
    assert!(sent.lock().unwrap().is_empty());

    deliver(&handle, &prior).await.unwrap();
    cancel_delivery.await.unwrap().unwrap();
    assert!(
        handle.cancel_reasons_for_test().is_empty(),
        "a client CancelAction must not send an independent run_cancel control frame"
    );
    let sent = sent.lock().unwrap();
    assert_eq!(*sent, [prior_bytes, cancel_bytes.clone()]);
    assert_eq!(
        agent::AgentClientMessage::decode(sent[1].as_slice()).unwrap(),
        cancel_action_with_pending_resolution()
    );
}

fn test_git(repo: &std::path::Path, args: &[&str]) {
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
}

fn test_repository(root: &std::path::Path) -> std::path::PathBuf {
    let repo = root.join("repo");
    std::fs::create_dir(&repo).unwrap();
    test_git(&repo, &["init", "-q"]);
    test_git(&repo, &["config", "user.email", "worktree@example.invalid"]);
    test_git(&repo, &["config", "user.name", "Worktree Tests"]);
    std::fs::write(repo.join("README.md"), "base\n").unwrap();
    test_git(&repo, &["add", "README.md"]);
    test_git(&repo, &["commit", "-q", "-m", "base"]);
    repo
}

#[tokio::test]
async fn uncommitted_child_compensation_retains_when_drain_was_not_clean() {
    let directory = tempfile::tempdir().unwrap();
    let repo = test_repository(directory.path());
    let store = crate::store::Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("handlers.db").display()
    ))
    .await
    .unwrap();
    let manager = WorktreeManager::new(store.clone(), directory.path().to_path_buf(), None);
    let prepared = manager
        .prepare_child(PrepareChild {
            conversation_id: "child-compensation".into(),
            request_id: "r1".into(),
            identity: worktree::ChildIdentity {
                subagent_kind: worktree::BEST_OF_N_SUBAGENT.into(),
                parent_conversation_id: "parent".into(),
                parent_tool_call_id: "tool-compensation".into(),
            },
            workspace: worktree::WorkspaceKind::Local(repo),
            remote_handle: None,
        })
        .await
        .unwrap();
    let path = std::path::PathBuf::from(&prepared.worktree_path);
    settle_uncommitted_child(&manager, Some(&prepared), "r1", true, false).await;
    let retained = store
        .worktree("child-compensation")
        .await
        .unwrap()
        .expect("compensation must retain ownership when the turn did not drain cleanly");
    assert_eq!(retained.active_request_id.as_deref(), Some("r1"));
    assert!(path.is_dir(), "compensation must not delete the worktree");

    settle_uncommitted_child(&manager, Some(&prepared), "r1", true, true).await;
    assert!(store
        .worktree("child-compensation")
        .await
        .unwrap()
        .is_none());
    assert!(!path.exists());
}

#[test]
fn compensation_cleanup_requires_authoritative_drained_settlement() {
    let frame = |drain: serde_json::Value| -> crate::local_loop::Frame {
        let body = serde_json::to_vec(&serde_json::json!({
            "protocol_version": 2,
            "type": "turn_end",
            "lifecycle_id": "l",
            "request_id": "r",
            "session_id": "s",
            "turn_id": "t",
            "event_id": "1",
            "outcome": "cancelled",
            "reason": "lifecycle-ended",
            "drain": drain,
            "usage": null,
            "error": {"code": "request-cancelled", "message": "cancelled", "retry": "never"}
        }))
        .unwrap();
        let mut wire = Vec::with_capacity(body.len() + 4);
        wire.extend_from_slice(&(body.len() as u32).to_be_bytes());
        wire.extend_from_slice(&body);
        crate::local_loop::ipc::decode_frame(&wire, crate::local_loop::ipc::Direction::NodeToRust)
            .unwrap()
    };
    let drained = frame(serde_json::json!({"status": "drained", "pending_exec_ids": []}));
    assert!(cleanup_allowed_after_cancellation(true, &drained));
    assert!(!cleanup_allowed_after_cancellation(false, &drained));
    for status in ["timeout", "disconnected"] {
        let non_drained = frame(serde_json::json!({
            "status": status,
            "pending_exec_ids": [7]
        }));
        assert!(
            !cleanup_allowed_after_cancellation(true, &non_drained),
            "{status}"
        );
    }
}

struct RecordingRemote {
    root: std::sync::Mutex<Option<std::path::PathBuf>>,
    handle: std::sync::Mutex<Option<Arc<TransportHandle>>>,
    commands: std::sync::Mutex<Vec<(String, bool)>>,
}

impl RecordingRemote {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            root: std::sync::Mutex::new(None),
            handle: std::sync::Mutex::new(None),
            commands: std::sync::Mutex::new(Vec::new()),
        })
    }
}

impl crate::worktree::RemoteGit for RecordingRemote {
    fn bind(
        &self,
        _: &str,
        repo_root: &std::path::Path,
        handle: Option<Arc<TransportHandle>>,
    ) -> crate::Result<()> {
        *self.root.lock().unwrap() = Some(repo_root.to_path_buf());
        *self.handle.lock().unwrap() = handle;
        Ok(())
    }

    fn unbind(&self, _: &str) {}

    fn run<'a>(
        &'a self,
        conversation_id: &'a str,
        cwd: &'a std::path::Path,
        args: &'a [String],
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = crate::Result<crate::worktree::GitOutput>> + Send + 'a,
        >,
    > {
        Box::pin(async move {
            let joined = args.join(" ");
            let terminal = self
                .handle
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|handle| handle.is_terminal());
            self.commands
                .lock()
                .unwrap()
                .push((joined.clone(), terminal));
            if terminal {
                return Err(crate::Error::Config(
                    "remote Git channel is already closed".into(),
                ));
            }
            let head = "a".repeat(40);
            let root = self
                .root
                .lock()
                .unwrap()
                .clone()
                .unwrap_or_else(|| cwd.to_path_buf());
            let plan = crate::worktree::Worktrees::plan(conversation_id, &root, true);
            let stdout = if joined == "rev-parse HEAD" {
                format!("{head}\n")
            } else if joined.starts_with("worktree list --porcelain") {
                format!(
                    "worktree {}\nHEAD {head}\nbranch refs/heads/{}\n\n",
                    plan.path.display(),
                    plan.branch
                )
            } else if joined.starts_with("for-each-ref ") {
                format!("{head}\n")
            } else {
                String::new()
            };
            Ok(crate::worktree::GitOutput {
                success: true,
                code: Some(0),
                stdout,
                stderr: String::new(),
            })
        })
    }
}

#[tokio::test]
async fn non_switch_official_remote_child_rolls_back_before_closing_the_bidi_channel() {
    let directory = tempfile::tempdir().unwrap();
    let store = crate::store::Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("official.db").display()
    ))
    .await
    .unwrap();
    let remote = RecordingRemote::new();
    let worktrees = WorktreeManager::new(
        store.clone(),
        directory.path().to_path_buf(),
        Some(remote.clone()),
    );
    let registry = TransportRegistry::test_new(store.clone(), Arc::new(NoProvider));
    let upstream = axum::Router::new().fallback(|| async {
        (
            axum::http::StatusCode::BAD_REQUEST,
            "official rejected the append",
        )
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let clients = crate::network::NetworkClients::new(store.clone());
    let proxy = proxy::CursorProxy::for_test(clients, format!("http://{address}"));

    let request_id = "child-official-4xx";
    let conversation_id = "child-official";
    let request = agent::AgentRunRequest {
        conversation_id: Some(conversation_id.into()),
        conversation_state: Some(agent::ConversationStateStructure::default()),
        action: Some(agent::ConversationAction {
            action: Some(agent::conversation_action::Action::UserMessageAction(
                agent::UserMessageAction::default(),
            )),
            ..Default::default()
        }),
        ..Default::default()
    };
    let message = agent::AgentClientMessage {
        message: Some(agent::agent_client_message::Message::RunRequest(request)),
    };
    let append = ai::BidiAppendRequest {
        data: hex::encode(message.encode_to_vec()),
        request_id: Some(ai::BidiRequestId {
            request_id: request_id.into(),
        }),
        append_seqno: 0,
        data_binary: Vec::new(),
    };
    let body_bytes = connect::encode_message(&append).unwrap();
    let decoded = bidi::decode_with_headers(&append, &HeaderMap::new()).unwrap();
    let http_request = axum::http::Request::builder()
        .method("POST")
        .uri("/agent.v1.AgentService/BidiAppend")
        .header(
            axum::http::header::CONTENT_TYPE,
            "application/connect+proto",
        )
        .body(axum::body::Body::from(body_bytes.clone()))
        .unwrap();
    let (parts, _) = http_request.into_parts();
    let child = worktree::BestOfNChild {
        identity: worktree::ChildIdentity {
            subagent_kind: worktree::BEST_OF_N_SUBAGENT.into(),
            parent_conversation_id: "parent".into(),
            parent_tool_call_id: "tool-official".into(),
        },
        workspace: worktree::WorkspaceKind::Remote(
            worktree::RemoteSshTarget::new(
                "example.invalid",
                None,
                None,
                std::path::PathBuf::from("/remote/repo"),
            )
            .unwrap(),
        ),
    };
    let selection = crate::model::ModelSelection::Official {
        model: "official-remote".into(),
        parameters: Default::default(),
    };
    let response = official_turn(
        &registry,
        proxy,
        &worktrees,
        parts,
        body_bytes,
        &decoded,
        conversation_id.into(),
        selection,
        Some(child),
        None,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::BAD_REQUEST);
    let commands = remote.commands.lock().unwrap().clone();
    assert!(
        commands.iter().all(|(_, terminal)| !terminal),
        "remote Git rollback must execute before the temporary Bidi channel closes: {commands:?}"
    );
    assert!(
        commands
            .iter()
            .any(|(command, _)| command.starts_with("worktree remove")),
        "rollback must remove the worktree through the temporary Bidi channel: {commands:?}"
    );
    assert!(store.worktree(conversation_id).await.unwrap().is_none());
    assert!(registry.local(request_id).await.is_none());
    assert!(!registry.is_official(request_id).await);
    server.abort();
}

#[tokio::test]
async fn non_switch_official_local_child_rejection_clears_marker_and_abandons_worktree() {
    let directory = tempfile::tempdir().unwrap();
    let repo = test_repository(directory.path());
    let store = crate::store::Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("official-local.db").display()
    ))
    .await
    .unwrap();
    let worktrees = WorktreeManager::new(store.clone(), directory.path().to_path_buf(), None);
    let registry = TransportRegistry::test_new(store.clone(), Arc::new(NoProvider));
    let upstream = axum::Router::new().fallback(|| async {
        (
            axum::http::StatusCode::BAD_REQUEST,
            "official rejected the append",
        )
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let clients = crate::network::NetworkClients::new(store.clone());
    let proxy = proxy::CursorProxy::for_test(clients, format!("http://{address}"));

    let request_id = "child-official-local-4xx";
    let conversation_id = "child-official-local";
    let request = agent::AgentRunRequest {
        conversation_id: Some(conversation_id.into()),
        conversation_state: Some(agent::ConversationStateStructure::default()),
        action: Some(agent::ConversationAction {
            action: Some(agent::conversation_action::Action::UserMessageAction(
                agent::UserMessageAction::default(),
            )),
            ..Default::default()
        }),
        ..Default::default()
    };
    let message = agent::AgentClientMessage {
        message: Some(agent::agent_client_message::Message::RunRequest(request)),
    };
    let append = ai::BidiAppendRequest {
        data: hex::encode(message.encode_to_vec()),
        request_id: Some(ai::BidiRequestId {
            request_id: request_id.into(),
        }),
        append_seqno: 0,
        data_binary: Vec::new(),
    };
    let body_bytes = connect::encode_message(&append).unwrap();
    let decoded = bidi::decode_with_headers(&append, &HeaderMap::new()).unwrap();
    let http_request = axum::http::Request::builder()
        .method("POST")
        .uri("/agent.v1.AgentService/BidiAppend")
        .header(
            axum::http::header::CONTENT_TYPE,
            "application/connect+proto",
        )
        .body(axum::body::Body::from(body_bytes.clone()))
        .unwrap();
    let (parts, _) = http_request.into_parts();
    let plan = worktree::Worktrees::plan(conversation_id, &repo, false);
    let child = worktree::BestOfNChild {
        identity: worktree::ChildIdentity {
            subagent_kind: worktree::BEST_OF_N_SUBAGENT.into(),
            parent_conversation_id: "parent".into(),
            parent_tool_call_id: "tool-official-local".into(),
        },
        workspace: worktree::WorkspaceKind::Local(repo),
    };
    let selection = crate::model::ModelSelection::Official {
        model: "official-local".into(),
        parameters: Default::default(),
    };
    let response = official_turn(
        &registry,
        proxy,
        &worktrees,
        parts,
        body_bytes,
        &decoded,
        conversation_id.into(),
        selection,
        Some(child),
        None,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::BAD_REQUEST);
    assert!(
        !registry.is_official(request_id).await,
        "a rejected first Official append must not leave a stale Official marker"
    );
    assert!(registry.local(request_id).await.is_none());
    assert!(store.worktree(conversation_id).await.unwrap().is_none());
    assert!(!plan.path.exists());
    server.abort();
}
