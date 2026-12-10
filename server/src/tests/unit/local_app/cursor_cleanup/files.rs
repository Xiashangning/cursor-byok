use std::{collections::BTreeSet, path::Path};

use sqlx::Connection;

use crate::local_app::cursor_cleanup::sql;

use super::{
    fixture::*,
    helpers::{create, open},
};

pub(super) async fn write_search_db(path: &Path) {
    let mut connection = open(path).await;
    create(
        &mut connection,
        &[
            "CREATE TABLE conversations (id TEXT PRIMARY KEY, fts_rowid INTEGER, title TEXT, updated_at INTEGER, is_archived INTEGER)",
            "CREATE TABLE conversation_fts (rowid INTEGER PRIMARY KEY, content TEXT)",
            "CREATE TABLE conversation_search_candidates (id TEXT PRIMARY KEY, data BLOB)",
        ],
    )
    .await;
    for (id, rowid, archived) in [(HISTORY, 1, 0), (ARCHIVED, 2, 1)] {
        sqlx::query("INSERT INTO conversations VALUES (?, ?, ?, ?, ?)")
            .bind(id)
            .bind(rowid)
            .bind(format!("search {id}"))
            .bind(TIMESTAMP)
            .bind(archived)
            .execute(&mut connection)
            .await
            .unwrap();
        sqlx::query("INSERT INTO conversation_fts VALUES (?, ?)")
            .bind(rowid)
            .bind("indexed text")
            .execute(&mut connection)
            .await
            .unwrap();
        sqlx::query("INSERT INTO conversation_search_candidates VALUES (?, ?)")
            .bind(id)
            .bind(br#"{}"#.as_slice())
            .execute(&mut connection)
            .await
            .unwrap();
    }
    connection.close().await.unwrap();
}

pub(super) fn write_files(dot_cursor: &Path, support: &Path) {
    for id in [HISTORY, ORPHAN] {
        let directory = dot_cursor.join("projects/p1/agent-transcripts").join(id);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join(format!("{id}.jsonl")),
            format!(
                "{{\"role\":\"assistant\",\"text\":\"skip\"}}\n{{\"role\":\"user\",\"message\":{{\"content\":\"<user_query>first question for {id}</user_query>\"}}}}\n"
            ),
        )
        .unwrap();
    }
    let store = support.join("AgentStores/cursor_agent_stores").join(ORPHAN);
    std::fs::create_dir_all(&store).unwrap();
    std::fs::write(store.join("state.json"), "{}").unwrap();
    std::fs::write(support.join("Cache/entry.bin"), "cached").unwrap();
}

#[tokio::test]
async fn duplicate_transcripts_are_counted_previewed_and_deleted_together() {
    use super::{plan_at, request, scan_at, stopped, SessionKind};
    let f = fixture().await;
    let projects = f.root().join(".cursor/projects");
    let first = projects.join("p1/agent-transcripts").join(EMPTY);
    let second = projects.join("p2/agent-transcripts").join(EMPTY);
    let assistant = r#"{"role":"assistant","text":"hello"}"#;
    let user = r#"{"role":"user","text":"second project"}"#;
    for (dir, content) in [(&first, assistant), (&second, user)] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(format!("{EMPTY}.jsonl")), content).unwrap();
    }
    let scan = scan_at(&f.paths, false).await.unwrap();
    let session = scan.sessions.iter().find(|s| s.id == EMPTY).unwrap();
    assert_eq!(
        (session.kind, session.message_count),
        (SessionKind::History, 2)
    );
    assert_eq!(session.preview, "second project");
    let plan = plan_at(&f.paths, &request(&[EMPTY], false)).await.unwrap();
    let orphan_bytes = std::fs::read(
        projects
            .join("p1/agent-transcripts")
            .join(ORPHAN)
            .join(format!("{ORPHAN}.jsonl")),
    )
    .unwrap()
    .len();
    assert_eq!(
        (plan.sessions, plan.files, plan.bytes),
        (1, 3, (assistant.len() + user.len() + orphan_bytes) as u64),
        "two duplicate transcripts plus the fixture orphan transcript"
    );
    assert_eq!(
        super::super::apply_at(&f.paths, &plan, stopped)
            .await
            .unwrap(),
        plan
    );
    assert!(!first.exists() && !second.exists());
    assert!(projects.join("p1/agent-transcripts").join(HISTORY).is_dir());
}

#[tokio::test]
async fn unreadable_transcript_blocks_scan_plan_and_apply() {
    use super::{plan_at, request, scan_at, stopped};
    let f = fixture().await;
    let selection = request(&[EMPTY], false);
    let dir = f
        .root()
        .join(".cursor/projects/p1/agent-transcripts")
        .join(EMPTY);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join(format!("{EMPTY}.jsonl"));
    std::fs::write(&file, b"\n").unwrap();
    let plan = plan_at(&f.paths, &selection).await.unwrap();
    std::fs::write(&file, [0xff]).unwrap();
    let before = f.non_cache_files();
    assert!(scan_at(&f.paths, false)
        .await
        .unwrap_err()
        .to_string()
        .contains(EMPTY));
    assert!(plan_at(&f.paths, &selection).await.is_err());
    assert!(super::super::apply_at(&f.paths, &plan, stopped)
        .await
        .is_err());
    assert!(before == f.non_cache_files());
}

pub(super) async fn ids(path: &Path, table: &str, column: &str) -> BTreeSet<String> {
    let mut connection = sql::open(path).await.unwrap();
    let rows: Vec<String> = sqlx::query_scalar(&format!("SELECT {column} FROM {table}"))
        .fetch_all(&mut connection)
        .await
        .unwrap();
    rows.into_iter().collect()
}

pub(super) async fn keys(path: &Path, table: &str) -> BTreeSet<String> {
    ids(path, table, "key").await
}

pub(super) async fn fts_rowids(path: &Path) -> Vec<i64> {
    let mut connection = sql::open(path).await.unwrap();
    sqlx::query_scalar("SELECT rowid FROM conversation_fts ORDER BY rowid")
        .fetch_all(&mut connection)
        .await
        .unwrap()
}
