use super::*;

#[tokio::test]
async fn search_failure_preserves_all_cleanup_targets() {
    for (statements, reason) in [
        (&[
            "DROP TABLE conversation_fts",
            "CREATE VIRTUAL TABLE conversation_fts USING fts5(body, content='')",
            "INSERT INTO conversation_fts(rowid, body) VALUES (1, 'history'), (2, 'archived')",
        ][..], "contentless"),
        (&["CREATE TRIGGER protect_conversation BEFORE DELETE ON conversations BEGIN SELECT RAISE(ABORT, 'protected conversation'); END"][..], "protected conversation"),
        (&["ALTER TABLE conversations DROP COLUMN fts_rowid"][..], "fts_rowid"),
        (&["ALTER TABLE conversation_search_candidates RENAME COLUMN id TO other"][..], "id"),
    ] {
        let f = fixture().await;
        let preview = plan_at(&f.paths, &request(&[HISTORY, ORPHAN], true))
            .await
            .unwrap();
        let mut conn = helpers::open(&f.paths.search_db()).await;
        helpers::create(&mut conn, statements).await;
        drop(conn);
        let before = f.non_cache_files();
        let err = apply_at(&f.paths, &preview, stopped).await.unwrap_err();
        assert!(err.to_string().contains(reason), "{err}");
        assert!(
            before == f.non_cache_files(),
            "session files or databases changed"
        );
        assert_eq!(
            std::fs::read(
                f.root()
                    .join("Library/Application Support/Cursor/Cache/entry.bin")
            )
            .unwrap(),
            b"cached"
        );
    }
}

#[tokio::test]
async fn search_without_fts_removes_only_selected_rows_without_fts_rowid() {
    let f = fixture().await;
    let search = f.paths.search_db();
    let mut conn = helpers::open(&search).await;
    helpers::create(
        &mut conn,
        &[
            "DROP TABLE conversation_fts",
            "ALTER TABLE conversations DROP COLUMN fts_rowid",
        ],
    )
    .await;
    drop(conn);
    let preview = plan_at(&f.paths, &request(&[HISTORY], false))
        .await
        .unwrap();
    assert_eq!(
        apply_at(&f.paths, &preview, stopped).await.unwrap(),
        preview
    );
    for table in ["conversations", "conversation_search_candidates"] {
        assert_eq!(
            ids(&search, table, "id").await,
            [ARCHIVED.to_owned()].into()
        );
    }
    assert!(!ids(&f.paths.global_db(), "composerHeaders", "composerId")
        .await
        .contains(HISTORY));
}

#[tokio::test]
async fn changed_child_after_preview_rejects_cleanup_before_any_deletion() {
    for replace_child in [false, true] {
        let f = fixture().await;
        let selection = request(&[HISTORY], true);
        let preview = plan_at(&f.paths, &selection).await.unwrap();
        assert_eq!(preview.conversations, 2);
        let mut conn = helpers::open(&f.paths.global_db()).await;
        let new_child = "88888888-8888-8888-8888-888888888888";
        sqlx::query("INSERT INTO composerHeaders SELECT ?, isSubagent, isArchived, createdAt, lastUpdatedAt, value FROM composerHeaders WHERE composerId = ?")
            .bind(new_child).bind(SUBAGENT).execute(&mut conn).await.unwrap();
        if replace_child {
            sqlx::query("DELETE FROM composerHeaders WHERE composerId = ?")
                .bind(SUBAGENT)
                .execute(&mut conn)
                .await
                .unwrap();
        }
        drop(conn);
        let before = f.non_cache_files();
        let cache = f
            .root()
            .join("Library/Application Support/Cursor/Cache/entry.bin");
        assert!(
            matches!(apply_at(&f.paths, &preview, stopped).await, Err(crate::Error::Config(message)) if message.contains("重新预览"))
        );
        assert!(before == f.non_cache_files());
        assert_eq!(std::fs::read(cache).unwrap(), b"cached");
    }
}

