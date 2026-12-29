use std::{
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    process::Command,
    sync::{Arc, Mutex},
};

use prost::Message;

use super::*;
use crate::{
    cursor::protocol::proto::agent::v1 as pb,
    local_loop::ExecEvent,
    store::{NewWorktree, Store},
};

struct NoProvider;

impl crate::provider::Provider for NoProvider {
    fn stream(
        &self,
        _: crate::model::ModelInvocation,
        _: tokio_util::sync::CancellationToken,
    ) -> crate::provider::ProviderStream {
        panic!("the worktree callback test uses an isolated client-message sender")
    }
}

fn turn_end_frame(
    request_id: &str,
    session_id: &str,
    turn_id: &str,
    outcome: &str,
    reason: &str,
    drain: serde_json::Value,
) -> Frame {
    let error = if outcome == "completed" {
        serde_json::Value::Null
    } else {
        serde_json::json!({
            "code": "request-cancelled",
            "message": "cancelled",
            "retry": "never"
        })
    };
    let value = serde_json::json!({
        "protocol_version": 2,
        "type": "turn_end",
        "lifecycle_id": "l",
        "request_id": request_id,
        "session_id": session_id,
        "turn_id": turn_id,
        "event_id": "1",
        "outcome": outcome,
        "reason": reason,
        "drain": drain,
        "usage": null,
        "error": error
    });
    let body = serde_json::to_vec(&value).unwrap();
    let mut wire = Vec::with_capacity(body.len() + 4);
    wire.extend_from_slice(&(body.len() as u32).to_be_bytes());
    wire.extend_from_slice(&body);
    crate::local_loop::ipc::decode_frame(&wire, crate::local_loop::ipc::Direction::NodeToRust)
        .unwrap()
}

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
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

fn repository(directory: &tempfile::TempDir) -> PathBuf {
    let repo = directory.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.email", "worktree@example.invalid"]);
    git(&repo, &["config", "user.name", "Worktree Tests"]);
    std::fs::write(repo.join("README.md"), "base\n").unwrap();
    git(&repo, &["add", "README.md"]);
    git(&repo, &["commit", "-q", "-m", "base"]);
    repo
}

async fn store(directory: &tempfile::TempDir) -> Store {
    Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("worktree.db").display()
    ))
    .await
    .unwrap()
}

async fn manager(directory: &tempfile::TempDir) -> (Store, WorktreeManager) {
    let store = store(directory).await;
    let manager = WorktreeManager::new(store.clone(), directory.path().to_path_buf(), None);
    (store, manager)
}

#[cfg(unix)]
struct PermissionGuard {
    path: PathBuf,
    original_mode: u32,
}

#[cfg(unix)]
impl PermissionGuard {
    fn deny(path: PathBuf) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let original_mode = std::fs::metadata(&path).unwrap().permissions().mode();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        Self {
            path,
            original_mode,
        }
    }

    fn restore(&self) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            &self.path,
            std::fs::Permissions::from_mode(self.original_mode),
        )
        .unwrap();
    }
}

#[cfg(unix)]
impl Drop for PermissionGuard {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(
            &self.path,
            std::fs::Permissions::from_mode(self.original_mode),
        );
    }
}

fn remote_target(path: PathBuf) -> RemoteSshTarget {
    RemoteSshTarget::new(
        "example.invalid",
        Some("remote-user".into()),
        Some(2222),
        path,
    )
    .unwrap()
}

fn identity(tool: &str) -> ChildIdentity {
    ChildIdentity {
        subagent_kind: BEST_OF_N_SUBAGENT.into(),
        parent_conversation_id: "parent".into(),
        parent_tool_call_id: tool.into(),
    }
}

fn prepare(repo: &Path, conversation: &str, request: &str, tool: &str) -> PrepareChild {
    PrepareChild {
        remote_handle: None,
        conversation_id: conversation.into(),
        request_id: request.into(),
        identity: identity(tool),
        workspace: WorkspaceKind::Local(repo.to_path_buf()),
    }
}

fn dispatch_event(exec_id: u32, tool: &str) -> ExecEvent {
    let message = pb::AgentServerMessage {
        ttft_breakdown: None,
        message: Some(pb::agent_server_message::Message::ExecServerMessage(
            pb::ExecServerMessage {
                id: exec_id,
                message: Some(pb::exec_server_message::Message::SubagentArgs(
                    pb::SubagentArgs {
                        tool_call_id: tool.into(),
                        subagent_type: BEST_OF_N_SUBAGENT.into(),
                        parent_conversation_id: Some("parent".into()),
                        environment: pb::SubagentExecutionEnvironment::Local as i32,
                        ..Default::default()
                    },
                )),
                ..Default::default()
            },
        )),
    };
    ExecEvent {
        session_id: "parent".into(),
        request_id: "parent-request".into(),
        turn_id: "parent-turn".into(),
        event_id: "1".into(),
        direction: "to_client".into(),
        data: message.encode_to_vec(),
    }
}

fn result_event(exec_id: u32, success: bool) -> ExecEvent {
    let result = if success {
        pb::subagent_result::Result::Success(pb::SubagentSuccess {
            agent_id: "child".into(),
            ..Default::default()
        })
    } else {
        pb::subagent_result::Result::Error(pb::SubagentError {
            error: "child failed".into(),
            ..Default::default()
        })
    };
    let message = pb::AgentClientMessage {
        message: Some(pb::agent_client_message::Message::ExecClientMessage(
            pb::ExecClientMessage {
                id: exec_id,
                message: Some(pb::exec_client_message::Message::SubagentResult(
                    pb::SubagentResult {
                        result: Some(result),
                    },
                )),
                ..Default::default()
            },
        )),
    };
    ExecEvent {
        session_id: "parent".into(),
        request_id: "parent-request".into(),
        turn_id: "parent-turn".into(),
        event_id: "2".into(),
        direction: "from_client".into(),
        data: message.encode_to_vec(),
    }
}

#[tokio::test]
async fn prepare_creates_one_worktree_and_reuses_it_for_send_message() {
    let directory = tempfile::tempdir().unwrap();
    let repo = repository(&directory);
    let (store, manager) = manager(&directory).await;
    let prepared = manager
        .prepare_child(prepare(&repo, "child", "r1", "tool-1"))
        .await
        .unwrap();
    let path = PathBuf::from(&prepared.worktree_path);
    assert!(path.is_dir());
    assert_eq!(
        git(&path, &["rev-parse", "--abbrev-ref", "HEAD"]),
        prepared.branch
    );
    assert_eq!(prepared.active_request_id.as_deref(), Some("r1"));

    let duplicate = manager
        .prepare_child(prepare(&repo, "child", "r1", "tool-1"))
        .await
        .unwrap();
    assert_eq!(duplicate.worktree_path, prepared.worktree_path);
    assert_eq!(store.worktrees().await.unwrap().len(), 1);
    store.clear_worktree_active("child", "r1").await.unwrap();

    let resumed = manager
        .prepare_child(prepare(&repo, "child", "r2", "tool-2"))
        .await
        .unwrap();
    assert_eq!(resumed.worktree_path, prepared.worktree_path);
    assert_eq!(resumed.parent_tool_call_id, "tool-1");
    assert_eq!(resumed.current_parent_tool_call_id, "tool-2");
    assert_eq!(resumed.active_request_id.as_deref(), Some("r2"));
}

#[tokio::test]
async fn prepare_rejects_a_non_repository_and_a_non_empty_owned_path() {
    let directory = tempfile::tempdir().unwrap();
    let repo = repository(&directory);
    let (store, manager) = manager(&directory).await;
    let plain = directory.path().join("plain");
    std::fs::create_dir(&plain).unwrap();
    assert!(manager
        .prepare_child(PrepareChild {
            remote_handle: None,
            conversation_id: "child".into(),
            request_id: "r1".into(),
            identity: identity("tool"),
            workspace: WorkspaceKind::Local(plain),
        })
        .await
        .is_err());

    let plan = Worktrees::plan("child", &repo, false);
    std::fs::create_dir_all(&plan.path).unwrap();
    std::fs::write(plan.path.join("keep.txt"), "do not delete").unwrap();
    assert!(manager
        .prepare_child(prepare(&repo, "child", "r1", "tool"))
        .await
        .is_err());
    assert_eq!(
        std::fs::read_to_string(plan.path.join("keep.txt")).unwrap(),
        "do not delete"
    );
    let quarantined = store.worktree("child").await.unwrap().unwrap();
    assert_eq!(quarantined.state(), WorktreeState::Incomplete);
    assert!(quarantined.active_request_id.is_none());
}

#[tokio::test]
async fn pause_keeps_the_directory_and_resume_does_not_recreate_it() {
    let directory = tempfile::tempdir().unwrap();
    let repo = repository(&directory);
    let (store, manager) = manager(&directory).await;
    let prepared = manager
        .prepare_child(prepare(&repo, "child", "r1", "tool-1"))
        .await
        .unwrap();
    let path = PathBuf::from(&prepared.worktree_path);
    std::fs::write(path.join("partial.txt"), "partial work").unwrap();
    let paused = manager.pause_for_model_switch("child", "r1").await.unwrap();
    assert_eq!(paused.pause_reason.as_deref(), Some("model-switch"));
    assert!(paused.active_request_id.is_none());

    let resumed = manager
        .prepare_child(prepare(&repo, "child", "r2", "tool-2"))
        .await
        .unwrap();
    assert_eq!(resumed.worktree_path, prepared.worktree_path);
    assert_eq!(resumed.pause_reason.as_deref(), Some("model-switch"));
    let resumed = manager
        .activate_prepared_child(&resumed, "r2", "tool-2")
        .await
        .unwrap();
    assert!(resumed.pause_reason.is_none());
    assert_eq!(
        std::fs::read_to_string(path.join("partial.txt")).unwrap(),
        "partial work"
    );
    assert_eq!(
        store.worktree("child").await.unwrap().unwrap().state(),
        WorktreeState::Active
    );
}

