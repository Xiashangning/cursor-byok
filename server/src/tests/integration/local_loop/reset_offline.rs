//! Offline reset with both process leases and real Git/SQLite.

use std::{
    path::{Path, PathBuf},
    process::Command,
};

use cursor_server::{
    lease::DatabaseLease,
    local_loop::lease::LocalLoopLease,
    maintenance::reset_offline_with_settings_path,
    store::{NewWorktree, Store},
    worktree::{
        ChildIdentity, PrepareChild, WorkspaceKind, WorktreeManager, Worktrees, BEST_OF_N_SUBAGENT,
    },
};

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

async fn instance(directory: &tempfile::TempDir) -> (Store, PathBuf, WorktreeManager) {
    let database = directory.path().join("cursor-byok.db");
    let store = Store::connect(&format!("sqlite://{}", database.display()))
        .await
        .unwrap();
    std::fs::create_dir_all(directory.path().join("local-loop")).unwrap();
    std::fs::create_dir_all(directory.path().join("cache/web")).unwrap();
    let manager = WorktreeManager::new(store.clone(), directory.path().to_path_buf(), None);
    (store, database, manager)
}

fn identity(tool: &str) -> ChildIdentity {
    ChildIdentity {
        subagent_kind: BEST_OF_N_SUBAGENT.into(),
        parent_conversation_id: "parent".into(),
        parent_tool_call_id: tool.into(),
    }
}

#[tokio::test]
async fn reset_removes_a_registered_local_worktree_and_keeps_configuration() {
    let directory = tempfile::tempdir().unwrap();
    let (store, database, manager) = instance(&directory).await;
    let repo = repository(directory.path());
    manager
        .prepare_child(PrepareChild {
            remote_handle: None,
            conversation_id: "child".into(),
            request_id: "request".into(),
            identity: identity("tool"),
            workspace: WorkspaceKind::Local(repo.clone()),
        })
        .await
        .unwrap();
    store
        .clear_worktree_active("child", "request")
        .await
        .unwrap();
    let row = store.worktree("child").await.unwrap().unwrap();
    assert!(Path::new(&row.worktree_path).is_dir());
    sqlx::query(
        "INSERT INTO model_configs(
            model_hash, sort_order, display_name, model_type, base_url, api_key,
            tooltip_data, model_id, created_at_ms, updated_at_ms)
         VALUES ('model-hash', 0, 'Model', 'openai', 'https://provider.invalid/v1',
                 'secret', 'Model', 'upstream', 1, 1)",
    )
    .execute(store.pool())
    .await
    .unwrap();

    let settings = directory.path().join("cursor-settings.json");
    let report = reset_offline_with_settings_path(&database, &settings)
        .await
        .unwrap();
    assert_eq!(report.worktrees_removed, 1);
    assert!(!directory.path().join("local-loop").exists());
    assert!(!directory.path().join("cache").exists());
    assert!(!Path::new(&row.worktree_path).exists());
    let reopened = Store::connect(&format!("sqlite://{}", database.display()))
        .await
        .unwrap();
    assert!(reopened.worktree("child").await.unwrap().is_none());
    assert_eq!(reopened.models().await.unwrap().len(), 1);
}

struct SshFixture {
    root: PathBuf,
    config: PathBuf,
    path: PathBuf,
}

struct SshFixtureOptions<'a> {
    host: &'a str,
    user: Option<&'a str>,
    port: Option<&'a str>,
    fail_branch: bool,
    gate: bool,
    fail_submodule: bool,
}

impl SshFixture {
    fn new(root: &Path, data_dir: &Path, repo: &Path, fail_branch: bool, gate: bool) -> Self {
        Self::with_options(
            root,
            data_dir,
            repo,
            SshFixtureOptions {
                host: "fixture.invalid",
                user: Some("remote-user"),
                port: Some("2222"),
                fail_branch,
                gate,
                fail_submodule: false,
            },
        )
    }

