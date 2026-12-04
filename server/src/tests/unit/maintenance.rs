use std::path::{Path, PathBuf};

use super::*;
use crate::{
    lease::DatabaseLease,
    local_app::enable_remote_ssh_for_test,
    local_loop::lease::LocalLoopLease,
    model::{NewLlmCall, ProviderType},
    store::{NewWorktree, StorageResetResult, StorageResetStatus, Store},
    worktree::{ChildIdentity, PrepareChild, WorkspaceKind, WorktreeManager, BEST_OF_N_SUBAGENT},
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

fn write_file(root: &Path, relative: &str, bytes: &[u8]) -> PathBuf {
    let path = root.join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, bytes).unwrap();
    path
}

fn settings_path(directory: &tempfile::TempDir) -> PathBuf {
    directory.path().join("cursor-profile/settings.json")
}

async fn instance(directory: &tempfile::TempDir) -> (Store, PathBuf, WorktreeManager) {
    let database = directory.path().join("cursor-byok.db");
    let store = Store::connect(&format!("sqlite://{}", database.display()))
        .await
        .unwrap();
    std::fs::create_dir_all(directory.path().join("local-loop")).unwrap();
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

async fn clean_worktree(manager: &WorktreeManager, repo: &Path, id: &str, tool: &str) {
    manager
        .prepare_child(PrepareChild {
            remote_handle: None,
            conversation_id: id.into(),
            request_id: "request".into(),
            identity: identity(tool),
            workspace: WorkspaceKind::Local(repo.to_path_buf()),
        })
        .await
        .unwrap();
    manager
        .store()
        .clear_worktree_active(id, "request")
        .await
        .unwrap();
}

async fn seed_business_data(store: &Store) {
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
    sqlx::query(
        "INSERT INTO service_settings(setting_key, value_json) VALUES ('custom', '{\"value\":1}')",
    )
    .execute(store.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO conversation_routes(conversation_id, route, model_selection, subagent_kind)
         VALUES ('child', 'local', '{\"kind\":\"local\",\"id\":\"model-hash\",\"parameters\":{}}', 'best-of-n-runner')",
    )
    .execute(store.pool())
    .await
    .unwrap();
    store
        .start_llm_call(&NewLlmCall {
            call_id: "call".into(),
            invocation_id: "invocation".into(),
            conversation_id: "child".into(),
            provider_call_index: 0,
            model_hash: Some("model-hash".into()),
            provider_type: ProviderType::OpenAiChat,
            provider_url: "https://provider.invalid".into(),
            request_type: ProviderType::OpenAiChat,
            request_url: "https://provider.invalid/v1/chat/completions".into(),
            model_id: "upstream".into(),
            display_name: "Model".into(),
            reasoning_effort: None,
            context_window_tokens: None,
            fast: false,
            message_count: 1,
            tool_count: 0,
            detailed: true,
        })
        .await
        .unwrap();
}

async fn seed_remote_ssh(store: &Store, directory: &tempfile::TempDir, path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        path,
        serde_json::to_vec(&serde_json::json!({
            "editor.fontSize": 14,
            "http.proxy": "http://user.example:8080",
        }))
        .unwrap(),
    )
    .unwrap();
    let skills = directory.path().join("skills-source");
    enable_remote_ssh_for_test(
        path,
        &directory.path().join("remote-ssh"),
        "http://127.0.0.1:32123",
        32123,
        &skills,
    )
    .unwrap();
    store.set_cursor_takeover_enabled(false).await.unwrap();
}

fn create_controlled_targets(root: &Path) -> Vec<PathBuf> {
    vec![
        write_file(root, "local-loop/generated/manifest.json", &[0u8; 17]),
        write_file(root, "local-loop.pid", &[0u8; 19]),
        write_file(root, "service.runtime.json", &[0u8; 23]),
        write_file(root, "cursor-state.vscdb", &[0u8; 29]),
        write_file(root, "cache/web/page.txt", &[0u8; 7]),
        write_file(
            root,
            "cache/models/potion-code-16M-v2/model.safetensors",
            &[0u8; 2048],
        ),
        write_file(root, "rules/rule.md", &[0u8; 13]),
        write_file(root, "logs/cursor-byok.log", &[0u8; 11]),
    ]
}