#[tokio::test]
async fn task_success_after_the_child_turn_completes_the_row() {
    let directory = tempfile::tempdir().unwrap();
    let repo = repository(&directory);
    let (_store, manager) = manager(&directory).await;
    manager
        .prepare_child(prepare(&repo, "child", "r1", "tool-1"))
        .await
        .unwrap();
    manager.child_turn_ended("child", "r1", true).await;
    let row = manager
        .inner
        .store
        .worktree("child")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.state(), WorktreeState::Incomplete);

    manager.observe_exec(&dispatch_event(7, "tool-1")).await;
    manager.observe_exec(&result_event(7, true)).await;
    let row = manager
        .inner
        .store
        .worktree("child")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.state(), WorktreeState::Completed);
}

#[tokio::test]
async fn ordinary_failure_removes_a_clean_worktree_and_preserves_a_dirty_one() {
    let directory = tempfile::tempdir().unwrap();
    let repo = repository(&directory);
    let (store, manager) = manager(&directory).await;
    let clean = manager
        .prepare_child(prepare(&repo, "clean", "r1", "tool-1"))
        .await
        .unwrap();
    assert_eq!(
        manager.child_turn_ended("clean", "r1", false).await,
        WorktreeCleanupOutcome::Cleaned
    );
    assert!(!Path::new(&clean.worktree_path).exists());
    assert!(store.worktree("clean").await.unwrap().is_none());

    let dirty = manager
        .prepare_child(prepare(&repo, "dirty", "r2", "tool-2"))
        .await
        .unwrap();
    std::fs::write(Path::new(&dirty.worktree_path).join("dirty.txt"), "x").unwrap();
    assert_eq!(
        manager.child_turn_ended("dirty", "r2", false).await,
        WorktreeCleanupOutcome::RetainedDirty
    );
    assert!(Path::new(&dirty.worktree_path).join("dirty.txt").exists());
    assert!(store.worktree("dirty").await.unwrap().is_some());
}

#[tokio::test]
async fn remote_cleanup_failure_classifies_failed_and_retains_ownership() {
    let directory = tempfile::tempdir().unwrap();
    let store = store(&directory).await;
    let remote = FakeRemote::failing("remote-head", "worktree remove");
    let manager = WorktreeManager::new(
        store.clone(),
        directory.path().to_path_buf(),
        Some(remote.clone()),
    );
    let prepared = manager
        .prepare_child(PrepareChild {
            remote_handle: None,
            conversation_id: "remote-child".into(),
            request_id: "r1".into(),
            identity: identity("tool-1"),
            workspace: WorkspaceKind::Remote(remote_target(PathBuf::from("/remote/repo"))),
        })
        .await
        .unwrap();
    let (sender, committed) = tokio::sync::watch::channel(1_u8);
    drop(sender);
    let outcome = manager
        .settle_local_child_before_terminal(
            &prepared.record.conversation_id,
            "r1",
            false,
            false,
            true,
            committed,
        )
        .await;
    assert!(
        matches!(
            &outcome,
            WorktreeCleanupOutcome::RetainedFailed(reason)
                if reason.contains("remote git refused: worktree remove")
        ),
        "{outcome}"
    );
    assert_eq!(remote.unbinds(), vec!["remote-child".to_owned()]);
    assert!(store.worktree("remote-child").await.unwrap().is_some());
}

#[tokio::test]
async fn worktree_cleanup_budget_is_total_for_settle_and_remote_release() {
    let directory = tempfile::tempdir().unwrap();
    let store = store(&directory).await;
    let remote = FakeRemote::new("remote-head");
    let manager = WorktreeManager::new(
        store.clone(),
        directory.path().to_path_buf(),
        Some(remote.clone()),
    );
    manager
        .prepare_child(PrepareChild {
            remote_handle: None,
            conversation_id: "remote-child".into(),
            request_id: "r1".into(),
            identity: identity("tool-1"),
            workspace: WorkspaceKind::Remote(remote_target(PathBuf::from("/remote/repo"))),
        })
        .await
        .unwrap();
    manager.set_cleanup_budget_for_test(Duration::from_millis(100));
    for needle in [
        "worktree list",
        "status --porcelain",
        "worktree remove",
        "for-each-ref",
        "branch",
    ] {
        remote.delay(needle, Duration::from_millis(60));
    }
    let (sender, committed) = tokio::sync::watch::channel(1_u8);
    drop(sender);
    let started = std::time::Instant::now();
    let outcome = manager
        .settle_local_child_before_terminal("remote-child", "r1", false, false, true, committed)
        .await;
    let elapsed = started.elapsed();
    assert_eq!(outcome, WorktreeCleanupOutcome::RetainedTimeout);
    assert!(
        elapsed < Duration::from_millis(300),
        "cleanup exceeded the single total budget: {elapsed:?}"
    );
    assert_eq!(remote.unbinds(), vec!["remote-child".to_owned()]);
    let row = store
        .worktree("remote-child")
        .await
        .unwrap()
        .expect("ownership row is retained after timeout");
    assert!(matches!(
        row.state(),
        WorktreeState::Incomplete | WorktreeState::Active
    ));
    let calls = remote.calls.lock().unwrap().len();
    tokio::task::yield_now().await;
    assert_eq!(
        remote.calls.lock().unwrap().len(),
        calls,
        "no detached cleanup work may continue after the timeout"
    );
    assert!(
        manager.inner.operation.try_lock().is_ok(),
        "the operation lock must not remain held after timeout"
    );
}

#[tokio::test]
async fn cleanup_budget_bounds_the_commit_wait_and_releases_the_remote_channel() {
    let directory = tempfile::tempdir().unwrap();
    let store = store(&directory).await;
    let remote = FakeRemote::new("remote-head");
    let manager = WorktreeManager::new(
        store.clone(),
        directory.path().to_path_buf(),
        Some(remote.clone()),
    );
    let prepared = manager
        .prepare_child(PrepareChild {
            remote_handle: None,
            conversation_id: "remote-child".into(),
            request_id: "r1".into(),
            identity: identity("tool-1"),
            workspace: WorkspaceKind::Remote(remote_target(PathBuf::from("/remote/repo"))),
        })
        .await
        .unwrap();
    manager.set_cleanup_budget_for_test(Duration::from_millis(50));
    let (_sender, committed) = tokio::sync::watch::channel(0_u8);
    let outcome = manager
        .settle_local_child_before_terminal("remote-child", "r1", false, false, true, committed)
        .await;
    assert_eq!(outcome, WorktreeCleanupOutcome::RetainedTimeout);
    assert_eq!(remote.unbinds(), vec!["remote-child".to_owned()]);
    let row = store.worktree("remote-child").await.unwrap().unwrap();
    assert_eq!(row.active_request_id.as_deref(), Some("r1"));
    assert_eq!(row.state(), WorktreeState::Active);
    assert_eq!(
        prepared.record.worktree_path, row.worktree_path,
        "the unconverted row keeps its ownership for reconciliation"
    );
}

#[tokio::test]
async fn closed_commit_watch_retains_ownership_without_destructive_cleanup() {
    let directory = tempfile::tempdir().unwrap();
    let repo = repository(&directory);
    let (store, manager) = manager(&directory).await;
    let prepared = manager
        .prepare_child(prepare(&repo, "child", "r1", "tool-1"))
        .await
        .unwrap();
    let path = PathBuf::from(&prepared.worktree_path);
    let (sender, committed) = tokio::sync::watch::channel(0_u8);
    drop(sender);
    let outcome = manager
        .settle_local_child_before_terminal("child", "r1", false, false, true, committed)
        .await;
    assert!(
        matches!(
            &outcome,
            WorktreeCleanupOutcome::RetainedFailed(reason)
                if reason == "turn was not committed"
        ),
        "{outcome}"
    );
    let row = store
        .worktree("child")
        .await
        .unwrap()
        .expect("closed commit watch must retain ownership");
    assert_eq!(row.state(), WorktreeState::Active);
    assert_eq!(row.active_request_id.as_deref(), Some("r1"));
    assert!(path.is_dir(), "closed commit watch must retain the tree");
    assert_eq!(
        manager.settle_count(),
        0,
        "closed commit watch must not run destructive cleanup"
    );
}

#[tokio::test]
async fn non_drained_settlement_releases_the_remote_channel_and_retains_active_ownership() {
    let directory = tempfile::tempdir().unwrap();
    let store = store(&directory).await;
    let remote = FakeRemote::new("remote-head");
    let manager = WorktreeManager::new(
        store.clone(),
        directory.path().to_path_buf(),
        Some(remote.clone()),
    );
    manager
        .prepare_child(PrepareChild {
            remote_handle: None,
            conversation_id: "remote-child".into(),
            request_id: "r1".into(),
            identity: identity("tool-1"),
            workspace: WorkspaceKind::Remote(remote_target(PathBuf::from("/remote/repo"))),
        })
        .await
        .unwrap();
    let calls_before = remote.calls.lock().unwrap().len();
    let (sender, committed) = tokio::sync::watch::channel(1_u8);
    drop(sender);
    let outcome = manager
        .settle_local_child_before_terminal("remote-child", "r1", false, false, false, committed)
        .await;
    assert!(
        matches!(
            &outcome,
            WorktreeCleanupOutcome::RetainedFailed(reason) if reason == "turn did not drain"
        ),
        "{outcome}"
    );
    assert_eq!(remote.unbinds(), vec!["remote-child".to_owned()]);
    assert_eq!(
        remote.calls.lock().unwrap().len(),
        calls_before,
        "non-drained cleanup must not run Git commands against the worktree"
    );
    let row = store.worktree("remote-child").await.unwrap().unwrap();
    assert_eq!(row.state(), WorktreeState::Active);
    assert_eq!(row.active_request_id.as_deref(), Some("r1"));
}