    fn with_options(
        root: &Path,
        data_dir: &Path,
        repo: &Path,
        options: SshFixtureOptions<'_>,
    ) -> Self {
        let root = root.join("ssh-fixture");
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let config = data_dir
            .canonicalize()
            .unwrap()
            .join("remote-ssh")
            .join("ssh-config");
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(&config, "# managed SSH fixture\n").unwrap();
        let metadata = root.join("fixture.json");
        std::fs::write(
            &metadata,
            serde_json::to_vec(&serde_json::json!({
                "config": config,
                "host": options.host,
                "user": options.user,
                "port": options.port,
                "repo": repo,
                "log": root.join("commands.jsonl"),
                "fail_branch": root.join("branch-failed"),
                "fail_branch_once": options.fail_branch,
                "fail_submodule": root.join("submodule-failed"),
                "fail_submodule_once": options.fail_submodule,
                "gate": options.gate,
                "started": root.join("started"),
                "release": root.join("release"),
            }))
            .unwrap(),
        )
        .unwrap();
        let executable = bin.join("ssh");
        std::fs::write(&executable, r#"#!/usr/bin/env python3
import json, os, shlex, subprocess, sys, time
from pathlib import Path

with open(os.environ["SSH_FIXTURE"], encoding="utf-8") as source:
    fixture = json.load(source)
args = sys.argv[1:]
with open(fixture["log"], "a", encoding="utf-8") as log:
    log.write(json.dumps(args) + "\n")
def value(flag):
    index = args.index(flag)
    return args[index + 1]
assert value("-F") == fixture["config"]
if fixture["user"] is None:
    assert "-l" not in args
else:
    assert value("-l") == fixture["user"]
if fixture["port"] is None:
    assert "-p" not in args
else:
    assert value("-p") == fixture["port"]
assert args[args.index("--") + 1] == fixture["host"]
assert "BatchMode=yes" in args
assert "ControlMaster=no" in args
assert "ControlPath=none" in args
assert "PermitLocalCommand=no" in args
command = shlex.split(args[-1])
assert command[:3] == ["LC_ALL=C", "git", "-C"]
cwd = command[3]
assert os.path.isabs(cwd)
assert cwd == fixture["repo"] or cwd.startswith(fixture["repo"] + os.sep)
git_args = command[4:]
if fixture["gate"] and not os.path.exists(fixture["started"]):
    Path(fixture["started"]).write_text("ssh process running", encoding="utf-8")
    deadline = time.time() + 15
    while not os.path.exists(fixture["release"]):
        if time.time() > deadline:
            raise RuntimeError("timed out waiting for lease assertions")
        time.sleep(0.02)
if git_args == ["submodule", "status"] and fixture["fail_submodule_once"] and not os.path.exists(fixture["fail_submodule"]):
    Path(fixture["fail_submodule"]).write_text("failed once", encoding="utf-8")
    print("scripted remote submodule inspection failure", file=sys.stderr)
    sys.exit(1)
if git_args[:2] == ["branch", "-D"] and fixture["fail_branch_once"] and not os.path.exists(fixture["fail_branch"]):
    Path(fixture["fail_branch"]).write_text("failed once", encoding="utf-8")
    print("scripted remote branch deletion failure", file=sys.stderr)
    sys.exit(1)
environment = dict(os.environ, LC_ALL="C")
result = subprocess.run(["git", "-C", cwd] + git_args, env=environment, capture_output=True, text=True)
sys.stdout.write(result.stdout)
sys.stderr.write(result.stderr)
sys.exit(result.returncode)
"#)
        .unwrap();
        let mut permissions = std::fs::metadata(&executable).unwrap().permissions();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            permissions.set_mode(0o700);
        }
        std::fs::set_permissions(&executable, permissions).unwrap();
        let path = PathBuf::from(format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").unwrap()
        ));
        Self { root, config, path }
    }

    fn command(&self, database: &Path) -> Command {
        let mut command = Command::new(CLI);
        command
            .args(["reset", database.to_str().unwrap()])
            .env("PATH", &self.path)
            .env("SSH_FIXTURE", self.root.join("fixture.json"))
            .env(
                "CURSOR_BYOK_TEST_SETTINGS_PATH",
                self.root.join("cursor-settings.json"),
            );
        command
    }

    fn run(&self, database: &Path) -> std::process::Output {
        self.command(database).output().unwrap()
    }

    fn commands(&self) -> Vec<Vec<String>> {
        std::fs::read_to_string(self.root.join("commands.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

async fn remote_worktree(
    store: &Store,
    directory: &Path,
) -> (PathBuf, cursor_server::worktree::WorktreePlan) {
    let (repo, plan, _) = remote_worktree_with_identity(
        store,
        directory,
        "fixture.invalid",
        Some("remote-user".into()),
        Some(2222),
    )
    .await;
    (repo, plan)
}

async fn remote_worktree_with_identity(
    store: &Store,
    directory: &Path,
    host: &str,
    user: Option<String>,
    port: Option<u16>,
) -> (
    PathBuf,
    cursor_server::worktree::WorktreePlan,
    cursor_server::worktree::RemoteSshTarget,
) {
    let root = directory.join("remote root");
    std::fs::create_dir(&root).unwrap();
    let repo = repository(&root).canonicalize().unwrap();
    let plan = Worktrees::plan("remote", &repo, true);
    let head = git(&repo, &["rev-parse", "HEAD"]);
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            &plan.branch,
            plan.path.to_str().unwrap(),
        ],
    );
    let authority = format!(
        "{}{}{}",
        user.as_deref()
            .map(|user| format!("{user}@"))
            .unwrap_or_default(),
        host,
        port.map(|port| format!(":{port}")).unwrap_or_default(),
    );
    let path = url::Url::from_file_path(&repo).unwrap();
    let target = cursor_server::worktree::RemoteSshTarget::parse(&format!(
        "ssh://{authority}{}",
        path.path()
    ))
    .unwrap();
    store
        .insert_worktree(&NewWorktree {
            conversation_id: "remote".into(),
            parent_conversation_id: "parent".into(),
            parent_tool_call_id: "tool".into(),
            current_parent_tool_call_id: "tool".into(),
            repo_root: target.uri().into(),
            worktree_path: plan.path.to_string_lossy().into_owned(),
            branch: plan.branch.clone(),
            base_commit: head,
            remote: true,
            active_request_id: None,
            created_at_ms: 1,
        })
        .await
        .unwrap();
    (repo, plan, target)
}

#[tokio::test]
async fn cli_remote_reset_uses_direct_ssh_and_retries_partial_branch_cleanup() {
    let directory = tempfile::tempdir().unwrap();
    let (store, database, manager) = instance(&directory).await;
    let (repo, plan) = remote_worktree(&store, directory.path()).await;
    let fixture = SshFixture::new(directory.path(), directory.path(), &repo, true, false);
    drop(manager);
    store.pool().close().await;

    let first = fixture.run(&database);
    assert!(!first.status.success());
    assert!(String::from_utf8_lossy(&first.stderr).contains("ownership for remote is retained"));
    assert!(!plan.path.exists());
    assert!(directory.path().join("local-loop").exists());
    let reopened = Store::connect(&format!("sqlite://{}", database.display()))
        .await
        .unwrap();
    assert!(reopened.worktree("remote").await.unwrap().is_some());
    reopened.pool().close().await;

    let before_second = fixture.commands().len();
    let second = fixture.run(&database);
    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    assert!(!plan.path.exists());
    let branch = Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{}", plan.branch),
        ])
        .output()
        .unwrap();
    assert_eq!(branch.status.code(), Some(1));
    let commands = fixture.commands();
    assert_eq!(
        commands
            .iter()
            .filter(|args| args
                .last()
                .is_some_and(|command| command.contains(" branch -D ")))
            .count(),
        2
    );
    assert_eq!(
        commands
            .iter()
            .filter(|args| args
                .last()
                .is_some_and(|command| command.contains(" worktree remove ")))
            .count(),
        1
    );
    assert!(commands.iter().all(|args| {
        args.contains(&fixture.config.to_string_lossy().into_owned())
            && args.contains(&"fixture.invalid".into())
            && args.contains(&"remote-user".into())
            && args.contains(&"2222".into())
    }));
    assert!(commands.iter().any(|args| args
        .last()
        .is_some_and(|command| command.contains(" submodule status"))));
    assert!(!commands[before_second..].iter().any(|args| args
        .last()
        .is_some_and(|command| command.contains(" submodule status"))));
}

