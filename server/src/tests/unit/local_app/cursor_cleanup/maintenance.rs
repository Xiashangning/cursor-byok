use std::path::Path;

use url::Url;

use super::*;

fn file_uri(path: &Path) -> String {
    Url::from_file_path(path).unwrap().to_string()
}

#[tokio::test]
async fn stale_local_workspace_is_removed_from_storage_and_recent_lists() {
    let fixture = fixture().await;
    let support = fixture.root().join("Library/Application Support/Cursor");
    let missing = fixture.root().join("missing-workspace");
    let existing = fixture.root().join("existing-workspace");
    std::fs::create_dir_all(&existing).unwrap();
    let remote = "vscode-remote://ssh-remote%2Bhost/home/user/project";
    let missing_uri = file_uri(&missing);
    let existing_uri = file_uri(&existing);

    for (id, file) in [("ws-missing", "gone"), ("ws-remote", "remote")] {
        let directory = support.join("User/workspaceStorage").join(id);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join(file), b"state").unwrap();
    }

    let mut conn = helpers::open(&fixture.paths.global_db()).await;
    let metadata = serde_json::to_vec(&serde_json::json!({
        "entries": [
            {"workspaceId": "ws-missing", "folderUri": missing_uri.clone()},
            {"workspaceId": "ws-remote", "folderUri": remote},
            {"workspaceId": "ws-existing", "folderUri": existing_uri.clone()},
        ]
    }))
    .unwrap();
    helpers::insert(
        &mut conn,
        "ItemTable",
        "workspaceMetadata.entries",
        &metadata,
    )
    .await;
    let recent = serde_json::to_vec(&serde_json::json!({
        "entries": [
            {"folderUri": missing_uri.clone()},
            {"folderUri": existing_uri.clone()},
            {"folderUri": remote},
        ]
    }))
    .unwrap();
    helpers::insert(
        &mut conn,
        "ItemTable",
        "history.recentlyOpenedPathsList",
        &recent,
    )
    .await;
    let projects = serde_json::to_vec(&serde_json::json!([
        {"workspaceIdentifier": {"uri": {"external": missing_uri.clone()}}},
        {"workspaceIdentifier": {"uri": {"external": existing_uri.clone()}}},
        {"workspaceIdentifier": {"uri": {"external": remote}}},
    ]))
    .unwrap();
    helpers::insert(
        &mut conn,
        "ItemTable",
        "cursor/glass.additionalProjects",
        &projects,
    )
    .await;
    drop(conn);

    let storage = support.join("User/globalStorage/storage.json");
    let mut workspaces = serde_json::Map::new();
    for uri in [&missing_uri, &existing_uri] {
        workspaces.insert(uri.clone(), serde_json::json!("__default__profile__"));
    }
    workspaces.insert(remote.to_owned(), serde_json::json!("__default__profile__"));
    std::fs::write(
        &storage,
        serde_json::to_vec(&serde_json::json!({
            "profileAssociations": {"workspaces": workspaces}
        }))
        .unwrap(),
    )
    .unwrap();

    let plan = plan_at(&fixture.paths, &request(&[EMPTY], false))
        .await
        .unwrap();
    assert_eq!(plan.recent_workspace_entries, 4);
    assert_eq!(plan.stale_workspace_files, 1);
    apply_at(&fixture.paths, &plan, stopped).await.unwrap();

    assert!(!support.join("User/workspaceStorage/ws-missing").exists());
    assert!(support.join("User/workspaceStorage/ws-remote").exists());

    let mut conn = helpers::open(&fixture.paths.global_db()).await;
    let metadata: serde_json::Value = serde_json::from_slice(
        &sqlx::query_scalar::<_, Vec<u8>>(
            "SELECT CAST(value AS BLOB) FROM ItemTable WHERE key = 'workspaceMetadata.entries'",
        )
        .fetch_one(&mut conn)
        .await
        .unwrap(),
    )
    .unwrap();
    let entries = metadata["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert!(entries
        .iter()
        .all(|entry| entry["folderUri"] != missing_uri));

    let recent: serde_json::Value = serde_json::from_slice(
        &sqlx::query_scalar::<_, Vec<u8>>(
            "SELECT CAST(value AS BLOB) FROM ItemTable WHERE key = 'history.recentlyOpenedPathsList'",
        )
        .fetch_one(&mut conn)
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(recent["entries"].as_array().unwrap().len(), 2);

    let storage: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&storage).unwrap()).unwrap();
    let workspaces = storage["profileAssociations"]["workspaces"]
        .as_object()
        .unwrap();
    assert_eq!(workspaces.len(), 2);
    assert!(!workspaces.contains_key(&missing_uri));
    assert!(workspaces.contains_key(&existing_uri));
    assert!(workspaces.contains_key(remote));
}

#[tokio::test]
async fn retired_project_removes_caches_tools_and_transcripts() {
    let fixture = fixture().await;
    let projects = fixture.root().join(".cursor/projects");
    let project = projects.join("p2");
    let transcript = project.join(format!("agent-transcripts/{EMPTY}"));
    std::fs::create_dir_all(&transcript).unwrap();
    std::fs::write(transcript.join("session.jsonl"), b"state").unwrap();
    for path in [
        "mcps/state".to_owned(),
        "terminals/state".to_owned(),
        "canvases/node_modules/state".to_owned(),
        "agent-tools/state".to_owned(),
    ] {
        let path = project.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"state").unwrap();
    }

    let plan = plan_at(&fixture.paths, &request(&[EMPTY], false))
        .await
        .unwrap();
    assert!(plan.project_files >= 4);
    apply_at(&fixture.paths, &plan, stopped).await.unwrap();
    assert!(!project.exists());
}