#[tokio::test]
async fn non_drained_turn_end_callback_retains_the_worktree_without_deleting() {
    for status in ["timeout", "disconnected"] {
        let directory = tempfile::tempdir().unwrap();
        let repo = repository(&directory);
        let (store, manager) = manager(&directory).await;
        let prepared = manager
            .prepare_child(prepare(&repo, "child", "r1", "tool-1"))
            .await
            .unwrap();
        let path = PathBuf::from(&prepared.worktree_path);
        let registry = crate::cursor::transport::TransportRegistry::test_new(
            store.clone(),
            Arc::new(NoProvider),
        );
        let send = Arc::new(|_| {
            Box::pin(async { Ok(()) })
                as futures_util::future::BoxFuture<'static, crate::Result<()>>
        }) as crate::local_loop::bridge::test::ClientSend;
        let (turn, sender) = crate::local_loop::bridge::test::turn(
            registry.bridge().clone(),
            "r1",
            "child",
            "turn-1",
            send,
        );
        let handle = TransportHandle::pending("r1", "child", "turn-1");
        let mut output = handle.subscribe().unwrap();
        let (_committed_sender, committed) = tokio::sync::watch::channel(1_u8);
        manager.watch_local_turn(handle.clone(), "child".into(), "r1".into(), committed);
        handle.attach(Arc::new(turn)).await;
        let frame = turn_end_frame(
            "r1",
            "child",
            "turn-1",
            "cancelled",
            "lifecycle-ended",
            serde_json::json!({"status": status, "pending_exec_ids": [7]}),
        );
        sender.send(frame).await.unwrap();
        let mut framed = false;
        while let Some(frame) = output.recv().await {
            if crate::cursor::protocol::connect::is_end_stream(&frame) {
                framed = true;
                break;
            }
        }
        assert!(framed, "terminal was not published for {status}");
        let row = store
            .worktree("child")
            .await
            .unwrap()
            .expect("non-drained settlement must retain ownership");
        assert_eq!(row.state(), WorktreeState::Active, "{status}");
        assert_eq!(row.active_request_id.as_deref(), Some("r1"), "{status}");
        assert!(path.is_dir(), "{status}: worktree tree must be retained");
    }
}

#[tokio::test]
async fn abandon_child_is_bounded_and_releases_the_remote_channel() {
    let directory = tempfile::tempdir().unwrap();
    let store = store(&directory).await;
    let remote = FakeRemote::new("remote-head");
    let manager = WorktreeManager::new(
        store.clone(),
        directory.path().to_path_buf(),
        Some(remote.clone()),
    );
    let prepared = manager
        .prepare_child(PrepareChild {
            remote_handle: None,
            conversation_id: "remote-child".into(),
            request_id: "r1".into(),
            identity: identity("tool-1"),
            workspace: WorkspaceKind::Remote(remote_target(PathBuf::from("/remote/repo"))),
        })
        .await
        .unwrap();
    manager.set_cleanup_budget_for_test(Duration::from_millis(100));
    for needle in ["worktree list", "status --porcelain", "worktree remove"] {
        remote.delay(needle, Duration::from_millis(60));
    }
    let outcome = manager.abandon_child(&prepared, "r1").await;
    assert_eq!(outcome, WorktreeCleanupOutcome::RetainedTimeout);
    assert_eq!(remote.unbinds(), vec!["remote-child".to_owned()]);
    assert!(store.worktree("remote-child").await.unwrap().is_some());
    assert!(manager.inner.operation.try_lock().is_ok());
}

#[tokio::test]
async fn removal_refuses_a_row_whose_path_is_not_owned() {
    let directory = tempfile::tempdir().unwrap();
    let repo = repository(&directory);
    let (store, manager) = manager(&directory).await;
    let outside = directory.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    store
        .insert_worktree(&NewWorktree {
            conversation_id: "child".into(),
            parent_conversation_id: "parent".into(),
            parent_tool_call_id: "tool".into(),
            current_parent_tool_call_id: "tool".into(),
            repo_root: repo.to_string_lossy().into_owned(),
            worktree_path: outside.to_string_lossy().into_owned(),
            branch: "cursor/best-of-n/child".into(),
            base_commit: git(&repo, &["rev-parse", "HEAD"]),
            remote: false,
            active_request_id: None,
            created_at_ms: 1,
        })
        .await
        .unwrap();
    let row = store.worktree("child").await.unwrap().unwrap();
    assert!(manager.remove_worktree(&row).await.is_err());
    assert!(outside.exists());
}

#[tokio::test]
async fn startup_reconciliation_preserves_paused_completed_and_remote_rows() {
    let directory = tempfile::tempdir().unwrap();
    let repo = repository(&directory);
    let (store, manager) = manager(&directory).await;
    let active = manager
        .prepare_child(prepare(&repo, "active", "r1", "tool-1"))
        .await
        .unwrap();
    let paused = manager
        .prepare_child(prepare(&repo, "paused", "r2", "tool-2"))
        .await
        .unwrap();
    manager
        .pause_for_model_switch("paused", "r2")
        .await
        .unwrap();
    let completed = manager
        .prepare_child(prepare(&repo, "completed", "r3", "tool-3"))
        .await
        .unwrap();
    store.complete_worktree("completed", "r3", 9).await.unwrap();
    let remote = NewWorktree {
        conversation_id: "remote".into(),
        parent_conversation_id: "parent".into(),
        parent_tool_call_id: "tool-4".into(),
        current_parent_tool_call_id: "tool-4".into(),
        repo_root: "ssh://remote-user@example.invalid:2222/remote/repo".into(),
        worktree_path: "/remote/repo/.cursor-worktrees/remote".into(),
        branch: "cursor/best-of-n/remote".into(),
        base_commit: "remote-head".into(),
        remote: true,
        active_request_id: Some("r4".into()),
        created_at_ms: 1,
    };
    store.insert_worktree(&remote).await.unwrap();
    drop(manager);
    drop(store);
    let store = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("worktree.db").display()
    ))
    .await
    .unwrap();
    let manager = WorktreeManager::new(store.clone(), directory.path().to_path_buf(), None);

    let report = manager.reconcile_startup().await.unwrap();
    assert_eq!(report.active_cleared, 2);
    assert_eq!(report.removed, 0);
    assert!(report
        .unverified
        .iter()
        .any(|entry| entry.starts_with("remote:")));
    assert_eq!(
        store.worktree("active").await.unwrap().unwrap().state(),
        WorktreeState::Incomplete
    );
    assert!(store
        .worktree("active")
        .await
        .unwrap()
        .unwrap()
        .active_request_id
        .is_none());
    assert_eq!(
        store.worktree("paused").await.unwrap().unwrap().state(),
        WorktreeState::Paused
    );
    assert_eq!(
        store.worktree("completed").await.unwrap().unwrap().state(),
        WorktreeState::Completed
    );
    let remote = store.worktree("remote").await.unwrap().unwrap();
    assert_eq!(remote.state(), WorktreeState::Incomplete);
    assert!(remote.active_request_id.is_none());
    assert!(Path::new(&active.worktree_path).exists());
    assert!(Path::new(&paused.worktree_path).exists());
    assert!(Path::new(&completed.worktree_path).exists());
}

#[tokio::test]
async fn preflight_reset_blocks_dirty_and_active_rows_before_deleting_anything() {
    let directory = tempfile::tempdir().unwrap();
    let repo = repository(&directory);
    let (store, manager) = manager(&directory).await;
    let clean = manager
        .prepare_child(prepare(&repo, "clean", "r1", "tool-1"))
        .await
        .unwrap();
    store.clear_worktree_active("clean", "r1").await.unwrap();
    let dirty = manager
        .prepare_child(prepare(&repo, "dirty", "r2", "tool-2"))
        .await
        .unwrap();
    store.clear_worktree_active("dirty", "r2").await.unwrap();
    std::fs::write(Path::new(&dirty.worktree_path).join("dirty.txt"), "x").unwrap();
    assert!(manager.preflight_reset().await.is_err());
    assert!(Path::new(&clean.worktree_path).exists());
    assert!(Path::new(&dirty.worktree_path).exists());
    assert_eq!(store.worktrees().await.unwrap().len(), 2);
}

#[tokio::test]
async fn preflight_reset_blocks_remote_and_active_rows() {
    let directory = tempfile::tempdir().unwrap();
    let repo = repository(&directory);
    let (store, manager) = manager(&directory).await;
    manager
        .prepare_child(prepare(&repo, "active", "r1", "tool-1"))
        .await
        .unwrap();
    assert!(manager.preflight_reset().await.is_err());
    let active = store.worktree("active").await.unwrap().unwrap();
    store
        .clear_worktree_active("active", active.active_request_id.as_deref().unwrap())
        .await
        .unwrap();
    store
        .insert_worktree(&NewWorktree {
            conversation_id: "remote".into(),
            parent_conversation_id: "parent".into(),
            parent_tool_call_id: "tool".into(),
            current_parent_tool_call_id: "tool".into(),
            repo_root: "ssh://remote-user@example.invalid:2222/remote/repo".into(),
            worktree_path: "/remote/repo/.cursor-worktrees/remote".into(),
            branch: "cursor/best-of-n/remote".into(),
            base_commit: "remote-head".into(),
            remote: true,
            active_request_id: None,
            created_at_ms: 1,
        })
        .await
        .unwrap();
    assert!(manager.preflight_reset().await.is_err());
}