#[tokio::test]
async fn cli_remote_ipv6_reset_preserves_zoned_identity_and_projects_openssh_hosts() {
    for (host, user, port, expected_host) in [
        ("[::1]", None, None, "::1"),
        (
            "[2001:db8::1]",
            Some("remote-user"),
            Some(22),
            "2001:db8::1",
        ),
        (
            "[fe80::1%25en0]",
            Some("remote-user"),
            Some(2222),
            "fe80::1%en0",
        ),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let (store, database, manager) = instance(&directory).await;
        let (repo, _plan, target) = remote_worktree_with_identity(
            &store,
            directory.path(),
            host,
            user.map(str::to_owned),
            port,
        )
        .await;
        let persisted = store.worktree("remote").await.unwrap().unwrap();
        assert_eq!(persisted.repo_root, target.uri());
        assert_eq!(target.host, host);
        assert_eq!(target.user.as_deref(), user);
        assert_eq!(target.port, port);
        assert_eq!(target.path, repo);
        let fixture = SshFixture::with_options(
            directory.path(),
            directory.path(),
            &repo,
            SshFixtureOptions {
                host: expected_host,
                user,
                port: port.map(|port| if port == 22 { "22" } else { "2222" }),
                fail_branch: false,
                gate: false,
                fail_submodule: false,
            },
        );
        drop(manager);
        store.pool().close().await;

        let output = fixture.run(&database);
        assert!(
            output.status.success(),
            "IPv6 reset failed for {host}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let commands = fixture.commands();
        let first = commands.first().unwrap();
        assert_eq!(
            first[first.iter().position(|arg| arg == "--").unwrap() + 1],
            expected_host
        );
        assert!(first.iter().all(|arg| arg != host));
        if let Some(user) = user {
            assert!(first.contains(&user.to_owned()));
        }
        if let Some(port) = port {
            assert!(first.iter().any(|arg| arg == &port.to_string()));
        }
    }
}

#[tokio::test]
async fn cli_remote_submodule_probe_failure_is_retained_and_retryable() {
    let directory = tempfile::tempdir().unwrap();
    let (store, database, manager) = instance(&directory).await;
    let (repo, plan) = remote_worktree(&store, directory.path()).await;
    let fixture = SshFixture::with_options(
        directory.path(),
        directory.path(),
        &repo,
        SshFixtureOptions {
            host: "fixture.invalid",
            user: Some("remote-user"),
            port: Some("2222"),
            fail_branch: false,
            gate: false,
            fail_submodule: true,
        },
    );
    drop(manager);
    store.pool().close().await;

    let first = fixture.run(&database);
    assert!(!first.status.success());
    assert!(String::from_utf8_lossy(&first.stderr).contains("submodule inspection failure"));
    assert!(plan.path.exists());
    assert!(directory.path().join("local-loop").exists());
    let reopened = Store::connect(&format!("sqlite://{}", database.display()))
        .await
        .unwrap();
    assert!(reopened.worktree("remote").await.unwrap().is_some());
    reopened.pool().close().await;
    assert!(!fixture.commands().iter().any(|args| args
        .last()
        .is_some_and(|command| command.contains(" worktree remove "))));

    let second = fixture.run(&database);
    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    assert!(!plan.path.exists());
}

#[tokio::test]
async fn cli_remote_submodules_block_the_whole_batch_before_local_or_remote_deletion() {
    let directory = tempfile::tempdir().unwrap();
    let (store, database, manager) = instance(&directory).await;
    let local_repo = repository(directory.path());
    manager
        .prepare_child(PrepareChild {
            remote_handle: None,
            conversation_id: "local-child".into(),
            request_id: "local-request".into(),
            identity: identity("local-tool"),
            workspace: WorkspaceKind::Local(local_repo),
        })
        .await
        .unwrap();
    store
        .clear_worktree_active("local-child", "local-request")
        .await
        .unwrap();
    sqlx::query(
        "UPDATE best_of_n_worktrees SET created_at_ms = 0 WHERE conversation_id = 'local-child'",
    )
    .execute(store.pool())
    .await
    .unwrap();
    let local = store.worktree("local-child").await.unwrap().unwrap();
    assert_eq!(
        store.worktrees().await.unwrap()[0].conversation_id,
        "local-child"
    );
    let (repo, plan) = remote_worktree(&store, directory.path()).await;
    let source_root = directory.path().join("submodule-source");
    std::fs::create_dir(&source_root).unwrap();
    let source = repository(&source_root);
    git(
        &plan.path,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            source.to_str().unwrap(),
            "modules/child",
        ],
    );
    git(
        &plan.path,
        &[
            "-c",
            "user.email=worktree@example.invalid",
            "-c",
            "user.name=Worktree Tests",
            "commit",
            "-q",
            "-m",
            "submodule",
        ],
    );
    let fixture = SshFixture::new(directory.path(), directory.path(), &repo, false, false);
    drop(manager);
    store.pool().close().await;

    let output = fixture.run(&database);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("has submodules"));
    assert!(Path::new(&local.worktree_path).exists());
    assert!(plan.path.join(".gitmodules").is_file());
    assert!(plan.path.join("modules/child").exists());
    assert!(directory.path().join("local-loop").exists());
    assert!(!fixture.commands().iter().any(|args| args
        .last()
        .is_some_and(|command| command.contains(" worktree remove "))));
    let reopened = Store::connect(&format!("sqlite://{}", database.display()))
        .await
        .unwrap();
    assert!(reopened.worktree("local-child").await.unwrap().is_some());
    assert!(reopened.worktree("remote").await.unwrap().is_some());
}