#[tokio::test]
async fn project_with_a_remaining_transcript_keeps_its_caches() {
    let fixture = fixture().await;
    let project = fixture.root().join(".cursor/projects/p3");
    let transcript = project.join(format!("agent-transcripts/{HISTORY}"));
    std::fs::create_dir_all(&transcript).unwrap();
    std::fs::write(transcript.join("session.jsonl"), b"state").unwrap();
    for path in ["mcps/state".to_owned(), "agent-tools/state".to_owned()] {
        let path = project.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"state").unwrap();
    }

    let plan = plan_at(&fixture.paths, &request(&[EMPTY], false))
        .await
        .unwrap();
    apply_at(&fixture.paths, &plan, stopped).await.unwrap();
    assert!(project.join("mcps/state").exists());
    assert!(project.join("agent-tools/state").exists());
}

#[tokio::test]
async fn orphan_transcripts_retire_their_project() {
    let fixture = fixture().await;
    let orphan = "99999999-9999-9999-9999-999999999999";
    let project = fixture.root().join(".cursor/projects/p4");
    let transcript = project.join(format!("agent-transcripts/{orphan}"));
    std::fs::create_dir_all(&transcript).unwrap();
    std::fs::write(transcript.join("session.jsonl"), b"state").unwrap();
    let cache = project.join("mcps/state");
    std::fs::create_dir_all(cache.parent().unwrap()).unwrap();
    std::fs::write(cache, b"state").unwrap();

    let plan = plan_at(&fixture.paths, &request(&[EMPTY], false))
        .await
        .unwrap();
    apply_at(&fixture.paths, &plan, stopped).await.unwrap();
    assert!(!project.exists());
}

#[tokio::test]
async fn empty_window_retires_caches_but_keeps_user_canvas() {
    let fixture = fixture().await;
    let project = fixture.root().join(".cursor/projects/empty-window");
    for path in [
        "mcps/state".to_owned(),
        "canvases/node_modules/state".to_owned(),
        "canvases/tsconfig.json".to_owned(),
        "canvases/app.tsx".to_owned(),
    ] {
        let path = project.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"state").unwrap();
    }

    let plan = plan_at(&fixture.paths, &request(&[EMPTY], false))
        .await
        .unwrap();
    apply_at(&fixture.paths, &plan, stopped).await.unwrap();
    assert!(!project.join("mcps").exists());
    assert!(!project.join("canvases/node_modules").exists());
    assert!(!project.join("canvases/tsconfig.json").exists());
    assert!(project.join("canvases/app.tsx").exists());
    assert!(project.exists());
}

#[tokio::test]
async fn generated_tsconfig_does_not_keep_a_retired_project() {
    let fixture = fixture().await;
    let project = fixture.root().join(".cursor/projects/tsconfig-only");
    let canvases = project.join("canvases");
    std::fs::create_dir_all(&canvases).unwrap();
    std::fs::write(canvases.join("tsconfig.json"), b"generated").unwrap();

    let plan = plan_at(&fixture.paths, &request(&[EMPTY], false))
        .await
        .unwrap();
    apply_at(&fixture.paths, &plan, stopped).await.unwrap();
    assert!(!project.exists());
}

#[tokio::test]
async fn local_loop_session_directories_follow_the_session() {
    for id in [HISTORY, ORPHAN] {
        let fixture = fixture().await;
        let directory = fixture
            .root()
            .join(".cursor-byok/local-loop/sessions")
            .join(id);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("session.sqlite"), b"session").unwrap();

        let plan = plan_at(&fixture.paths, &request(&[id], false))
            .await
            .unwrap();
        apply_at(&fixture.paths, &plan, stopped).await.unwrap();
        assert!(!directory.exists(), "{id}");
    }

    let fixture = fixture().await;
    let orphan = fixture
        .root()
        .join(".cursor-byok/local-loop/sessions")
        .join(ORPHAN);
    std::fs::create_dir_all(&orphan).unwrap();
    std::fs::write(orphan.join("session.sqlite"), b"session").unwrap();
    let plan = plan_at(&fixture.paths, &request(&[EMPTY], false))
        .await
        .unwrap();
    apply_at(&fixture.paths, &plan, stopped).await.unwrap();
    assert!(
        !orphan.exists(),
        "orphan local-loop data follows any cleanup"
    );
}

#[tokio::test]
async fn advanced_scopes_are_deleted_only_when_requested() {
    let fixture = fixture().await;
    let support = fixture.root().join("Library/Application Support/Cursor");
    let dot_cursor = fixture.root().join(".cursor");
    for (path, file) in [
        (support.join("logs"), "log"),
        (support.join("Partitions/cursor-browser"), "cookie"),
        (support.join("User/History"), "entry"),
        (dot_cursor.join("ai-tracking"), "tracking"),
    ] {
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join(file), b"data").unwrap();
    }

    let plan = plan_at(&fixture.paths, &request(&[EMPTY], false))
        .await
        .unwrap();
    assert_eq!(
        (
            plan.browser_files,
            plan.history_files,
            plan.ai_tracking_files
        ),
        (0, 0, 0)
    );

    let mut selection = request(&[EMPTY], true);
    selection.include_browser = true;
    selection.include_history = true;
    selection.include_ai_tracking = true;
    let plan = plan_at(&fixture.paths, &selection).await.unwrap();
    assert!(plan.cache_files >= 1);
    assert!(plan.browser_files >= 1);
    assert!(plan.history_files >= 1);
    assert!(plan.ai_tracking_files >= 1);
    apply_at(&fixture.paths, &plan, stopped).await.unwrap();

    for path in [
        support.join("logs"),
        support.join("Partitions/cursor-browser"),
        support.join("User/History"),
        dot_cursor.join("ai-tracking"),
    ] {
        assert!(!path.exists(), "{}", path.display());
    }
}