struct FakeRemote {
    calls: Mutex<Vec<Vec<String>>>,
    unbinds: Mutex<Vec<String>>,
    head: String,
    dirty: bool,
    fail_on: Option<String>,
    delays: Mutex<Vec<(String, Duration)>>,
}

impl FakeRemote {
    fn new(head: &str) -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::new(Vec::new()),
            unbinds: Mutex::new(Vec::new()),
            head: head.into(),
            dirty: false,
            fail_on: None,
            delays: Mutex::new(Vec::new()),
        })
    }

    fn failing(head: &str, needle: &str) -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::new(Vec::new()),
            unbinds: Mutex::new(Vec::new()),
            head: head.into(),
            dirty: false,
            fail_on: Some(needle.into()),
            delays: Mutex::new(Vec::new()),
        })
    }

    fn delay(&self, needle: &str, duration: Duration) {
        self.delays.lock().unwrap().push((needle.into(), duration));
    }

    fn unbinds(&self) -> Vec<String> {
        self.unbinds.lock().unwrap().clone()
    }
}

impl RemoteGit for FakeRemote {
    fn bind(
        &self,
        _conversation_id: &str,
        _repo_root: &Path,
        _handle: Option<Arc<TransportHandle>>,
    ) -> Result<()> {
        Ok(())
    }

    fn unbind(&self, conversation_id: &str) {
        self.unbinds
            .lock()
            .unwrap()
            .push(conversation_id.to_owned());
    }

    fn run<'a>(
        &'a self,
        _conversation_id: &'a str,
        repo_root: &'a Path,
        args: &'a [String],
    ) -> Pin<Box<dyn Future<Output = Result<GitOutput>> + Send + 'a>> {
        Box::pin(async move {
            let stdout: String = async {
                self.calls.lock().unwrap().push(args.to_vec());
                let joined = args.join(" ");
                let delay = self
                    .delays
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|(needle, _)| joined.contains(needle))
                    .map(|(_, duration)| *duration);
                if let Some(delay) = delay {
                    tokio::time::sleep(delay).await;
                }
                if self
                    .fail_on
                    .as_deref()
                    .is_some_and(|needle| joined.contains(needle))
                {
                    return Err(Error::Config(format!("remote git refused: {joined}")));
                }
                if joined == "rev-parse HEAD" {
                    return Ok(format!("{}\n", self.head));
                }
                if joined.starts_with("worktree list --porcelain") {
                    let plan = Worktrees::plan("remote-child", repo_root, true);
                    return Ok(format!(
                        "worktree {}\nHEAD {}\nbranch refs/heads/{}\n\n",
                        plan.path.display(),
                        self.head,
                        plan.branch
                    ));
                }
                if joined.starts_with("status --porcelain") {
                    return Ok(if self.dirty { " M x\n" } else { "" }.into());
                }
                if joined.starts_with("for-each-ref ") {
                    return Ok(format!("{}\n", "a".repeat(40)));
                }
                if joined.starts_with("rev-parse --verify") {
                    return Ok(String::new());
                }
                Ok(String::new())
            }
            .await?;
            Ok(GitOutput {
                success: true,
                code: Some(0),
                stdout,
                stderr: String::new(),
            })
        })
    }
}

#[test]
fn remote_target_roundtrip_preserves_ssh_identity_and_remote_path() {
    let target =
        RemoteSshTarget::parse("ssh://remote-user@example.invalid:2222/remote/repo%20root")
            .unwrap();
    assert_eq!(target.host, "example.invalid");
    assert_eq!(target.user.as_deref(), Some("remote-user"));
    assert_eq!(target.port, Some(2222));
    assert_eq!(target.path, Path::new("/remote/repo root"));
    assert_eq!(
        RemoteSshTarget::parse(target.uri()).unwrap(),
        target,
        "the persisted URI must retain the exact SSH identity"
    );
    assert!(RemoteSshTarget::parse("ssh://user:secret@example.invalid/repo").is_err());
    assert!(RemoteSshTarget::parse("file:///remote/repo").is_err());
    let default_port = RemoteSshTarget::parse("ssh://example.invalid:22/remote/repo").unwrap();
    assert_eq!(default_port.port, Some(22));
    assert_eq!(default_port.uri(), "ssh://example.invalid:22/remote/repo");
    assert_eq!(
        RemoteSshTarget::new(
            "example.invalid",
            None,
            Some(22),
            PathBuf::from("/remote/repo"),
        )
        .unwrap()
        .port,
        Some(22)
    );
}

#[test]
fn first_packet_zoned_ipv6_workspace_preserves_remote_ssh_identity() {
    let uri = "ssh://remote-user@[fe80::1%25en0]:2222/remote/repo%20root";
    let request = pb::AgentRunRequest {
        conversation_state: Some(pb::ConversationStateStructure {
            previous_workspace_uris: vec![uri.into()],
            subagent_runs_by_parent_tool_call_id: std::collections::HashMap::from([(
                "tool-1".into(),
                pb::SubagentRunState {
                    subagent_id: Some("remote-child".into()),
                    ..Default::default()
                },
            )]),
            ..Default::default()
        }),
        subagent_type_name: Some(BEST_OF_N_SUBAGENT.into()),
        transcript_parent_conversation_id: Some("parent".into()),
        ..Default::default()
    };

    let child = best_of_n_child(&request, identity("tool-1")).unwrap();
    let WorkspaceKind::Remote(target) = child.workspace else {
        panic!("zoned SSH workspace must remain remote");
    };
    assert_eq!(target.host, "[fe80::1%25en0]");
    assert_eq!(target.ssh_host(), "fe80::1%en0");
    assert_eq!(target.user.as_deref(), Some("remote-user"));
    assert_eq!(target.port, Some(2222));
    assert_eq!(target.path, Path::new("/remote/repo root"));
    assert_eq!(target.uri(), uri);
}

#[test]
fn remote_ipv6_targets_preserve_uri_identity_and_project_openssh_hosts() {
    let loopback = RemoteSshTarget::parse("ssh://[::1]/remote/repo").unwrap();
    assert_eq!(loopback.host, "[::1]");
    assert_eq!(loopback.ssh_host(), "::1");
    assert_eq!(loopback.user, None);
    assert_eq!(loopback.port, None);
    assert_eq!(loopback.uri(), "ssh://[::1]/remote/repo");

    let explicit =
        RemoteSshTarget::parse("ssh://remote-user@[2001:db8::1]:22/remote/repo").unwrap();
    assert_eq!(explicit.host, "[2001:db8::1]");
    assert_eq!(explicit.ssh_host(), "2001:db8::1");
    assert_eq!(explicit.user.as_deref(), Some("remote-user"));
    assert_eq!(explicit.port, Some(22));

    let zoned_uri = "ssh://remote-user@[fe80::1%25en0]:2222/remote/repo";
    let (validated, _) = validate_ipv6_zone(zoned_uri).unwrap();
    assert_eq!(validated, "ssh://remote-user@[fe80::1]:2222/remote/repo");
    let zoned = RemoteSshTarget::parse(zoned_uri).unwrap();
    assert_eq!(zoned.host, "[fe80::1%25en0]");
    assert_eq!(zoned.ssh_host(), "fe80::1%en0");
    assert_eq!(zoned.user.as_deref(), Some("remote-user"));
    assert_eq!(zoned.port, Some(2222));
    assert_eq!(
        zoned.uri(),
        "ssh://remote-user@[fe80::1%25en0]:2222/remote/repo"
    );

    for invalid in [
        "ssh://[::1/remote/repo",
        "ssh://[::1]]/remote/repo",
        "ssh://[::1]suffix/remote/repo",
        "ssh://[fe80::1%25]/remote/repo",
        "ssh://[fe80::1%25en%2F0]/remote/repo",
        "ssh://[fe80::1%en0]/remote/repo",
    ] {
        assert!(
            RemoteSshTarget::parse(invalid).is_err(),
            "invalid IPv6 authority must be rejected: {invalid}"
        );
    }
}

#[tokio::test]
async fn remote_fixture_runs_only_remote_git_and_never_touches_local_paths() {
    let directory = tempfile::tempdir().unwrap();
    let store = store(&directory).await;
    let fake = FakeRemote::new("remote-head");
    let manager = WorktreeManager::new(
        store.clone(),
        directory.path().to_path_buf(),
        Some(fake.clone()),
    );
    let remote_root = PathBuf::from("/remote/repo");
    let prepared = manager
        .prepare_child(PrepareChild {
            remote_handle: None,
            conversation_id: "remote-child".into(),
            request_id: "r1".into(),
            identity: identity("tool-1"),
            workspace: WorkspaceKind::Remote(remote_target(remote_root.clone())),
        })
        .await
        .unwrap();
    assert!(prepared.remote);
    assert_eq!(
        prepared.repo_root,
        "ssh://remote-user@example.invalid:2222/remote/repo"
    );
    assert!(!remote_root.exists());
    let calls = fake.calls.lock().unwrap().clone();
    assert!(calls
        .iter()
        .any(|args| args.join(" ").starts_with("worktree add")));
    assert!(calls.iter().all(|args| {
        !args
            .iter()
            .any(|arg| arg.contains(directory.path().to_str().unwrap()))
    }));
}
#[tokio::test]
async fn per_row_removal_keeps_the_remaining_ownership_after_a_failure() {
    let directory = tempfile::tempdir().unwrap();
    let repo = repository(&directory);
    let (store, manager) = manager(&directory).await;
    manager
        .prepare_child(prepare(&repo, "first", "r1", "tool-1"))
        .await
        .unwrap();
    let second = manager
        .prepare_child(prepare(&repo, "second", "r2", "tool-2"))
        .await
        .unwrap();
    store.clear_worktree_active("first", "r1").await.unwrap();
    store.clear_worktree_active("second", "r2").await.unwrap();
    let rows = manager.preflight_reset().await.unwrap();
    assert_eq!(rows.len(), 2);
    std::fs::write(Path::new(&second.worktree_path).join("dirty.txt"), "x").unwrap();

    let first = rows
        .iter()
        .find(|row| row.conversation_id == "first")
        .unwrap();
    let second = rows
        .iter()
        .find(|row| row.conversation_id == "second")
        .unwrap();
    manager.remove_preflighted(first).await.unwrap();
    assert!(manager.remove_preflighted(second).await.is_err());
    assert!(!Path::new(&first.worktree_path).exists());
    assert!(store.worktree("first").await.unwrap().is_none());
    assert!(Path::new(&second.worktree_path).join("dirty.txt").exists());
    assert!(store.worktree("second").await.unwrap().is_some());
}

