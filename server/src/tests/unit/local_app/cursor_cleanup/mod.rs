mod classification;
mod databases;
mod files;
mod fixture;
mod helpers;
mod maintenance;
mod safety;

use files::{fts_rowids, ids, keys};
use fixture::*;

use super::{
    apply_at, plan_at,
    scan::{default_selection, SessionKind},
    scan_at, CleanupRequest, CursorPaths, Scan,
};

async fn stopped() -> bool {
    false
}

fn kind_of(scan: &Scan, id: &str) -> Option<SessionKind> {
    scan.sessions
        .iter()
        .find(|session| session.id == id)
        .map(|session| session.kind)
}

fn request(ids: &[&str], include_cache: bool) -> CleanupRequest {
    CleanupRequest {
        ids: ids.iter().map(|id| (*id).to_owned()).collect(),
        include_cache,
        ..Default::default()
    }
}

#[tokio::test]
async fn scan_classifies_every_session_and_hides_undeletable_ones() {
    let fixture = fixture().await;
    let scan = scan_at(&fixture.paths, false).await.unwrap();

    assert_eq!(kind_of(&scan, EMPTY), Some(SessionKind::Empty));
    assert_eq!(kind_of(&scan, ORPHAN), Some(SessionKind::Orphan));
    assert_eq!(kind_of(&scan, ARCHIVED), Some(SessionKind::Archived));
    assert_eq!(kind_of(&scan, HISTORY), Some(SessionKind::History));
    assert_eq!(
        kind_of(&scan, ACTIVE),
        Some(SessionKind::History),
        "a pane layout does not keep a conversation open"
    );
    assert_eq!(kind_of(&scan, SUBAGENT), None, "a subagent is not a root");
    assert_eq!(kind_of(&scan, DRAFT), None, "a draft has nothing to delete");
    assert!(scan.cache_bytes > 0);

    let history = scan
        .sessions
        .iter()
        .find(|session| session.id == HISTORY)
        .unwrap();
    assert_eq!(history.preview, format!("first question for {HISTORY}"));
    assert_eq!(history.title, format!("session {HISTORY}"));
    assert_eq!(
        history.message_count, 4,
        "global and workspace bubbles plus two transcript lines"
    );

    let empty = scan
        .sessions
        .iter()
        .find(|session| session.id == EMPTY)
        .unwrap();
    assert_eq!(empty.message_count, 0);
    assert_eq!(empty.preview, "");

    let selected = default_selection(&scan.sessions);
    assert_eq!(
        selected,
        [EMPTY.to_owned(), ORPHAN.to_owned()].into_iter().collect()
    );
}

#[tokio::test]
async fn plan_reports_paths_rows_blobs_and_cache_separately() {
    let fixture = fixture().await;
    let plan = plan_at(&fixture.paths, &request(&[HISTORY], true))
        .await
        .unwrap();

    assert_eq!(plan.sessions, 1);
    assert_eq!(plan.conversations, 2, "the subagent follows its parent");
    assert_eq!(
        plan.files, 2,
        "selected transcript plus the orphan transcript"
    );
    assert!(plan.bytes > 0);
    assert_eq!(plan.database_rows, 5);
    assert!(plan.cache_files >= 1);
    assert!(plan.cache_bytes > 0);
}