#[tokio::test]
async fn descendant_history_and_headerless_archives_require_explicit_selection() {
    let f = fixture().await;
    let mut conn = helpers::open(&f.paths.global_db()).await;
    sqlx::query("UPDATE composerHeaders SET value = ? WHERE composerId = ?")
        .bind(format!(
            r#"{{"subagentInfo":{{"parentComposerId":"{EMPTY}"}}}}"#
        ))
        .bind(SUBAGENT)
        .execute(&mut conn)
        .await
        .unwrap();
    helpers::insert(
        &mut conn,
        "cursorDiskKV",
        &format!("bubbleId:{SUBAGENT}:1"),
        b"{}",
    )
    .await;
    sqlx::query("DELETE FROM composerHeaders WHERE composerId = ?")
        .bind(ARCHIVED)
        .execute(&mut conn)
        .await
        .unwrap();
    let scan = scan_at(&f.paths, false).await.unwrap();
    assert_eq!(kind_of(&scan, EMPTY), Some(SessionKind::History));
    assert_eq!(kind_of(&scan, ARCHIVED), Some(SessionKind::Archived));
    let selected = default_selection(&scan.sessions);
    assert!(!selected.contains(EMPTY) && !selected.contains(ARCHIVED));
    assert_eq!(
        plan_at(&f.paths, &request(&[EMPTY], false))
            .await
            .unwrap()
            .conversations,
        2
    );
}

#[tokio::test]
async fn invalid_header_blocks_cleanup() {
    let f = fixture().await;
    let selection = request(&[EMPTY], false);
    let preview = plan_at(&f.paths, &selection).await.unwrap();
    let mut conn = helpers::open(&f.paths.global_db()).await;
    for raw in [b"{".as_slice(), b"null", br#"{"isDraft":"true"}"#] {
        sqlx::query("UPDATE composerHeaders SET value = ? WHERE composerId = ?")
            .bind(raw)
            .bind(EMPTY)
            .execute(&mut conn)
            .await
            .unwrap();
        let before = f.non_cache_files();
        assert!(scan_at(&f.paths, false).await.is_err());
        assert!(apply_at(&f.paths, &preview, stopped).await.is_err());
        assert!(before == f.non_cache_files());
    }
}

#[tokio::test]
async fn invalid_workspace_database_blocks_cleanup() {
    let f = fixture().await;
    let preview = plan_at(&f.paths, &request(&[EMPTY], false)).await.unwrap();
    std::fs::create_dir_all(
        f.root()
            .join("Library/Application Support/Cursor/User/workspaceStorage/broken/state.vscdb"),
    )
    .unwrap();
    let before = f.non_cache_files();
    assert!(scan_at(&f.paths, false).await.is_err());
    assert!(apply_at(&f.paths, &preview, stopped).await.is_err());
    assert!(before == f.non_cache_files());
}

#[tokio::test]
async fn unreadable_queue_blocks_scan_plan_and_apply() {
    let f = fixture().await;
    let selection = request(&[EMPTY], false);
    let preview = plan_at(&f.paths, &selection).await.unwrap();
    let mut conn = helpers::open(&f.paths.global_db()).await;
    for raw in [b"\xff".as_slice(), b"{", b"null", br#"[{"composerId":7}]"#] {
        sqlx::query("INSERT OR REPLACE INTO ItemTable VALUES ('workbench.backgroundComposer.persistentData', ?)").bind(raw).execute(&mut conn).await.unwrap();
        let before = f.non_cache_files();
        assert!(scan_at(&f.paths, false).await.is_err());
        assert!(plan_at(&f.paths, &selection).await.is_err());
        assert!(apply_at(&f.paths, &preview, stopped).await.is_err());
        assert!(before == f.non_cache_files());
    }
}

#[tokio::test]
async fn draft_after_preview_blocks_direct_and_expanded_deletion() {
    for id in [HISTORY, SUBAGENT] {
        let f = fixture().await;
        let selection = request(&[HISTORY], false);
        let preview = plan_at(&f.paths, &selection).await.unwrap();
        assert_eq!(preview.conversations, 2);
        let mut conn = helpers::open(&f.paths.global_db()).await;
        sqlx::query("UPDATE composerHeaders SET value = json_set(CAST(value AS TEXT), '$.isDraft', json('true')) WHERE composerId = ?").bind(id).execute(&mut conn).await.unwrap();
        let before = f.non_cache_files();
        assert_eq!(
            kind_of(&scan_at(&f.paths, false).await.unwrap(), HISTORY),
            None
        );
        assert!(plan_at(&f.paths, &selection).await.is_err());
        assert!(apply_at(&f.paths, &preview, stopped).await.is_err());
        assert!(before == f.non_cache_files());
    }
}