#[tokio::test]
async fn preflight_reset_refuses_a_git_locked_worktree() {
    let directory = tempfile::tempdir().unwrap();
    let repo = repository(&directory);
    let (store, manager) = manager(&directory).await;
    let row = manager
        .prepare_child(prepare(&repo, "child", "r1", "tool"))
        .await
        .unwrap();
    store.clear_worktree_active("child", "r1").await.unwrap();
    git(&repo, &["worktree", "lock", &row.worktree_path]);
    let error = manager.preflight_reset().await.unwrap_err();
    assert!(error.to_string().contains("locked"));
    assert!(Path::new(&row.worktree_path).exists());
}

#[tokio::test]
async fn remote_fixture_removes_through_remote_git_only() {
    let directory = tempfile::tempdir().unwrap();
    let store = store(&directory).await;
    let fake = FakeRemote::new("remote-head");
    let manager = WorktreeManager::new(
        store.clone(),
        directory.path().to_path_buf(),
        Some(fake.clone()),
    );
    let prepared = manager
        .prepare_child(PrepareChild {
            remote_handle: None,
            conversation_id: "remote-child".into(),
            request_id: "r1".into(),
            identity: identity("tool-1"),
            workspace: WorkspaceKind::Remote(remote_target(PathBuf::from("/remote/repo"))),
        })
        .await
        .unwrap();
    store
        .clear_worktree_active("remote-child", "r1")
        .await
        .unwrap();
    manager.remove_worktree(&prepared).await.unwrap();
    store.delete_worktree("remote-child").await.unwrap();
    assert!(!PathBuf::from("/remote/repo").exists());
    let calls = fake.calls.lock().unwrap().clone();
    assert!(calls
        .iter()
        .any(|args| args.join(" ").starts_with("worktree remove")));
    assert!(calls
        .iter()
        .any(|args| args.join(" ").starts_with("branch -D")));
}

#[tokio::test]
async fn pause_cancel_pressure_never_deletes_a_paused_worktree() {
    let directory = tempfile::tempdir().unwrap();
    let repo = repository(&directory);
    let (store, manager) = manager(&directory).await;
    for round in 0..100 {
        let child = format!("race-{round}");
        let request = format!("request-{round}");
        let tool = format!("tool-{round}");
        let prepared = manager
            .prepare_child(prepare(&repo, &child, &request, &tool))
            .await
            .unwrap();
        let path = PathBuf::from(&prepared.worktree_path);
        let pauser = manager.clone();
        let settler = manager.clone();
        let pause_child = child.clone();
        let pause_request = request.clone();
        let settle_child = child.clone();
        let settle_request = request.clone();
        let (paused, _) = tokio::join!(
            async move {
                pauser
                    .pause_for_model_switch(&pause_child, &pause_request)
                    .await
            },
            async move {
                settler
                    .child_turn_ended(&settle_child, &settle_request, false)
                    .await
            }
        );
        let row = store.worktree(&child).await.unwrap();
        match paused {
            Ok(row) => {
                assert_eq!(row.state(), WorktreeState::Paused, "round {round}");
                assert!(store.worktree(&child).await.unwrap().is_some());
                assert!(path.exists(), "pause won but directory was removed");
            }
            Err(_) => {
                // The child turn settled first: only a completed settle removes
                // the row and directory, and the later pause must fail.
                assert!(
                    row.is_none(),
                    "round {round}: pause failed but the row survived"
                );
                assert!(
                    !path.exists(),
                    "round {round}: settled row kept its directory"
                );
            }
        }
        if let Some(row) = store.worktree(&child).await.unwrap() {
            if path.exists() {
                manager.remove_worktree(&row).await.unwrap();
            }
            store.delete_worktree(&child).await.unwrap();
        }
    }
}

#[tokio::test]
async fn pause_landing_between_the_child_read_and_clear_keeps_paused_ownership() {
    let directory = tempfile::tempdir().unwrap();
    let repo = repository(&directory);
    let (store, manager) = manager(&directory).await;
    let prepared = manager
        .prepare_child(prepare(&repo, "child", "r1", "tool-1"))
        .await
        .unwrap();
    let path = PathBuf::from(&prepared.worktree_path);
    // Deterministic gate: the pause lands after `child_turn_ended` has read the
    // Active row and before its conditional clear. This is the exact
    // interleaving that used to settle a paused worktree.
    let gate = store.clone();
    manager.set_after_child_turn_read_hook(Box::new(move || {
        Box::pin(async move {
            gate.pause_worktree("child", "r1").await.unwrap();
        })
    }));
    assert_eq!(
        manager.child_turn_ended("child", "r1", false).await,
        WorktreeCleanupOutcome::RetainedPaused
    );
    let row = store.worktree("child").await.unwrap().unwrap();
    assert_eq!(row.state(), WorktreeState::Paused);
    assert!(row.active_request_id.is_none());
    assert!(path.exists());
    assert_eq!(manager.settle_count(), 0);
}

#[tokio::test]
async fn pause_before_the_child_turn_ends_keeps_the_paused_worktree() {
    let directory = tempfile::tempdir().unwrap();
    let repo = repository(&directory);
    let (store, manager) = manager(&directory).await;
    let prepared = manager
        .prepare_child(prepare(&repo, "child", "r1", "tool-1"))
        .await
        .unwrap();
    let path = PathBuf::from(&prepared.worktree_path);
    manager.pause_for_model_switch("child", "r1").await.unwrap();
    assert_eq!(
        manager.child_turn_ended("child", "r1", false).await,
        WorktreeCleanupOutcome::RetainedPaused
    );
    let row = store.worktree("child").await.unwrap().unwrap();
    assert_eq!(row.state(), WorktreeState::Paused);
    assert!(row.active_request_id.is_none());
    assert!(path.exists());
    assert_eq!(manager.settle_count(), 0);
}

#[tokio::test]
async fn child_turn_settles_once_before_a_late_pause() {
    let directory = tempfile::tempdir().unwrap();
    let repo = repository(&directory);
    let (store, manager) = manager(&directory).await;
    let prepared = manager
        .prepare_child(prepare(&repo, "child", "r1", "tool-1"))
        .await
        .unwrap();
    let path = PathBuf::from(&prepared.worktree_path);
    manager.child_turn_ended("child", "r1", false).await;
    assert!(store.worktree("child").await.unwrap().is_none());
    assert!(!path.exists());
    assert_eq!(manager.settle_count(), 1);

    let error = manager
        .pause_for_model_switch("child", "r1")
        .await
        .unwrap_err();
    assert!(error.to_string().contains("missing"), "{error}");
    assert!(store.worktree("child").await.unwrap().is_none());
    assert!(!path.exists());
    assert_eq!(
        manager.settle_count(),
        1,
        "a late pause must not settle again"
    );
}

#[tokio::test]
async fn paused_resume_failure_restores_pause_and_keeps_the_directory() {
    let directory = tempfile::tempdir().unwrap();
    let repo = repository(&directory);
    let (store, manager) = manager(&directory).await;
    let prepared = manager
        .prepare_child(prepare(&repo, "child", "r1", "tool-1"))
        .await
        .unwrap();
    let path = PathBuf::from(&prepared.worktree_path);
    std::fs::write(path.join("partial.txt"), "partial").unwrap();
    manager.pause_for_model_switch("child", "r1").await.unwrap();

    let resumed = manager
        .prepare_child(prepare(&repo, "child", "r2", "tool-2"))
        .await
        .unwrap();
    assert_eq!(resumed.origin, PreparedOrigin::Existing { paused: true });
    assert_eq!(
        manager.abandon_child(&resumed, "r2").await,
        WorktreeCleanupOutcome::RetainedPaused
    );
    let row = store.worktree("child").await.unwrap().unwrap();
    assert_eq!(row.state(), WorktreeState::Paused);
    assert_eq!(row.pause_reason.as_deref(), Some("model-switch"));
    assert!(path.join("partial.txt").exists());

    let resumed = manager
        .prepare_child(prepare(&repo, "child", "r3", "tool-3"))
        .await
        .unwrap();
    manager
        .activate_prepared_child(&resumed, "r3", "tool-3")
        .await
        .unwrap();
    assert_eq!(
        manager.abandon_child(&resumed, "r3").await,
        WorktreeCleanupOutcome::RetainedPaused
    );
    let row = store.worktree("child").await.unwrap().unwrap();
    assert_eq!(row.state(), WorktreeState::Paused);
    assert!(path.join("partial.txt").exists());

    let fresh = manager
        .prepare_child(prepare(&repo, "fresh", "r4", "tool-4"))
        .await
        .unwrap();
    let fresh_path = PathBuf::from(&fresh.worktree_path);
    assert_eq!(
        manager.abandon_child(&fresh, "r4").await,
        WorktreeCleanupOutcome::Cleaned
    );
    assert!(store.worktree("fresh").await.unwrap().is_none());
    assert!(!fresh_path.exists());
}