#[tokio::test]
async fn plan_rejects_a_conversation_that_is_open_or_missing() {
    let fixture = fixture().await;
    let mut conn = helpers::open(&fixture.paths.global_db()).await;
    helpers::insert(
        &mut conn,
        "ItemTable",
        "workbench.backgroundComposer.persistentData",
        format!(r#"{{"composerId":"{ACTIVE}"}}"#).as_bytes(),
    )
    .await;
    drop(conn);
    for id in [ACTIVE, "99999999-9999-9999-9999-999999999999"] {
        assert!(
            plan_at(&fixture.paths, &request(&[id], false))
                .await
                .is_err(),
            "{id} must not be plannable"
        );
    }
}

#[tokio::test]
async fn cache_only_leaves_all_session_files_and_databases_untouched() {
    let fixture = fixture().await;
    let support = fixture.root().join("Library/Application Support/Cursor");
    let unrelated = support.join("AgentStores/cursor_agent_stores/custom/files/Cache");
    std::fs::create_dir_all(&unrelated).unwrap();
    std::fs::write(unrelated.join("keep"), b"user-owned").unwrap();
    let before = fixture.non_cache_files();
    let cache = fixture
        .root()
        .join("Library/Application Support/Cursor/Cache/entry.bin");
    let request = request(&[], true);
    let plan = plan_at(&fixture.paths, &request).await.unwrap();
    assert_eq!(std::fs::read(&cache).unwrap(), b"cached");
    assert!(
        before == fixture.non_cache_files(),
        "preview changed session data"
    );
    let applied = apply_at(&fixture.paths, &plan, stopped).await.unwrap();
    assert_eq!(applied, plan);
    assert!(plan.cache_files > 0 && plan.cache_bytes > 0);
    assert_eq!(
        plan,
        super::Plan {
            selection: request,
            cache_files: plan.cache_files,
            cache_bytes: plan.cache_bytes,
            ..Default::default()
        }
    );
    assert!(!cache.exists());
    assert!(
        before == fixture.non_cache_files(),
        "apply changed session data"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn cleanup_does_not_follow_linked_cache_or_support_ancestors() {
    use std::os::unix::fs::symlink;
    let fixture = fixture().await;
    let support = fixture.root().join("Library/Application Support/Cursor");
    let outside = fixture.root().join("external");
    std::fs::create_dir_all(outside.join("CacheStorage")).unwrap();
    std::fs::write(outside.join("CacheStorage/keep"), b"outside").unwrap();
    symlink(&outside, support.join("Service Worker")).unwrap();
    symlink(outside.join("CacheStorage"), support.join("GPUCache")).unwrap();
    apply_at(
        &fixture.paths,
        &plan_at(&fixture.paths, &request(&[], true)).await.unwrap(),
        stopped,
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read(outside.join("CacheStorage/keep")).unwrap(),
        b"outside"
    );
    assert!(support.join("GPUCache").is_symlink());

    let link = fixture.root().join("linked-parent");
    symlink(fixture.root().join("Library"), &link).unwrap();
    let paths = CursorPaths::at(
        fixture.root().join(".cursor"),
        link.join("Application Support/Cursor"),
        link.join("Application Support/Cursor/AgentStores/cursor_agent_stores"),
    );
    let cache = support.join("Cache");
    std::fs::create_dir(&cache).unwrap();
    std::fs::write(cache.join("keep"), b"outside").unwrap();
    if let Ok(plan) = plan_at(&paths, &request(&[], true)).await {
        let _ = apply_at(&paths, &plan, stopped).await;
    }
    assert_eq!(std::fs::read(cache.join("keep")).unwrap(), b"outside");
}

#[tokio::test]
async fn header_only_empty_session_is_deleted_without_matching_kv() {
    let fixture = fixture().await;
    let global = fixture.paths.global_db();
    let mut survivors = ids(&global, "composerHeaders", "composerId").await;
    assert!(survivors.remove(EMPTY));
    let request = request(&[EMPTY], false);
    let plan = plan_at(&fixture.paths, &request).await.unwrap();
    assert_eq!((plan.sessions, plan.database_rows), (1, 1));
    let applied = apply_at(&fixture.paths, &plan, stopped).await.unwrap();
    assert_eq!(applied, plan);
    assert_eq!(
        ids(&global, "composerHeaders", "composerId").await,
        survivors
    );
    assert!(plan_at(&fixture.paths, &request).await.is_err());
}

#[tokio::test]
async fn apply_refuses_while_cursor_is_running_and_changes_nothing() {
    let fixture = fixture().await;
    let before = fixture.non_cache_files();
    let cache = fixture
        .root()
        .join("Library/Application Support/Cursor/Cache/entry.bin");
    let preview = plan_at(&fixture.paths, &request(&[HISTORY, ORPHAN], true))
        .await
        .unwrap();
    for states in [vec![true], vec![false, true]] {
        let mut checks = states.into_iter();
        let result = apply_at(&fixture.paths, &preview, || {
            std::future::ready(checks.next().expect("unexpected extra process check"))
        })
        .await;
        assert!(
            matches!(result, Err(crate::Error::Config(message)) if message.contains("Cursor 正在运行"))
        );
        assert!(checks.next().is_none());
        assert_eq!(std::fs::read(&cache).unwrap(), b"cached");
        assert!(
            before == fixture.non_cache_files(),
            "refused cleanup changed session data"
        );
    }
}

#[tokio::test]
async fn apply_deletes_rows_files_blobs_and_search_index_together() {
    let fixture = fixture().await;
    let preview = plan_at(&fixture.paths, &request(&[HISTORY, ORPHAN], true))
        .await
        .unwrap();
    let applied = apply_at(&fixture.paths, &preview, stopped).await.unwrap();
    assert_eq!(applied.sessions, 2);

    let global = fixture.paths.global_db();
    let headers = ids(&global, "composerHeaders", "composerId").await;
    assert!(!headers.contains(HISTORY));
    assert!(
        !headers.contains(SUBAGENT),
        "the subagent goes with its parent"
    );
    assert!(
        headers.contains(ACTIVE),
        "an open conversation is untouched"
    );
    assert!(headers.contains(EMPTY));

    let disk_keys = keys(&global, "cursorDiskKV").await;
    assert!(
        !disk_keys.iter().any(|key| key.contains(HISTORY)),
        "no row may still name a deleted conversation: {disk_keys:?}"
    );
    assert!(disk_keys.contains(&format!("agentKv:blob:{BLOB_LIVE}")));
    assert!(
        disk_keys.contains(&format!("agentKv:blob:{BLOB_BINARY_REF}")),
        "a missing text digest does not establish that a blob is unused"
    );

    for marker in ["workspaceStorage", "agent-host"] {
        let database = fixture
            .paths
            .state_databases()
            .unwrap()
            .into_iter()
            .find(|path| path.to_string_lossy().contains(marker))
            .unwrap();
        assert!(
            keys(&database, "cursorDiskKV").await.is_empty(),
            "{marker} still names a deleted conversation"
        );
    }

    let search = fixture.paths.search_db();
    let indexed = ids(&search, "conversations", "id").await;
    assert!(
        !indexed.contains(HISTORY),
        "the deleted conversation leaves the index"
    );
    assert!(
        indexed.contains(ARCHIVED),
        "an unselected conversation stays indexed"
    );
    assert_eq!(
        fts_rowids(&search).await,
        [2],
        "only the unselected conversation keeps its full-text row"
    );
    let candidates = ids(&search, "conversation_search_candidates", "id").await;
    assert!(!candidates.contains(HISTORY));
    assert!(candidates.contains(ARCHIVED));

    assert!(fixture.paths.transcript_roots().unwrap().is_empty());
    assert!(fixture.paths.store_roots().is_empty());
    assert!(fixture.paths.cache_directories().is_empty());
}

#[tokio::test]
async fn apply_without_cache_removes_only_the_requested_session() {
    let fixture = fixture().await;
    let orphan = request(&[ORPHAN], false);
    let transcripts = fixture.root().join(".cursor/projects/p1/agent-transcripts");
    let history_file = transcripts.join(HISTORY).join(format!("{HISTORY}.jsonl"));
    let history = std::fs::read(&history_file).unwrap();
    let preview = plan_at(&fixture.paths, &orphan).await.unwrap();
    apply_at(&fixture.paths, &preview, stopped).await.unwrap();
    assert!(!transcripts.join(ORPHAN).exists());
    assert_eq!(std::fs::read(history_file).unwrap(), history);
    assert!(!fixture.paths.cache_directories().is_empty());
    assert!(plan_at(&fixture.paths, &orphan).await.is_err());
}

#[tokio::test]
async fn extended_rows_and_layout_keys_are_deleted_with_the_session() {
    let fixture = fixture().await;
    let global = fixture.paths.global_db();
    let mut conn = helpers::open(&global).await;
    let removed = [
        format!("composerConvHeaders:{HISTORY}:000000"),
        format!("checkpointId:{HISTORY}:checkpoint"),
        format!("ofsContent:{HISTORY}:file:///tmp/file.rs"),
        format!("codeBlockPartialInlineDiffFates:{HISTORY}:block"),
        format!("composerRootWriterDiagnostic:{HISTORY}"),
        format!("composerTranscriptHeightTailIde:{HISTORY}"),
    ];
    for key in &removed {
        helpers::insert(&mut conn, "cursorDiskKV", key, b"{}").await;
    }
    let layout = [
        format!("glass.agentConversationPanes.{HISTORY}"),
        format!("glass.projectConversationPanes.{HISTORY}"),
        format!("cursor/glass.editorPanelFullscreen/{HISTORY}"),
        format!("cursor/glass.tabs.v2/window/{HISTORY}/state.json"),
    ];
    for key in &layout {
        helpers::insert(&mut conn, "ItemTable", key, b"{}").await;
    }
    let survivors = [
        "agentKv:blob:cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
        "composer.content.keep",
        "inlineDiff:window:keep",
    ];
    for key in survivors {
        helpers::insert(&mut conn, "cursorDiskKV", key, b"keep").await;
    }
    drop(conn);

    let plan = plan_at(&fixture.paths, &request(&[HISTORY], false))
        .await
        .unwrap();
    apply_at(&fixture.paths, &plan, stopped).await.unwrap();

    let disk = keys(&global, "cursorDiskKV").await;
    for key in removed {
        assert!(!disk.contains(&key), "{key}");
    }
    let table = keys(&global, "ItemTable").await;
    for key in layout {
        assert!(!table.contains(&key), "{key}");
    }
    for key in survivors {
        assert!(disk.contains(key), "{key}");
    }
}

#[tokio::test]
async fn orphan_rows_and_layout_are_removed_with_a_selected_session() {
    let fixture = fixture().await;
    let orphan = "99999999-9999-9999-9999-999999999999";
    let mut conn = helpers::open(&fixture.paths.global_db()).await;
    for key in [
        format!("bubbleId:{orphan}:bubble"),
        format!("composerConvHeaders:{orphan}:000000"),
    ] {
        helpers::insert(&mut conn, "cursorDiskKV", &key, b"{}").await;
    }
    helpers::insert(
        &mut conn,
        "ItemTable",
        &format!("glass.agentConversationPanes.{orphan}"),
        b"{}",
    )
    .await;
    drop(conn);

    let plan = plan_at(&fixture.paths, &request(&[HISTORY], false))
        .await
        .unwrap();
    assert!(plan.orphan_database_rows >= 2);
    assert!(plan.orphan_layout_rows >= 1);
    apply_at(&fixture.paths, &plan, stopped).await.unwrap();

    let disk = keys(&fixture.paths.global_db(), "cursorDiskKV").await;
    assert!(!disk.iter().any(|key| key.contains(orphan)), "{disk:?}");
    let table = keys(&fixture.paths.global_db(), "ItemTable").await;
    assert!(!table.iter().any(|key| key.contains(orphan)), "{table:?}");
}

#[tokio::test]
async fn missing_global_database_is_a_configuration_error() {
    let directory = tempfile::tempdir().unwrap();
    let paths = CursorPaths::at(
        directory.path().join(".cursor"),
        directory.path().join("Library/Application Support/Cursor"),
        directory
            .path()
            .join("Library/Application Support/Cursor/AgentStores/cursor_agent_stores"),
    );
    let error = scan_at(&paths, false).await.unwrap_err();
    assert!(matches!(error, crate::Error::Config(_)), "{error:?}");
}

#[tokio::test]
async fn resolved_paths_stay_under_the_configured_roots() {
    let fixture = fixture().await;
    let dot_cursor = fixture.root().join(".cursor");
    let support = fixture.root().join("Library/Application Support/Cursor");
    let outside = fixture.root().join(ORPHAN);
    std::fs::write(&outside, b"outside").unwrap();
    assert_eq!(
        fixture.paths.global_db(),
        support.join("User/globalStorage/state.vscdb")
    );
    let resolved: std::collections::BTreeSet<_> = super::inventory::load_inventory(&fixture.paths)
        .await
        .unwrap()
        .session_paths(&[ORPHAN.to_owned()].into())
        .into_iter()
        .collect();
    assert_eq!(
        resolved,
        [
            dot_cursor
                .join("projects/p1/agent-transcripts")
                .join(ORPHAN),
            support.join("AgentStores/cursor_agent_stores").join(ORPHAN)
        ]
        .into_iter()
        .collect()
    );
    let preview = plan_at(&fixture.paths, &request(&[ORPHAN], false))
        .await
        .unwrap();
    apply_at(&fixture.paths, &preview, stopped).await.unwrap();
    assert_eq!(std::fs::read(outside).unwrap(), b"outside");
}

#[test]
fn agent_stores_use_the_platform_directory() {
    let support = std::path::Path::new("/support");
    if cfg!(target_os = "linux") {
        assert_eq!(
            super::paths::stores_directory(support, Some(std::path::Path::new("/run/user/1000"))),
            std::path::PathBuf::from("/run/user/1000/cursor_agent_stores")
        );
        assert_eq!(
            super::paths::stores_directory(support, None),
            std::env::temp_dir().join("cursor_agent_stores")
        );
    } else {
        assert_eq!(
            super::paths::stores_directory(support, None),
            support.join("AgentStores/cursor_agent_stores")
        );
    }
}