#[test]
fn storage_reset_result_serializes_the_shared_contract() {
    let succeeded = StorageResetResult {
        status: StorageResetStatus::Succeeded,
        message: None,
        freed_bytes: 12,
    };
    assert_eq!(
        serde_json::to_value(&succeeded).unwrap(),
        serde_json::json!({"status": "succeeded", "message": null, "freed_bytes": 12})
    );
    let failed = StorageResetResult {
        status: StorageResetStatus::Failed,
        message: Some("stage".into()),
        freed_bytes: 0,
    };
    assert_eq!(
        serde_json::to_value(&failed).unwrap(),
        serde_json::json!({"status": "failed", "message": "stage", "freed_bytes": 0})
    );
}

#[test]
fn reset_scope_counts_only_the_controlled_direct_children() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    create_controlled_targets(root);
    write_file(root, "remote-ssh/ssh-config", &[0u8; 31]);
    let plugins = write_file(root, "plugins/account.json", &[0u8; 4096]);
    let ca = write_file(root, "ca/root.crt", &[0u8; 1024]);
    let previous = write_file(root, "ca.previous-1/root.crt", &[0u8; 512]);

    let expected = 17 + 19 + 23 + 29 + 7 + 2048 + 13 + 11 + 31;
    assert_eq!(reset_scope_bytes(root).unwrap(), expected);
    assert_eq!(crate::search::cache_bytes(root).unwrap(), 7);
    assert!(plugins.is_file());
    assert!(ca.is_file());
    assert!(previous.is_file());
}

#[test]
fn reset_scope_refuses_a_symlinked_target_without_following_it() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let outside = tempfile::tempdir().unwrap();
    let outside_file = outside.path().join("kept.txt");
    std::fs::write(&outside_file, b"kept").unwrap();
    std::os::unix::fs::symlink(outside.path(), root.join("rules")).unwrap();
    write_file(root, "cache/web/page.txt", b"page");

    let error = reset_scope_bytes(root).unwrap_err().to_string();
    assert!(error.contains("symbolic link"), "{error}");
    assert_eq!(std::fs::read(&outside_file).unwrap(), b"kept");
    assert!(root.join("cache/web/page.txt").is_file());
}

#[tokio::test]
async fn reset_removes_the_controlled_scope_and_keeps_configuration_plugins_ca_and_settings() {
    let directory = tempfile::tempdir().unwrap();
    let (store, database, manager) = instance(&directory).await;
    let root = directory.path();
    let repo = repository(root);
    clean_worktree(&manager, &repo, "child", "tool").await;
    seed_business_data(&store).await;
    let targets = create_controlled_targets(root);
    let settings = settings_path(&directory);
    seed_remote_ssh(&store, &directory, &settings).await;
    let plugins = write_file(root, "plugins/account.json", b"{\"account\":true}");
    let ca = write_file(root, "ca/root.crt", b"ca");
    let previous = write_file(root, "ca.previous-1/root.crt", b"previous");
    let worktree = store.worktree("child").await.unwrap().unwrap();

    let report = reset_offline_with_settings_path(&database, &settings)
        .await
        .unwrap();
    assert_eq!(report.worktrees_removed, 1);
    assert!(report.files_freed > 0);
    assert!(!Path::new(&worktree.worktree_path).exists());
    for target in targets {
        assert!(!target.exists(), "{} was not removed", target.display());
    }
    assert!(!root.join("cache").exists());
    assert!(!root.join("rules").exists());
    assert!(!root.join("remote-ssh").exists());
    assert!(!root.join("logs").exists());
    assert!(plugins.is_file());
    assert!(ca.is_file());
    assert!(previous.is_file());
    assert!(database.is_file());

    let restored_text = std::fs::read_to_string(&settings).unwrap();
    let restored: serde_json::Value =
        jsonc_parser::parse_to_serde_value(&restored_text, &Default::default()).unwrap();
    assert_eq!(
        restored,
        serde_json::json!({
            "editor.fontSize": 14,
            "http.proxy": "http://user.example:8080",
        })
    );

    let reopened = Store::connect(&format!("sqlite://{}", database.display()))
        .await
        .unwrap();
    assert!(reopened.worktree("child").await.unwrap().is_none());
    assert!(reopened
        .conversation_route("child")
        .await
        .unwrap()
        .is_none());
    assert_eq!(reopened.models().await.unwrap().len(), 1);
    assert!(reopened.llm_calls(10).await.unwrap().is_empty());
    assert!(!reopened.cursor_takeover_enabled().await.unwrap());
    let custom: String =
        sqlx::query_scalar("SELECT value_json FROM service_settings WHERE setting_key = 'custom'")
            .fetch_one(reopened.pool())
            .await
            .unwrap();
    assert_eq!(custom, "{\"value\":1}");

    let result = reopened
        .take_storage_reset_result()
        .await
        .unwrap()
        .expect("reset records a result");
    assert_eq!(result.status, StorageResetStatus::Succeeded);
    assert!(result.message.is_none());
    assert_eq!(
        result.freed_bytes,
        report.files_freed as i64 + report.database.freed_bytes
    );
    assert!(reopened
        .take_storage_reset_result()
        .await
        .unwrap()
        .is_none());
    reopened.pool().close().await;
}