#[tokio::test]
async fn abandon_keeps_adopted_and_resumed_ownership() {
    let directory = tempfile::tempdir().unwrap();
    let repo = repository(&directory);
    let (store, manager) = manager(&directory).await;
    let plan = Worktrees::plan("adopted", &repo, false);
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            &plan.branch,
            plan.path.to_str().unwrap(),
            "HEAD",
        ],
    );
    let adopted = manager
        .prepare_child(prepare(&repo, "adopted", "r1", "tool-1"))
        .await
        .unwrap();
    assert_eq!(adopted.origin, PreparedOrigin::Adopted);
    manager.abandon_child(&adopted, "r1").await;
    let row = store.worktree("adopted").await.unwrap().unwrap();
    assert_eq!(row.state(), WorktreeState::Incomplete);
    assert!(row.active_request_id.is_none());
    assert!(plan.path.exists());

    let resumed = manager
        .prepare_child(prepare(&repo, "adopted", "r2", "tool-2"))
        .await
        .unwrap();
    assert_eq!(resumed.origin, PreparedOrigin::Existing { paused: false });
    manager.abandon_child(&resumed, "r2").await;
    let row = store.worktree("adopted").await.unwrap().unwrap();
    assert_eq!(row.state(), WorktreeState::Incomplete);
    assert!(row.active_request_id.is_none());
    assert!(plan.path.exists());
}

#[tokio::test]
async fn startup_with_a_temporarily_missing_repo_keeps_ownership_and_recovers_later() {
    let directory = tempfile::tempdir().unwrap();
    let repo = repository(&directory);
    let (store, manager) = manager(&directory).await;
    manager
        .prepare_child(prepare(&repo, "child", "r1", "tool-1"))
        .await
        .unwrap();
    drop(manager);
    drop(store);
    let moved = directory.path().join("repo-moved");
    std::fs::rename(&repo, &moved).unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("worktree.db").display()
    ))
    .await
    .unwrap();
    let manager = WorktreeManager::new(store.clone(), directory.path().to_path_buf(), None);
    let report = manager.reconcile_startup().await.unwrap();
    assert_eq!(report.active_cleared, 0);
    assert!(report
        .unverified
        .iter()
        .any(|entry| entry.starts_with("child:")));
    let row = store.worktree("child").await.unwrap().unwrap();
    assert_eq!(row.active_request_id.as_deref(), Some("r1"));

    std::fs::rename(&moved, &repo).unwrap();
    let report = manager.reconcile_startup().await.unwrap();
    assert_eq!(report.active_cleared, 1);
    let row = store.worktree("child").await.unwrap().unwrap();
    assert_eq!(row.state(), WorktreeState::Incomplete);
    assert!(Path::new(&row.worktree_path).is_dir());
}

#[tokio::test]
async fn branch_absence_is_distinct_from_an_unverifiable_repository() {
    let directory = tempfile::tempdir().unwrap();
    let repo = repository(&directory).canonicalize().unwrap();
    let (store, manager) = manager(&directory).await;
    let plan = Worktrees::plan("child", &repo, false);
    // Both ref stores are readable: the loose target is absent and a real
    // packed-refs file contains no target either, so absence is proven.
    git(&repo, &["pack-refs", "--all"]);
    assert!(repo.join(".git/packed-refs").is_file());
    assert!(!manager.branch_exists(&plan).await.unwrap());

    // The repo root still exists but is no longer a Git repository: the probe
    // must fail instead of reporting the branch as absent.
    let moved = directory.path().join("repo-moved");
    std::fs::rename(&repo, &moved).unwrap();
    std::fs::create_dir(&repo).unwrap();
    assert!(manager.branch_exists(&plan).await.is_err());

    store
        .insert_worktree(&NewWorktree {
            conversation_id: "child".into(),
            parent_conversation_id: "parent".into(),
            parent_tool_call_id: "tool".into(),
            current_parent_tool_call_id: "tool".into(),
            repo_root: repo.to_string_lossy().into_owned(),
            worktree_path: plan.path.to_string_lossy().into_owned(),
            branch: plan.branch.clone(),
            base_commit: "0123456789012345678901234567890123456789".into(),
            remote: false,
            active_request_id: Some("r1".into()),
            created_at_ms: 1,
        })
        .await
        .unwrap();
    let row = store.worktree("child").await.unwrap().unwrap();
    assert!(manager.remove_worktree(&row).await.is_err());
    assert!(
        store.worktree("child").await.unwrap().is_some(),
        "an unverifiable branch must never drop ownership"
    );
}

#[cfg(unix)]
async fn assert_unreadable_refs_keep_ownership(packed: bool) {
    let directory = tempfile::tempdir().unwrap();
    let repo = repository(&directory).canonicalize().unwrap();
    let (store, manager) = manager(&directory).await;
    let prepared = manager
        .prepare_child(prepare(&repo, "child", "r1", "tool-1"))
        .await
        .unwrap();
    git(
        &repo,
        &["worktree", "remove", "--force", &prepared.worktree_path],
    );
    let protected = if packed {
        git(&repo, &["pack-refs", "--all"]);
        repo.join(".git/packed-refs")
    } else {
        repo.join(".git/refs/heads")
    };
    let plan = Worktrees::plan("child", &repo, false);
    assert!(manager.branch_exists(&plan).await.unwrap());

    let denied = PermissionGuard::deny(protected.clone());
    if packed {
        assert!(
            std::fs::read(&protected).is_err(),
            "mode-000 packed-refs is readable; the permission path is not under test"
        );
    } else {
        assert!(
            std::fs::read_dir(&protected).is_err(),
            "mode-000 refs/heads is searchable; the permission path is not under test"
        );
    }
    let report = manager.reconcile_startup().await.unwrap();
    assert_eq!(report.removed, 0);
    assert_eq!(report.active_cleared, 0);
    assert_eq!(report.kept, 1);
    assert!(report.unverified.iter().any(|entry| {
        entry.starts_with("child:") && entry.contains("path absence also unverifiable")
    }));
    let row = store.worktree("child").await.unwrap().unwrap();
    assert_eq!(row.state(), WorktreeState::Active);
    assert_eq!(row.active_request_id.as_deref(), Some("r1"));

    store.clear_worktree_active("child", "r1").await.unwrap();
    assert!(
        manager.remove_worktree(&row).await.is_err(),
        "delete_branch must not treat an unreadable ref as absent"
    );
    assert!(
        manager.preflight_reset().await.is_err(),
        "preflight must verify a missing path's branch before any cleanup"
    );
    assert!(store.worktree("child").await.unwrap().is_some());

    denied.restore();
    assert!(manager.branch_exists(&plan).await.unwrap());
    let rows = manager.preflight_reset().await.unwrap();
    assert_eq!(rows.len(), 1);
    manager.remove_preflighted(&rows[0]).await.unwrap();
    assert!(store.worktree("child").await.unwrap().is_none());
    assert!(!manager.branch_exists(&plan).await.unwrap());
}

#[cfg(unix)]
#[tokio::test]
async fn unreadable_loose_refs_keep_startup_delete_and_preflight_ownership() {
    assert_unreadable_refs_keep_ownership(false).await;
}

#[cfg(unix)]
#[tokio::test]
async fn unreadable_packed_refs_keep_startup_delete_and_preflight_ownership() {
    assert_unreadable_refs_keep_ownership(true).await;
}

#[cfg(unix)]
#[tokio::test]
async fn prepare_create_failure_keeps_ownership_when_refs_are_unreadable() {
    let directory = tempfile::tempdir().unwrap();
    let repo = repository(&directory).canonicalize().unwrap();
    let (store, manager) = manager(&directory).await;
    let plan = Worktrees::plan("child", &repo, false);
    git(&repo, &["branch", &plan.branch, "HEAD"]);
    git(&repo, &["pack-refs", "--all"]);
    std::fs::create_dir_all(repo.join(".git/refs/heads/cursor/best-of-n")).unwrap();
    let protected = repo.join(".git/refs/heads/cursor");
    let denied = PermissionGuard::deny(protected.clone());
    assert!(
        std::fs::read_dir(&protected).is_err(),
        "mode-000 ref parent is searchable; the permission path is not under test"
    );

    let error = manager
        .prepare_child(prepare(&repo, "child", "r1", "tool-1"))
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("branch state is unverifiable"),
        "{error}"
    );
    assert!(!plan.path.exists());
    let row = store.worktree("child").await.unwrap().unwrap();
    assert_eq!(row.state(), WorktreeState::Incomplete);
    assert!(row.active_request_id.is_none());

    denied.restore();
    assert!(manager.branch_exists(&plan).await.unwrap());
    let rows = manager.preflight_reset().await.unwrap();
    manager.remove_preflighted(&rows[0]).await.unwrap();
    assert!(store.worktree("child").await.unwrap().is_none());
}

