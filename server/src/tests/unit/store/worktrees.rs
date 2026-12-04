use super::*;
use crate::store::{NewWorktree, WorktreeState};

async fn store(directory: &tempfile::TempDir) -> Store {
    Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("worktrees.db").display()
    ))
    .await
    .unwrap()
}

fn row(
    conversation: &str,
    parent: &str,
    tool: &str,
    path: &str,
    branch: &str,
    active: Option<&str>,
) -> NewWorktree {
    NewWorktree {
        conversation_id: conversation.into(),
        parent_conversation_id: parent.into(),
        parent_tool_call_id: tool.into(),
        current_parent_tool_call_id: tool.into(),
        repo_root: "/repo".into(),
        worktree_path: path.into(),
        branch: branch.into(),
        base_commit: "0123456789012345678901234567890123456789".into(),
        remote: false,
        active_request_id: active.map(str::to_owned),
        created_at_ms: 1,
    }
}

#[tokio::test]
async fn insert_read_and_activate_keep_the_durable_columns_authoritative() {
    let directory = tempfile::tempdir().unwrap();
    let store = store(&directory).await;
    store
        .insert_worktree(&row(
            "child",
            "parent",
            "tool-1",
            "/repo/wt",
            "b",
            Some("r1"),
        ))
        .await
        .unwrap();

    let saved = store.worktree("child").await.unwrap().unwrap();
    assert_eq!(saved.parent_tool_call_id, "tool-1");
    assert_eq!(saved.current_parent_tool_call_id, "tool-1");
    assert_eq!(saved.active_request_id.as_deref(), Some("r1"));
    assert_eq!(saved.state(), WorktreeState::Active);

    let same = store
        .activate_worktree("child", "r1", "tool-2")
        .await
        .unwrap();
    assert_eq!(same.current_parent_tool_call_id, "tool-2");
    assert_eq!(same.active_request_id.as_deref(), Some("r1"));

    let conflict = store.activate_worktree("child", "r2", "tool-3").await;
    assert!(conflict.is_err());
    assert_eq!(
        store
            .worktree("child")
            .await
            .unwrap()
            .unwrap()
            .active_request_id,
        Some("r1".into())
    );
}

#[tokio::test]
async fn pause_resume_complete_and_delete_are_explicit_transitions() {
    let directory = tempfile::tempdir().unwrap();
    let store = store(&directory).await;
    store
        .insert_worktree(&row(
            "child",
            "parent",
            "tool-1",
            "/repo/wt",
            "b",
            Some("r1"),
        ))
        .await
        .unwrap();

    let paused = store.pause_worktree("child", "r1").await.unwrap();
    assert_eq!(paused.state(), WorktreeState::Paused);
    assert_eq!(paused.pause_reason.as_deref(), Some("model-switch"));
    assert!(paused.active_request_id.is_none());
    assert!(store
        .activate_worktree("child", "r2", "tool-2")
        .await
        .unwrap()
        .pause_reason
        .is_none());

    let completed = store.complete_worktree("child", "r2", 42).await.unwrap();
    assert_eq!(completed.state(), WorktreeState::Completed);
    assert_eq!(completed.completed_at_ms, Some(42));
    assert!(store.complete_worktree("child", "r2", 43).await.is_err());
    assert!(store.pause_worktree("child", "r2").await.is_err());
    assert!(store.delete_worktree("child").await.unwrap());
    assert!(!store.delete_worktree("child").await.unwrap());
}

#[tokio::test]
async fn incomplete_row_has_no_active_pause_or_completion() {
    let directory = tempfile::tempdir().unwrap();
    let store = store(&directory).await;
    store
        .insert_worktree(&row("child", "parent", "tool", "/repo/wt", "b", None))
        .await
        .unwrap();
    let saved = store.worktree("child").await.unwrap().unwrap();
    assert_eq!(saved.state(), WorktreeState::Incomplete);
    assert!(saved.active_request_id.is_none());
    assert!(saved.pause_reason.is_none());
    assert!(saved.completed_at_ms.is_none());
}

