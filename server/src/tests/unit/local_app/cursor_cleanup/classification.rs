use super::*;

#[tokio::test]
async fn missing_headers_block_session_cleanup() {
    let f = fixture().await;
    let selection = request(&[ORPHAN], false);
    let preview = plan_at(&f.paths, &selection).await.unwrap();
    let mut conn = helpers::open(&f.paths.global_db()).await;
    helpers::create(&mut conn, &["DROP TABLE composerHeaders"]).await;
    drop(conn);
    let before = f.non_cache_files();
    assert!(scan_at(&f.paths, false)
        .await
        .unwrap_err()
        .to_string()
        .contains("composerHeaders"));
    assert!(plan_at(&f.paths, &selection).await.is_err());
    assert!(apply_at(&f.paths, &preview, stopped).await.is_err());
    assert!(before == f.non_cache_files());
}

#[cfg(unix)]
#[tokio::test]
async fn linked_workspace_cannot_hide_an_open_pane() {
    for relative in ["workspaceStorage", "workspaceStorage/ws1"] {
        let f = fixture().await;
        let selection = request(&[EMPTY], false);
        let preview = plan_at(&f.paths, &selection).await.unwrap();
        let user = f.root().join("Library/Application Support/Cursor/User");
        let mut conn = helpers::open(&user.join("workspaceStorage/ws1/state.vscdb")).await;
        helpers::insert(
            &mut conn,
            "ItemTable",
            &format!("glass.agentConversationPanes.{EMPTY}"),
            b"{}",
        )
        .await;
        drop(conn);
        let link = user.join(relative);
        let outside = f.root().join("relocated-workspace");
        std::fs::rename(&link, &outside).unwrap();
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        let before = f.non_cache_files();
        assert!(scan_at(&f.paths, false)
            .await
            .unwrap_err()
            .to_string()
            .contains(link.to_str().unwrap()));
        assert!(plan_at(&f.paths, &selection).await.is_err());
        assert!(apply_at(&f.paths, &preview, stopped).await.is_err());
        assert!(before == f.non_cache_files());
    }
}

#[tokio::test]
async fn search_history_is_not_preselected_with_or_without_a_header() {
    let f = fixture().await;
    let mut conn = helpers::open(&f.paths.search_db()).await;
    for id in [EMPTY, ORPHAN, "index-only"] {
        sqlx::query("INSERT INTO conversations(id,updated_at,is_archived) VALUES (?,0,0)")
            .bind(id)
            .execute(&mut conn)
            .await
            .unwrap();
    }
    let scan = scan_at(&f.paths, false).await.unwrap();
    for id in [EMPTY, ORPHAN, "index-only"] {
        assert_eq!(kind_of(&scan, id), Some(SessionKind::History));
        assert!(!default_selection(&scan.sessions).contains(id));
    }
}

#[tokio::test]
async fn cleanup_cannot_remove_a_child_shared_with_an_active_parent() {
    let f = fixture().await;
    let mut conn = helpers::open(&f.paths.global_db()).await;
    let info = serde_json::json!({"subagentInfo":{"rootParentConversationId":ACTIVE,"parentComposerId":EMPTY}});
    sqlx::query("UPDATE composerHeaders SET value=? WHERE composerId=?")
        .bind(info.to_string())
        .bind(SUBAGENT)
        .execute(&mut conn)
        .await
        .unwrap();
    helpers::insert(
        &mut conn,
        "ItemTable",
        "workbench.backgroundComposer.persistentData",
        format!(r#"{{"composerId":"{ACTIVE}"}}"#).as_bytes(),
    )
    .await;
    assert_eq!(
        kind_of(&scan_at(&f.paths, false).await.unwrap(), EMPTY),
        None
    );
    assert!(plan_at(&f.paths, &request(&[EMPTY], false)).await.is_err());
}

#[tokio::test]
async fn every_nonblank_parent_participates_in_cleanup_and_protection() {
    for root in [
        serde_json::Value::Null,
        serde_json::json!("  "),
        serde_json::json!(HISTORY),
    ] {
        let f = fixture().await;
        let mut conn = helpers::open(&f.paths.global_db()).await;
        let info = serde_json::json!({"subagentInfo":{"rootParentConversationId":root,"parentComposerId":EMPTY}});
        sqlx::query("UPDATE composerHeaders SET value=? WHERE composerId=?")
            .bind(info.to_string())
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
        let mut parents = vec![EMPTY];
        if root == HISTORY {
            parents.push(HISTORY);
        }
        let scan = scan_at(&f.paths, false).await.unwrap();
        for parent in &parents {
            assert_eq!(kind_of(&scan, parent), Some(SessionKind::History));
            let plan = plan_at(&f.paths, &request(&[parent], false)).await.unwrap();
            assert_eq!(
                plan.conversation_ids,
                [parent.to_string(), SUBAGENT.to_owned()].into()
            );
        }
        helpers::insert(
            &mut conn,
            "ItemTable",
            "workbench.backgroundComposer.persistentData",
            format!(r#"{{"queue":[{{"composerId":"{SUBAGENT}"}}]}}"#).as_bytes(),
        )
        .await;
        let scan = scan_at(&f.paths, false).await.unwrap();
        for parent in parents {
            assert_eq!(kind_of(&scan, parent), None);
            assert!(plan_at(&f.paths, &request(&[parent], false)).await.is_err());
        }
    }
}

#[tokio::test]
async fn pane_layout_does_not_protect_a_conversation() {
    let f = fixture().await;
    let mut conn = helpers::open(&f.paths.global_db()).await;
    helpers::insert(
        &mut conn,
        "ItemTable",
        &format!("glass.agentConversationPanes.{EMPTY}"),
        b"{}",
    )
    .await;
    drop(conn);
    assert_eq!(
        kind_of(&scan_at(&f.paths, false).await.unwrap(), EMPTY),
        Some(SessionKind::Empty)
    );
    assert_eq!(
        plan_at(&f.paths, &request(&[EMPTY], false))
            .await
            .unwrap()
            .conversations,
        1
    );
}