#[tokio::test]
async fn an_unreadable_worktree_path_keeps_ownership_unverified() {
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    let repo = repository(&directory).canonicalize().unwrap();
    let (store, manager) = manager(&directory).await;
    manager
        .prepare_child(prepare(&repo, "child", "r1", "tool-1"))
        .await
        .unwrap();
    let container = Worktrees::container(&repo);
    std::fs::set_permissions(&container, std::fs::Permissions::from_mode(0o000)).unwrap();
    let report = manager.reconcile_startup().await.unwrap();
    std::fs::set_permissions(&container, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(report.removed, 0);
    assert_eq!(report.kept, 1);
    assert!(report.unverified.iter().any(|entry| {
        entry.starts_with("child:") && entry.contains("cannot check worktree path")
    }));
    let row = store.worktree("child").await.unwrap().unwrap();
    assert_eq!(row.state(), WorktreeState::Active);
    assert_eq!(row.active_request_id.as_deref(), Some("r1"));

    store.clear_worktree_active("child", "r1").await.unwrap();
    std::fs::set_permissions(&container, std::fs::Permissions::from_mode(0o000)).unwrap();
    let error = manager.preflight_reset().await.unwrap_err();
    std::fs::set_permissions(&container, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        error.to_string().contains("cannot check worktree path"),
        "{error}"
    );
    assert!(store.worktree("child").await.unwrap().is_some());
}

#[tokio::test]
async fn startup_keeps_ownership_when_the_repo_root_is_no_longer_git() {
    let directory = tempfile::tempdir().unwrap();
    let repo = repository(&directory).canonicalize().unwrap();
    let (store, manager) = manager(&directory).await;
    manager
        .prepare_child(prepare(&repo, "child", "r1", "tool-1"))
        .await
        .unwrap();
    drop(manager);
    drop(store);
    let moved = directory.path().join("repo-moved");
    std::fs::rename(&repo, &moved).unwrap();
    std::fs::create_dir(&repo).unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("worktree.db").display()
    ))
    .await
    .unwrap();
    let manager = WorktreeManager::new(store.clone(), directory.path().to_path_buf(), None);
    let report = manager.reconcile_startup().await.unwrap();
    assert_eq!(report.removed, 0);
    assert_eq!(report.active_cleared, 0);
    assert_eq!(report.kept, 1);
    assert!(report.unverified.iter().any(|entry| {
        entry.starts_with("child:") && entry.contains("path absence also unverifiable")
    }));
    let row = store.worktree("child").await.unwrap().unwrap();
    assert_eq!(row.state(), WorktreeState::Active);
    assert_eq!(row.active_request_id.as_deref(), Some("r1"));
}

#[tokio::test]
async fn remote_active_owner_is_cleared_on_startup_and_can_resume() {
    let directory = tempfile::tempdir().unwrap();
    let store = store(&directory).await;
    let fake = FakeRemote::new("remote-head");
    let manager = WorktreeManager::new(
        store.clone(),
        directory.path().to_path_buf(),
        Some(fake.clone()),
    );
    manager
        .prepare_child(PrepareChild {
            remote_handle: None,
            conversation_id: "remote-child".into(),
            request_id: "r1".into(),
            identity: identity("tool-1"),
            workspace: WorkspaceKind::Remote(remote_target(PathBuf::from("/remote/repo"))),
        })
        .await
        .unwrap();
    drop(manager);
    drop(store);
    let store = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("worktree.db").display()
    ))
    .await
    .unwrap();
    let manager = WorktreeManager::new(store.clone(), directory.path().to_path_buf(), Some(fake));
    let report = manager.reconcile_startup().await.unwrap();
    assert_eq!(report.active_cleared, 1);
    let row = store.worktree("remote-child").await.unwrap().unwrap();
    assert_eq!(row.state(), WorktreeState::Incomplete);
    assert!(row.active_request_id.is_none());

    let resumed = manager
        .prepare_child(PrepareChild {
            remote_handle: None,
            conversation_id: "remote-child".into(),
            request_id: "r2".into(),
            identity: identity("tool-2"),
            workspace: WorkspaceKind::Remote(remote_target(PathBuf::from("/remote/repo"))),
        })
        .await
        .unwrap();
    assert_eq!(resumed.active_request_id.as_deref(), Some("r2"));
    let error = manager
        .prepare_child(PrepareChild {
            remote_handle: None,
            conversation_id: "remote-child".into(),
            request_id: "r3".into(),
            identity: identity("tool-3"),
            workspace: WorkspaceKind::Remote(
                RemoteSshTarget::new(
                    "other.invalid",
                    Some("remote-user".into()),
                    Some(2222),
                    PathBuf::from("/remote/repo"),
                )
                .unwrap(),
            ),
        })
        .await
        .unwrap_err();
    assert!(error.to_string().contains("changed its Remote SSH target"));
}

#[tokio::test]
async fn completed_worktree_ignores_late_errors_and_duplicate_results() {
    let directory = tempfile::tempdir().unwrap();
    let repo = repository(&directory);
    let (store, manager) = manager(&directory).await;
    let prepared = manager
        .prepare_child(prepare(&repo, "child", "r1", "tool-1"))
        .await
        .unwrap();
    store
        .complete_worktree("child", "r1", now_ms())
        .await
        .unwrap();
    manager.observe_exec(&dispatch_event(7, "tool-1")).await;
    manager.observe_exec(&result_event(7, false)).await;
    assert_eq!(
        manager.dispatch_result("parent", "tool-1"),
        Some(DispatchResult::Error("child failed".into())),
        "a completed row must still observe the late Error"
    );
    manager.observe_exec(&result_event(7, true)).await;
    manager.observe_exec(&result_event(7, false)).await;
    assert_eq!(
        manager.dispatch_result("parent", "tool-1"),
        Some(DispatchResult::Error("child failed".into())),
        "duplicate results must not replace the first outcome"
    );
    let row = store.worktree("child").await.unwrap().unwrap();
    assert_eq!(row.state(), WorktreeState::Completed);
    assert!(Path::new(&row.worktree_path).exists());
    assert!(Path::new(&prepared.worktree_path).exists());
}

#[tokio::test]
async fn deterministic_orphan_is_adopted_and_invalid_orphan_is_quarantined() {
    let directory = tempfile::tempdir().unwrap();
    let repo = repository(&directory);
    let (store, manager) = manager(&directory).await;
    let plan = Worktrees::plan("adopted", &repo, false);
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            &plan.branch,
            plan.path.to_str().unwrap(),
            "HEAD",
        ],
    );
    let adopted = manager
        .prepare_child(prepare(&repo, "adopted", "r1", "tool-1"))
        .await
        .unwrap();
    assert_eq!(adopted.origin, PreparedOrigin::Adopted);
    assert_eq!(adopted.active_request_id.as_deref(), Some("r1"));
    assert!(Path::new(&adopted.worktree_path).is_dir());

    let invalid = Worktrees::plan("invalid", &repo, false);
    std::fs::create_dir_all(&invalid.path).unwrap();
    std::fs::write(invalid.path.join("keep.txt"), "keep").unwrap();
    assert!(manager
        .prepare_child(prepare(&repo, "invalid", "r2", "tool-2"))
        .await
        .is_err());
    let row = store.worktree("invalid").await.unwrap().unwrap();
    assert_eq!(row.state(), WorktreeState::Incomplete);
    assert!(invalid.path.join("keep.txt").exists());
    assert!(manager.preflight_reset().await.is_err());
}

#[tokio::test]
async fn ownership_inserted_before_create_is_removed_when_no_worktree_exists() {
    let directory = tempfile::tempdir().unwrap();
    let repo = repository(&directory).canonicalize().unwrap();
    let (store, manager) = manager(&directory).await;
    let plan = Worktrees::plan("crashed", &repo, false);
    store
        .insert_worktree(&NewWorktree {
            conversation_id: "crashed".into(),
            parent_conversation_id: "parent".into(),
            parent_tool_call_id: "tool".into(),
            current_parent_tool_call_id: "tool".into(),
            repo_root: repo.to_string_lossy().into_owned(),
            worktree_path: plan.path.to_string_lossy().into_owned(),
            branch: plan.branch.clone(),
            base_commit: git(&repo, &["rev-parse", "HEAD"]),
            remote: false,
            active_request_id: Some("r1".into()),
            created_at_ms: 1,
        })
        .await
        .unwrap();
    let report = manager.reconcile_startup().await.unwrap();
    assert_eq!(report.removed, 1);
    assert!(store.worktree("crashed").await.unwrap().is_none());
}

#[tokio::test]
async fn remove_refuses_a_worktree_replaced_by_a_symlink() {
    let directory = tempfile::tempdir().unwrap();
    let repo = repository(&directory);
    let (store, manager) = manager(&directory).await;
    let prepared = manager
        .prepare_child(prepare(&repo, "child", "r1", "tool-1"))
        .await
        .unwrap();
    store.clear_worktree_active("child", "r1").await.unwrap();
    let path = PathBuf::from(&prepared.worktree_path);
    std::fs::remove_dir_all(&path).unwrap();
    let external = directory.path().join("external");
    std::fs::create_dir(&external).unwrap();
    std::fs::write(external.join("keep.txt"), "keep").unwrap();
    std::os::unix::fs::symlink(&external, &path).unwrap();
    let row = store.worktree("child").await.unwrap().unwrap();
    assert!(manager.remove_worktree(&row).await.is_err());
    assert!(external.join("keep.txt").exists());
    assert!(store.worktree("child").await.unwrap().is_some());
}