#[tokio::test]
async fn lookup_by_original_and_current_dispatch_distinguishes_resume() {
    let directory = tempfile::tempdir().unwrap();
    let store = store(&directory).await;
    store
        .insert_worktree(&row(
            "child",
            "parent",
            "tool-original",
            "/repo/wt",
            "b",
            None,
        ))
        .await
        .unwrap();
    store
        .activate_worktree("child", "r1", "tool-resume")
        .await
        .unwrap();

    assert!(store
        .worktree_by_original_dispatch("parent", "tool-original")
        .await
        .unwrap()
        .is_some());
    assert!(store
        .worktree_by_current_dispatch("parent", "tool-original")
        .await
        .unwrap()
        .is_none());
    assert_eq!(
        store
            .worktree_by_current_dispatch("parent", "tool-resume")
            .await
            .unwrap()
            .unwrap()
            .conversation_id,
        "child"
    );
}

#[tokio::test]
async fn five_unique_constraints_reject_duplicate_ownership() {
    let directory = tempfile::tempdir().unwrap();
    let store = store(&directory).await;
    store
        .insert_worktree(&row(
            "child-1",
            "parent",
            "tool-1",
            "/repo/wt-1",
            "b-1",
            Some("r1"),
        ))
        .await
        .unwrap();

    let duplicates = [
        row("child-1", "other", "tool-2", "/repo/wt-2", "b-2", None),
        row("child-2", "parent", "tool-1", "/repo/wt-2", "b-2", None),
        row("child-3", "other", "tool-3", "/repo/wt-1", "b-3", None),
        row("child-4", "other", "tool-4", "/repo/wt-4", "b-1", None),
        row(
            "child-5",
            "other",
            "tool-5",
            "/repo/wt-5",
            "b-5",
            Some("r1"),
        ),
    ];
    for duplicate in duplicates {
        assert!(store.insert_worktree(&duplicate).await.is_err());
    }
    assert_eq!(store.worktrees().await.unwrap().len(), 1);
}

#[tokio::test]
async fn active_clear_reports_paused_completed_and_foreign_owner() {
    let directory = tempfile::tempdir().unwrap();
    let store = store(&directory).await;
    store
        .insert_worktree(&row("child", "parent", "tool", "/repo/wt", "b", Some("r1")))
        .await
        .unwrap();
    assert!(matches!(
        store.clear_worktree_active("child", "r1").await.unwrap(),
        ActiveClear::Cleared(_)
    ));
    assert!(matches!(
        store.clear_worktree_active("child", "r1").await.unwrap(),
        ActiveClear::NotOwner(_)
    ));
    store.pause_worktree("child", "r1").await.unwrap();
    assert!(matches!(
        store.clear_worktree_active("child", "r1").await.unwrap(),
        ActiveClear::Paused(_)
    ));
    store
        .activate_worktree("child", "r2", "tool-2")
        .await
        .unwrap();
    store.complete_worktree("child", "r2", 7).await.unwrap();
    assert!(matches!(
        store.clear_worktree_active("child", "r2").await.unwrap(),
        ActiveClear::Completed(_)
    ));
}

#[tokio::test]
async fn pause_and_complete_refuse_a_foreign_active_owner() {
    let directory = tempfile::tempdir().unwrap();
    let store = store(&directory).await;
    store
        .insert_worktree(&row("child", "parent", "tool", "/repo/wt", "b", Some("r1")))
        .await
        .unwrap();
    assert!(store.pause_worktree("child", "r2").await.is_err());
    assert!(store.complete_worktree("child", "r2", 7).await.is_err());
    let saved = store.worktree("child").await.unwrap().unwrap();
    assert_eq!(saved.active_request_id.as_deref(), Some("r1"));
    assert_eq!(saved.state(), WorktreeState::Active);
}