#[tokio::test]
async fn reset_failure_during_cursor_restore_happens_before_any_deletion() {
    let directory = tempfile::tempdir().unwrap();
    let (_store, database, _manager) = instance(&directory).await;
    let root = directory.path();
    let targets = create_controlled_targets(root);
    let settings = settings_path(&directory);
    std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
    std::fs::write(
        &settings,
        serde_json::to_vec(&serde_json::json!({
            "http.proxy": "http://127.0.0.1:32123",
            "http.proxyKerberosServicePrincipal": "http://127.0.0.1:32123",
            "http.proxySupport": "on",
            "http.experimental.systemCertificatesV2": true,
        }))
        .unwrap(),
    )
    .unwrap();

    let error = reset_offline_with_settings_path(&database, &settings)
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("Cursor settings restore"), "{error}");
    for target in targets {
        assert!(target.exists(), "{} was deleted", target.display());
    }
    let reopened = Store::connect(&format!("sqlite://{}", database.display()))
        .await
        .unwrap();
    let result = reopened
        .take_storage_reset_result()
        .await
        .unwrap()
        .expect("failed reset records its stage");
    assert_eq!(result.status, StorageResetStatus::Failed);
    assert!(result.message.unwrap().contains("Cursor settings restore"));
    reopened.pool().close().await;
}

#[tokio::test]
async fn reset_refuses_while_the_server_database_lease_is_held() {
    let directory = tempfile::tempdir().unwrap();
    let (_store, database, manager) = instance(&directory).await;
    let repo = repository(directory.path());
    clean_worktree(&manager, &repo, "child", "tool").await;
    let worktree = manager.store().worktree("child").await.unwrap().unwrap();
    let _lease = DatabaseLease::acquire_path(&database).unwrap();
    let error = reset_offline_with_settings_path(&database, &settings_path(&directory))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("database lease"), "{error}");
    assert!(Path::new(&worktree.worktree_path).exists());
}

#[tokio::test]
async fn reset_refuses_while_an_orphan_local_loop_lease_is_held() {
    let directory = tempfile::tempdir().unwrap();
    let (_store, database, manager) = instance(&directory).await;
    let repo = repository(directory.path());
    clean_worktree(&manager, &repo, "child", "tool").await;
    let worktree = manager.store().worktree("child").await.unwrap().unwrap();
    let _lease = LocalLoopLease::acquire(directory.path()).unwrap();
    let error = reset_offline_with_settings_path(&database, &settings_path(&directory))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("local-loop lease"), "{error}");
    assert!(Path::new(&worktree.worktree_path).exists());
    assert!(directory.path().join("local-loop").exists());
}