#[tokio::test]
async fn cli_direct_ssh_coexists_with_both_offline_leases() {
    let directory = tempfile::tempdir().unwrap();
    let (store, database, manager) = instance(&directory).await;
    let (repo, _plan) = remote_worktree(&store, directory.path()).await;
    let fixture = SshFixture::new(directory.path(), directory.path(), &repo, false, true);
    drop(manager);
    store.pool().close().await;

    let child = fixture.command(&database).spawn().unwrap();
    let started = fixture.root.join("started");
    for _ in 0..200 {
        if started.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(started.exists(), "direct SSH process did not start");
    assert!(DatabaseLease::acquire_path(&database).is_err());
    assert!(LocalLoopLease::acquire(directory.path()).is_err());
    std::fs::write(fixture.root.join("release"), "continue").unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
async fn reset_refuses_while_either_lease_is_held() {
    let directory = tempfile::tempdir().unwrap();
    let (store, database, manager) = instance(&directory).await;
    let repo = repository(directory.path());
    manager
        .prepare_child(PrepareChild {
            remote_handle: None,
            conversation_id: "child".into(),
            request_id: "request".into(),
            identity: identity("tool"),
            workspace: WorkspaceKind::Local(repo),
        })
        .await
        .unwrap();
    store
        .clear_worktree_active("child", "request")
        .await
        .unwrap();
    let row = store.worktree("child").await.unwrap().unwrap();
    let settings = directory.path().join("cursor-settings.json");

    {
        let _lease = DatabaseLease::acquire_path(&database).unwrap();
        assert!(reset_offline_with_settings_path(&database, &settings)
            .await
            .is_err());
    }
    {
        let _lease = LocalLoopLease::acquire(directory.path()).unwrap();
        assert!(reset_offline_with_settings_path(&database, &settings)
            .await
            .is_err());
    }
    assert!(Path::new(&row.worktree_path).exists());
    assert!(store.worktree("child").await.unwrap().is_some());
}

#[tokio::test]
async fn cli_remote_reset_without_ssh_config_fails_closed_without_local_git() {
    let directory = tempfile::tempdir().unwrap();
    let (store, database, manager) = instance(&directory).await;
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
    drop(manager);
    store.pool().close().await;
    let output = run_cli(&["reset", database.to_str().unwrap()], &[]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("no direct SSH channel config"));
    assert!(!Path::new("/remote/repo").exists());
    assert!(directory.path().join("local-loop").exists());
    let reopened = Store::connect(&format!("sqlite://{}", database.display()))
        .await
        .unwrap();
    assert!(reopened.worktree("remote").await.unwrap().is_some());
}

const CLI: &str = env!("CARGO_BIN_EXE_cursor-db-maintenance");

fn run_cli(args: &[&str], envs: &[(&str, &Path)]) -> std::process::Output {
    let mut command = Command::new(CLI);
    command.args(args).env(
        "CURSOR_BYOK_TEST_SETTINGS_PATH",
        std::env::temp_dir().join(format!(
            "cursor-byok-test-settings-{}.json",
            std::process::id()
        )),
    );
    for (key, value) in envs {
        command.env(key, value);
    }
    command.output().unwrap()
}

#[test]
fn cli_help_and_missing_database_are_explicit() {
    let help = run_cli(&["--help"], &[]);
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("reset <database>"));

    let missing = run_cli(&["reset"], &[]);
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("database path"));
}