#[tokio::test]
async fn kv_cleanup_requires_a_known_format_and_exact_owner() {
    let f = fixture().await;
    let database = f.paths.global_db();
    let table = "ItemTable";
    let mut conn = helpers::open(&database).await;
    let mut survivors = keys(&database, table).await;
    for key in [
        format!("unknown:{HISTORY}"),
        format!("agentKv:blob:{HISTORY}"),
        format!("composer.content.{HISTORY}"),
        format!("bubbleId:{ACTIVE}:{HISTORY}"),
        format!("composerData:{HISTORY}:extra"),
        format!("bubbleId:{HISTORY}:bubble:extra"),
    ] {
        helpers::insert(&mut conn, table, &key, b"keep").await;
        survivors.insert(key);
    }
    for key in [
        format!("bubbleId:{HISTORY}:bubble"),
        format!("composerData:{SUBAGENT}"),
        format!("composerData:{HISTORY}-suffix"),
    ] {
        helpers::insert(&mut conn, table, &key, b"delete").await;
    }
    drop(conn);
    let selected = request(&[HISTORY], false);
    let preview = plan_at(&f.paths, &selected).await.unwrap();
    assert_eq!(preview.database_rows, 7);
    assert_eq!(
        apply_at(&f.paths, &preview, stopped).await.unwrap(),
        preview
    );
    assert_eq!(keys(&database, table).await, survivors);
}

#[test]
fn process_listings_check_executable_names_and_fail_closed() {
    use super::super::process::listing_blocks_cleanup as blocks;
    assert!(blocks(Some("/opt/cursor/cursor\n"), false));
    // Linux `ps -axo comm=` reports the bare, 15-byte-truncated executable name.
    assert!(blocks(Some("cursor\n"), false));
    assert!(blocks(Some("/usr/share/cursor/cursor\n"), false));
    assert!(blocks(
        Some("/Applications/Cursor.app/Contents/MacOS/Cursor Helper (GPU)"),
        false
    ));
    assert!(!blocks(Some("/usr/bin/cursor-byok\n/usr/bin/bash"), false));
    // A detached cursor-agent CLI outlives the IDE and holds none of its files.
    assert!(!blocks(
        Some("/Users/me/Library/Application Support/Cursor/User/globalStorage/anysphere.cursor-agent-worker/agent-cli/.local/bin/cursor-agent\n"),
        false
    ));
    assert!(blocks(
        Some(r#""CURSOR.EXE","123","Console","1","65,000 K""#),
        true
    ));
    assert!(!blocks(
        Some(r#""Other.exe","123","Cursor.exe","1","100 K""#),
        true
    ));
    assert!(blocks(Some("tasklist error"), true));
    assert!(blocks(Some("\n"), false));
    assert!(blocks(None, true));
}

#[tokio::test]
async fn non_global_bubbles_prevent_default_selection() {
    let f = fixture().await;
    for (db, table) in [
        ("User/workspaceStorage/ws1/state.vscdb", "ItemTable"),
        (
            "User/globalStorage/anysphere.cursor-agent-host/data.sqlite",
            "cursorDiskKV",
        ),
    ] {
        let mut conn =
            helpers::open(&f.root().join("Library/Application Support/Cursor").join(db)).await;
        helpers::insert(
            &mut conn,
            table,
            &format!("bubbleId:{EMPTY}:{table}"),
            b"{}",
        )
        .await;
    }
    let scan = scan_at(&f.paths, false).await.unwrap();
    let session = scan.sessions.iter().find(|s| s.id == EMPTY).unwrap();
    assert_eq!(
        (session.kind, session.message_count),
        (SessionKind::History, 2)
    );
    assert!(!default_selection(&scan.sessions).contains(EMPTY));
}

#[tokio::test]
async fn opening_or_queuing_child_invalidates_parent_selection() {
    for (key, value) in [
        (
            "workbench.backgroundComposer.persistentData".to_owned(),
            format!(r#"{{"queue":[{{"composerId":"{SUBAGENT}"}}]}}"#),
        ),
        (
            "workbench.backgroundComposer.persistentData".to_owned(),
            format!(r#"[{{"nested":{{"composerId":"{SUBAGENT}"}}}}]"#),
        ),
    ] {
        let f = fixture().await;
        let selection = request(&[HISTORY], false);
        let preview = plan_at(&f.paths, &selection).await.unwrap();
        assert_eq!(preview.conversations, 2);
        let mut conn = helpers::open(&f.paths.global_db()).await;
        helpers::insert(&mut conn, "ItemTable", &key, value.as_bytes()).await;
        drop(conn);
        let before = f.non_cache_files();
        assert_eq!(
            kind_of(&scan_at(&f.paths, false).await.unwrap(), HISTORY),
            None
        );
        assert!(plan_at(&f.paths, &selection).await.is_err());
        assert!(apply_at(&f.paths, &preview, stopped).await.is_err());
        assert!(before == f.non_cache_files());
    }
}
