use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use prost::Message;

use super::*;
use crate::{
    cursor::protocol::{connect, proto::agent::v1 as pb},
    worktree::{ChildIdentity, PrepareChild, WorktreeManager, Worktrees, BEST_OF_N_SUBAGENT},
};

fn shell_result(id: u32, exec_id: String, code: i32, stdout: &str, stderr: &str) -> Vec<u8> {
    let result = if code == 0 {
        pb::shell_result::Result::Success(pb::ShellSuccess {
            exit_code: code,
            stdout: stdout.into(),
            stderr: stderr.into(),
            ..Default::default()
        })
    } else {
        pb::shell_result::Result::Failure(pb::ShellFailure {
            exit_code: code,
            stdout: stdout.into(),
            stderr: stderr.into(),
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
    .encode_to_vec()
}

fn shell_failure_result(id: u32, exec_id: String, code: i32) -> Vec<u8> {
    pb::AgentClientMessage {
        message: Some(pb::agent_client_message::Message::ExecClientMessage(
            pb::ExecClientMessage {
                id,
                exec_id,
                message: Some(pb::exec_client_message::Message::ShellResult(
                    pb::ShellResult {
                        result: Some(pb::shell_result::Result::Failure(pb::ShellFailure {
                            exit_code: code,
                            stderr: "failed".into(),
                            ..Default::default()
                        })),
                        ..Default::default()
                    },
                )),
                ..Default::default()
            },
        )),
    }
    .encode_to_vec()
}

#[tokio::test]
async fn production_adapter_preserves_remote_command_status() {
    let remote = BidiRemoteGit::default();
    let handle = TransportHandle::pending("request", "child", "turn");
    remote
        .bind(
            "child",
            Path::new("/remote/repo"),
            Some(Arc::clone(&handle)),
        )
        .unwrap();
    let mut output = handle.subscribe().unwrap();
    let running = {
        let remote = remote.clone();
        tokio::spawn(async move {
            remote
                .run(
                    "child",
                    Path::new("/remote/repo"),
                    &["status".into(), "--porcelain".into()],
                )
                .await
        })
    };
    let frame = output.recv().await.unwrap();
    let message: pb::AgentServerMessage = connect::decode_unary(&frame).unwrap();
    let Some(pb::agent_server_message::Message::ExecServerMessage(exec)) = message.message else {
        panic!("expected hidden Exec");
    };
    let Some(pb::exec_server_message::Message::ShellArgs(args)) = exec.message else {
        panic!("expected ShellArgs");
    };
    assert_eq!(args.command, "LC_ALL=C git status --porcelain");
    assert_eq!(args.working_directory, "/remote/repo");
    assert!(args.skip_approval);
    assert!(args.close_stdin);
    handle
        .send_client_message(shell_result(exec.id, exec.exec_id, 7, "partial", "denied"))
        .await
        .unwrap();
    let output = running.await.unwrap().unwrap();
    assert!(!output.success);
    assert_eq!(output.code, Some(7));
    assert_eq!(output.stdout, "partial");
    assert_eq!(output.stderr, "denied");
}

#[tokio::test]
async fn failure_variant_is_not_success_even_with_a_zero_exit_code() {
    let remote = BidiRemoteGit::default();
    let handle = TransportHandle::pending("request", "child", "turn");
    remote
        .bind(
            "child",
            Path::new("/remote/repo"),
            Some(Arc::clone(&handle)),
        )
        .unwrap();
    let mut output = handle.subscribe().unwrap();
    let running = {
        let remote = remote.clone();
        tokio::spawn(async move {
            remote
                .run("child", Path::new("/remote/repo"), &["status".into()])
                .await
        })
    };
    let frame = output.recv().await.unwrap();
    let message: pb::AgentServerMessage = connect::decode_unary(&frame).unwrap();
    let Some(pb::agent_server_message::Message::ExecServerMessage(exec)) = message.message else {
        panic!("expected hidden Exec");
    };
    handle
        .send_client_message(shell_failure_result(exec.id, exec.exec_id, 0))
        .await
        .unwrap();
    assert!(!running.await.unwrap().unwrap().success);
}

#[tokio::test]
async fn production_adapter_requires_a_bound_child_channel() {
    let remote = BidiRemoteGit::default();
    let error = remote
        .run("missing", Path::new("/remote/repo"), &["status".into()])
        .await
        .unwrap_err();
    assert!(error.to_string().contains("no bound child Bidi channel"));
    let error = remote
        .bind("child", Path::new("/remote/repo"), None)
        .unwrap_err();
    assert!(error.to_string().contains("requires a child Bidi channel"));
}

#[tokio::test]
async fn hidden_shell_rejects_late_and_forced_responses() {
    let handle = TransportHandle::pending("request", "child", "turn");
    let mut output = handle.subscribe().unwrap();
    let running = {
        let handle = Arc::clone(&handle);
        tokio::spawn(async move {
            handle
                .request_hidden_shell(
                    "git status".into(),
                    "/remote/repo".into(),
                    Duration::from_millis(20),
                )
                .await
        })
    };
    let frame = output.recv().await.unwrap();
    let message: pb::AgentServerMessage = connect::decode_unary(&frame).unwrap();
    let Some(pb::agent_server_message::Message::ExecServerMessage(exec)) = message.message else {
        panic!("expected hidden Exec");
    };
    assert!(running.await.unwrap().is_err());
    handle
        .send_client_message(shell_result(exec.id, exec.exec_id.clone(), 0, "late", ""))
        .await
        .unwrap();
    let error = handle
        .send_client_message(shell_result(exec.id, exec.exec_id, 0, "duplicate", ""))
        .await
        .unwrap_err();
    assert!(error
        .to_string()
        .contains("unknown remote shell response id"));
}

#[tokio::test]
async fn dropping_a_hidden_shell_request_abandons_the_pending_id() {
    let handle = TransportHandle::pending("request", "child", "turn");
    let mut output = handle.subscribe().unwrap();
    let running = {
        let handle = Arc::clone(&handle);
        tokio::spawn(async move {
            handle
                .request_hidden_shell(
                    "git status".into(),
                    "/remote/repo".into(),
                    Duration::from_secs(30),
                )
                .await
        })
    };
    let frame = output.recv().await.unwrap();
    let message: pb::AgentServerMessage = connect::decode_unary(&frame).unwrap();
    let Some(pb::agent_server_message::Message::ExecServerMessage(exec)) = message.message else {
        panic!("expected hidden Exec");
    };
    running.abort();
    let _ = running.await;
    handle
        .send_client_message(shell_result(exec.id, exec.exec_id.clone(), 0, "late", ""))
        .await
        .unwrap();
    let error = handle
        .send_client_message(shell_result(exec.id, exec.exec_id, 0, "duplicate", ""))
        .await
        .unwrap_err();
    assert!(error
        .to_string()
        .contains("unknown remote shell response id"));
}

#[tokio::test]
async fn from_store_prepares_and_removes_only_through_the_child_bidi() {
    let directory = tempfile::tempdir().unwrap();
    let store = crate::store::Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("worktree.db").display()
    ))
    .await
    .unwrap();
    let manager = WorktreeManager::from_store(store.clone()).unwrap();
    let handle = TransportHandle::pending("request", "remote-child", "turn");
    let mut output = handle.subscribe().unwrap();
    let root = PathBuf::from("/remote/repo");
    let plan = Worktrees::plan("remote-child", &root, true);
    let head = "a".repeat(40);
    let commands = Arc::new(Mutex::new(Vec::new()));
    let responder = {
        let handle = Arc::clone(&handle);
        let commands = Arc::clone(&commands);
        let plan = plan.clone();
        let head = head.clone();
        tokio::spawn(async move {
            while let Some(frame) = output.recv().await {
                let message: pb::AgentServerMessage = connect::decode_unary(&frame).unwrap();
                let Some(pb::agent_server_message::Message::ExecServerMessage(exec)) =
                    message.message
                else {
                    continue;
                };
                let Some(pb::exec_server_message::Message::ShellArgs(args)) = exec.message else {
                    panic!("expected ShellArgs");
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
                handle
                    .send_client_message(shell_result(exec.id, exec.exec_id, 0, &stdout, ""))
                    .await
                    .unwrap();
            }
        })
    };
    let prepared = manager
        .prepare_child(PrepareChild {
            conversation_id: "remote-child".into(),
            request_id: "request".into(),
            identity: ChildIdentity {
                subagent_kind: BEST_OF_N_SUBAGENT.into(),
                parent_conversation_id: "parent".into(),
                parent_tool_call_id: "tool".into(),
            },
            workspace: crate::worktree::WorkspaceKind::Remote(
                crate::worktree::RemoteSshTarget::new(
                    "example.invalid",
                    Some("remote-user".into()),
                    Some(2222),
                    root.clone(),
                )
                .unwrap(),
            ),
            remote_handle: Some(handle),
        })
        .await
        .unwrap();
    manager.remove_worktree(&prepared.record).await.unwrap();
    responder.abort();
    let commands = commands.lock().unwrap().clone();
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
    assert!(!root.exists());
}

#[test]
fn posix_arguments_cannot_inject_another_command() {
    assert_eq!(posix_argument("status"), "status");
    assert_eq!(
        posix_argument("x; touch /tmp/pwned"),
        "'x; touch /tmp/pwned'"
    );
    assert_eq!(posix_argument("a'b"), "'a'\"'\"'b'");
}