#[tokio::test]
async fn cli_reset_removes_the_same_state_as_the_library_entry() {
    let directory = tempfile::tempdir().unwrap();
    let (store, database, manager) = instance(&directory).await;
    let repo = repository(directory.path());
    manager
        .prepare_child(PrepareChild {
            remote_handle: None,
            conversation_id: "child".into(),
            request_id: "request".into(),
            identity: identity("tool"),
            workspace: WorkspaceKind::Local(repo),
        })
        .await
        .unwrap();
    store
        .clear_worktree_active("child", "request")
        .await
        .unwrap();
    let row = store.worktree("child").await.unwrap().unwrap();
    sqlx::query(
        "INSERT INTO model_configs(
            model_hash, sort_order, display_name, model_type, base_url, api_key,
            tooltip_data, model_id, created_at_ms, updated_at_ms)
         VALUES ('model-hash', 0, 'Model', 'openai', 'https://provider.invalid/v1',
                 'secret', 'Model', 'upstream', 1, 1)",
    )
    .execute(store.pool())
    .await
    .unwrap();
    drop(manager);
    store.pool().close().await;

    let output = run_cli(&["reset", database.to_str().unwrap()], &[]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("reset complete"));
    assert!(!Path::new(&row.worktree_path).exists());
    let reopened = Store::connect(&format!("sqlite://{}", database.display()))
        .await
        .unwrap();
    assert!(reopened.worktree("child").await.unwrap().is_none());
    assert_eq!(reopened.models().await.unwrap().len(), 1);
}