#[tokio::test]
async fn reset_blocks_a_dirty_worktree_before_local_loop_or_database_changes() {
    let directory = tempfile::tempdir().unwrap();
    let (store, database, manager) = instance(&directory).await;
    let repo = repository(directory.path());
    clean_worktree(&manager, &repo, "child", "tool").await;
    seed_business_data(&store).await;
    let cache = write_file(directory.path(), "cache/web/page.txt", b"page");
    let worktree = store.worktree("child").await.unwrap().unwrap();
    std::fs::write(Path::new(&worktree.worktree_path).join("dirty.txt"), "x").unwrap();

    let error = reset_offline_with_settings_path(&database, &settings_path(&directory))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("worktree preflight"), "{error}");
    assert!(error.contains("uncommitted"), "{error}");
    assert!(Path::new(&worktree.worktree_path)
        .join("dirty.txt")
        .exists());
    assert!(cache.is_file());
    assert!(directory.path().join("local-loop").exists());
    let reopened = Store::connect(&format!("sqlite://{}", database.display()))
        .await
        .unwrap();
    assert!(reopened.worktree("child").await.unwrap().is_some());
    assert!(reopened
        .conversation_route("child")
        .await
        .unwrap()
        .is_some());
    reopened.pool().close().await;
}

#[tokio::test]
async fn reset_blocks_an_active_worktree_before_deleting_anything() {
    let directory = tempfile::tempdir().unwrap();
    let (_store, database, manager) = instance(&directory).await;
    let repo = repository(directory.path());
    manager
        .prepare_child(PrepareChild {
            remote_handle: None,
            conversation_id: "child".into(),
            request_id: "active".into(),
            identity: identity("tool"),
            workspace: WorkspaceKind::Local(repo),
        })
        .await
        .unwrap();
    let row = manager.store().worktree("child").await.unwrap().unwrap();
    let cache = write_file(directory.path(), "cache/web/page.txt", b"page");

    let error = reset_offline_with_settings_path(&database, &settings_path(&directory))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("active request"), "{error}");
    assert!(Path::new(&row.worktree_path).exists());
    assert!(cache.is_file());
}

#[tokio::test]
async fn reset_blocks_a_remote_row_without_a_remote_channel() {
    let directory = tempfile::tempdir().unwrap();
    let (store, database, _manager) = instance(&directory).await;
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
    let error = reset_offline_with_settings_path(&database, &settings_path(&directory))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("worktree preflight"), "{error}");
    assert!(error.contains("Remote SSH"), "{error}");
    assert!(directory.path().join("local-loop").exists());
    assert!(store.worktree("remote").await.unwrap().is_some());
}

#[tokio::test]
async fn reset_refuses_a_symlinked_local_loop_directory() {
    let directory = tempfile::tempdir().unwrap();
    let (_store, database, _manager) = instance(&directory).await;
    let local_loop = directory.path().join("local-loop");
    std::fs::remove_dir_all(&local_loop).unwrap();
    let target = directory.path().join("kept");
    std::fs::create_dir(&target).unwrap();
    std::os::unix::fs::symlink(&target, &local_loop).unwrap();
    let error = reset_offline_with_settings_path(&database, &settings_path(&directory))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("preflight"), "{error}");
    assert!(error.contains("symbolic link"), "{error}");
    assert!(target.is_dir());
    assert!(std::fs::symlink_metadata(&local_loop)
        .unwrap()
        .file_type()
        .is_symlink());
}

#[tokio::test]
async fn pending_result_is_consumed_once_as_an_incomplete_failure() {
    let directory = tempfile::tempdir().unwrap();
    let (store, _database, _manager) = instance(&directory).await;
    store.write_storage_reset_pending().await.unwrap();
    let result = store.take_storage_reset_result().await.unwrap().unwrap();
    assert_eq!(result.status, StorageResetStatus::Failed);
    let message = result.message.unwrap();
    assert!(message.contains("did not finish"));
    assert!(
        message.contains("unknown"),
        "a pending result cannot claim nothing was deleted: {message}"
    );
    assert!(!message.contains("no data was cleared"));
    assert!(store.take_storage_reset_result().await.unwrap().is_none());
    store.pool().close().await;
}

#[tokio::test]
async fn failed_result_is_consumed_once() {
    let directory = tempfile::tempdir().unwrap();
    let (store, _database, _manager) = instance(&directory).await;
    store
        .write_storage_reset_result(&StorageResetResult {
            status: StorageResetStatus::Failed,
            message: Some("database reset failed during test".into()),
            freed_bytes: 5,
        })
        .await
        .unwrap();
    let result = store.take_storage_reset_result().await.unwrap().unwrap();
    assert_eq!(result.status, StorageResetStatus::Failed);
    assert_eq!(result.freed_bytes, 5);
    assert!(store.take_storage_reset_result().await.unwrap().is_none());
    store.pool().close().await;
}