#[tokio::test]
async fn remote_git_failures_preserve_or_remove_ownership_as_appropriate() {
    let directory = tempfile::tempdir().unwrap();
    let store = store(&directory).await;
    let add_failure = FakeRemote::failing("remote-head", "worktree add");
    let manager = WorktreeManager::new(
        store.clone(),
        directory.path().to_path_buf(),
        Some(add_failure),
    );
    assert!(manager
        .prepare_child(PrepareChild {
            remote_handle: None,
            conversation_id: "remote-child".into(),
            request_id: "r1".into(),
            identity: identity("tool-1"),
            workspace: WorkspaceKind::Remote(remote_target(PathBuf::from("/remote/repo"))),
        })
        .await
        .is_err());
    assert!(store.worktree("remote-child").await.unwrap().is_none());
    assert!(!PathBuf::from("/remote/repo").exists());

    let fake = FakeRemote::new("remote-head");
    let manager = WorktreeManager::new(store.clone(), directory.path().to_path_buf(), Some(fake));
    manager
        .prepare_child(PrepareChild {
            remote_handle: None,
            conversation_id: "remote-child".into(),
            request_id: "r2".into(),
            identity: identity("tool-2"),
            workspace: WorkspaceKind::Remote(remote_target(PathBuf::from("/remote/repo"))),
        })
        .await
        .unwrap();
    store
        .clear_worktree_active("remote-child", "r2")
        .await
        .unwrap();
    let row = store.worktree("remote-child").await.unwrap().unwrap();

    for needle in ["worktree list", "status --porcelain", "worktree remove"] {
        let failing = FakeRemote::failing("remote-head", needle);
        let manager =
            WorktreeManager::new(store.clone(), directory.path().to_path_buf(), Some(failing));
        assert!(manager.remove_worktree(&row).await.is_err(), "{needle}");
        assert!(store.worktree("remote-child").await.unwrap().is_some());
    }
}

#[tokio::test]
async fn dispatch_results_match_request_turn_and_exec_id() {
    let directory = tempfile::tempdir().unwrap();
    let repo = repository(&directory);
    let (store, manager) = manager(&directory).await;
    manager
        .prepare_child(prepare(&repo, "child", "r1", "tool-1"))
        .await
        .unwrap();
    manager.child_turn_ended("child", "r1", true).await;
    manager.observe_exec(&dispatch_event(7, "tool-1")).await;
    let mut stale = result_event(7, true);
    stale.request_id = "parent-other".into();
    stale.turn_id = "turn-other".into();
    manager.observe_exec(&stale).await;
    let row = store.worktree("child").await.unwrap().unwrap();
    assert_eq!(row.state(), WorktreeState::Incomplete);
    manager.observe_exec(&result_event(8, true)).await;
    let row = store.worktree("child").await.unwrap().unwrap();
    assert_eq!(
        row.state(),
        WorktreeState::Incomplete,
        "a result with an unrecorded exec id must be ignored"
    );
    assert_eq!(manager.dispatch_result("parent", "tool-1"), None);
    manager.observe_exec(&result_event(7, true)).await;
    let row = store.worktree("child").await.unwrap().unwrap();
    assert_eq!(row.state(), WorktreeState::Completed);
}

#[tokio::test]
async fn late_task_error_after_the_turn_end_settles_the_incomplete_row_once() {
    let directory = tempfile::tempdir().unwrap();
    let repo = repository(&directory);
    let (store, manager) = manager(&directory).await;
    let prepared = manager
        .prepare_child(prepare(&repo, "child", "r1", "tool-1"))
        .await
        .unwrap();
    let path = PathBuf::from(&prepared.worktree_path);
    manager.child_turn_ended("child", "r1", true).await;
    assert_eq!(
        store.worktree("child").await.unwrap().unwrap().state(),
        WorktreeState::Incomplete
    );
    assert_eq!(manager.settle_count(), 0);

    manager.observe_exec(&dispatch_event(7, "tool-1")).await;
    manager.observe_exec(&result_event(7, false)).await;

    // The Error must reach `record_dispatch_result`/`apply_dispatch_result`;
    // a stale request id would leave this None and the row Incomplete.
    assert_eq!(
        manager.dispatch_result("parent", "tool-1"),
        Some(DispatchResult::Error("child failed".into()))
    );
    assert!(store.worktree("child").await.unwrap().is_none());
    assert!(!path.exists());
    assert_eq!(manager.settle_count(), 1);
}

#[tokio::test]
async fn a_matching_late_task_error_never_settles_a_paused_worktree() {
    let directory = tempfile::tempdir().unwrap();
    let repo = repository(&directory);
    let (store, manager) = manager(&directory).await;
    let prepared = manager
        .prepare_child(prepare(&repo, "child", "r1", "tool-1"))
        .await
        .unwrap();
    let path = PathBuf::from(&prepared.worktree_path);
    manager.child_turn_ended("child", "r1", true).await;
    manager.pause_for_model_switch("child", "r1").await.unwrap();

    manager.observe_exec(&dispatch_event(7, "tool-1")).await;
    manager.observe_exec(&result_event(7, false)).await;

    assert_eq!(
        manager.dispatch_result("parent", "tool-1"),
        Some(DispatchResult::Error("child failed".into()))
    );
    let row = store.worktree("child").await.unwrap().unwrap();
    assert_eq!(row.state(), WorktreeState::Paused);
    assert_eq!(row.pause_reason.as_deref(), Some("model-switch"));
    assert!(row.active_request_id.is_none());
    assert!(path.exists());
    assert!(!git(&repo, &["rev-parse", "--verify", &row.branch]).is_empty());
    assert_eq!(manager.settle_count(), 0);
}

#[tokio::test]
async fn late_task_error_and_pause_never_double_settle() {
    let directory = tempfile::tempdir().unwrap();
    let repo = repository(&directory);
    let (store, manager) = manager(&directory).await;
    let mut settled_rounds = 0;
    for round in 0..20 {
        let child = format!("late-{round}");
        let request = format!("late-request-{round}");
        let tool = format!("late-tool-{round}");
        let prepared = manager
            .prepare_child(prepare(&repo, &child, &request, &tool))
            .await
            .unwrap();
        let path = PathBuf::from(&prepared.worktree_path);
        manager.child_turn_ended(&child, &request, true).await;
        manager.observe_exec(&dispatch_event(7, &tool)).await;
        let failure = result_event(7, false);
        let pauser = manager.clone();
        let observer = manager.clone();
        let pause_child = child.clone();
        let pause_request = request.clone();
        let (paused, _) = tokio::join!(
            async move {
                pauser
                    .pause_for_model_switch(&pause_child, &pause_request)
                    .await
            },
            async move { observer.observe_exec(&failure).await }
        );
        assert_eq!(
            manager.dispatch_result("parent", &tool),
            Some(DispatchResult::Error("child failed".into())),
            "round {round}: the late Error was dropped instead of reaching apply_dispatch_result"
        );
        match paused {
            Ok(row) => {
                assert_eq!(row.state(), WorktreeState::Paused, "round {round}");
                assert!(store.worktree(&child).await.unwrap().is_some());
                assert!(
                    path.exists(),
                    "round {round}: pause won but directory was removed"
                );
            }
            Err(_) => {
                // Only the Error's settle can make the pause fail: row and
                // directory must be gone, and that round settled exactly once.
                assert!(
                    store.worktree(&child).await.unwrap().is_none(),
                    "round {round}: pause failed but the row survived"
                );
                assert!(
                    !path.exists(),
                    "round {round}: settled row kept its directory"
                );
                settled_rounds += 1;
            }
        }
        if let Some(row) = store.worktree(&child).await.unwrap() {
            manager.remove_worktree(&row).await.unwrap();
            store.delete_worktree(&child).await.unwrap();
        }
    }
    assert_eq!(
        manager.settle_count(),
        settled_rounds,
        "each losing race must settle exactly once"
    );
}

#[tokio::test]
async fn orphan_branch_is_quarantined_and_reset_removes_it() {
    let directory = tempfile::tempdir().unwrap();
    let repo = repository(&directory);
    let (store, manager) = manager(&directory).await;
    let plan = Worktrees::plan("branch-only", &repo, false);
    git(&repo, &["branch", &plan.branch, "HEAD"]);
    assert!(manager
        .prepare_child(prepare(&repo, "branch-only", "r1", "tool-1"))
        .await
        .is_err());
    let row = store.worktree("branch-only").await.unwrap().unwrap();
    assert_eq!(row.state(), WorktreeState::Incomplete);
    let rows = manager.preflight_reset().await.unwrap();
    assert_eq!(rows.len(), 1);
    manager.remove_preflighted(&rows[0]).await.unwrap();
    assert!(store.worktree("branch-only").await.unwrap().is_none());
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["rev-parse", "--verify", &plan.branch])
        .output()
        .unwrap();
    assert!(!output.status.success());
}

#[test]
fn native_best_of_n_child_has_no_parent_run_map() {
    let request = pb::AgentRunRequest {
        conversation_state: Some(pb::ConversationStateStructure {
            previous_workspace_uris: vec!["file:///tmp/fixture".into()],
            ..Default::default()
        }),
        subagent_type_name: Some(BEST_OF_N_SUBAGENT.into()),
        transcript_parent_conversation_id: Some("parent".into()),
        ..Default::default()
    };
    let child = best_of_n_child(&request, identity("native-tool")).unwrap();
    assert_eq!(child.identity.parent_tool_call_id, "native-tool");
    assert_eq!(
        child.workspace,
        WorkspaceKind::Local(PathBuf::from("/tmp/fixture"))
    );
}

#[test]
fn native_child_workspace_comes_from_current_request_context() {
    let request = pb::AgentRunRequest {
        conversation_state: Some(pb::ConversationStateStructure::default()),
        action: Some(pb::ConversationAction {
            action: Some(pb::conversation_action::Action::UserMessageAction(
                pb::UserMessageAction {
                    request_context: Some(pb::RequestContext {
                        env: Some(pb::RequestContextEnv {
                            workspace_paths: vec!["/tmp/current-fixture".into()],
                            project_folder: "/tmp/cursor-state-directory".into(),
                            ..Default::default()
                        }),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )),
            ..Default::default()
        }),
        subagent_type_name: Some(BEST_OF_N_SUBAGENT.into()),
        ..Default::default()
    };
    let child = best_of_n_child(&request, identity("native-tool")).unwrap();
    assert_eq!(
        child.workspace,
        WorkspaceKind::Local(PathBuf::from("/tmp/current-fixture"))
    );
}