#[tokio::test]
async fn cli_dirty_reset_fails_before_deleting_anything() {
    let directory = tempfile::tempdir().unwrap();
    let (store, database, manager) = instance(&directory).await;
    let repo = repository(directory.path());
    manager
        .prepare_child(PrepareChild {
            remote_handle: None,
            conversation_id: "child".into(),
            request_id: "request".into(),
            identity: identity("tool"),
            workspace: WorkspaceKind::Local(repo),
        })
        .await
        .unwrap();
    store
        .clear_worktree_active("child", "request")
        .await
        .unwrap();
    let row = store.worktree("child").await.unwrap().unwrap();
    std::fs::write(Path::new(&row.worktree_path).join("dirty.txt"), "x").unwrap();
    drop(manager);
    store.pool().close().await;

    let output = run_cli(&["reset", database.to_str().unwrap()], &[]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("uncommitted"));
    assert!(Path::new(&row.worktree_path).join("dirty.txt").exists());
    assert!(directory.path().join("local-loop").exists());
}

#[tokio::test]
async fn cli_and_script_reject_a_symlinked_database() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("real.db");
    Store::connect(&format!("sqlite://{}", database.display()))
        .await
        .unwrap()
        .pool()
        .close()
        .await;
    let symlink = directory.path().join("linked.db");
    std::os::unix::fs::symlink(&database, &symlink).unwrap();

    let cli = run_cli(&["reset", symlink.to_str().unwrap()], &[]);
    assert!(!cli.status.success());
    assert!(String::from_utf8_lossy(&cli.stderr).contains("symbolic link"));

    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../clear-all-cache.sh");
    let output = Command::new("bash")
        .arg(script)
        .arg("--yes")
        .env("CURSOR_BYOK_DATA_DIR", directory.path())
        .env(
            "CURSOR_DATABASE_URL",
            format!("sqlite://{}", symlink.display()),
        )
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("符号链接"));
    assert!(symlink.exists());
}
