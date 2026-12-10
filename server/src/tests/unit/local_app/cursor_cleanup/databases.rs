use std::path::Path;

use sqlx::Connection;

use super::{
    fixture::*,
    helpers::{create, insert, open},
};

pub(super) async fn write_global_db(path: &Path) {
    let mut connection = open(path).await;
    create(
        &mut connection,
        &[
            "CREATE TABLE composerHeaders (composerId TEXT PRIMARY KEY, isSubagent INTEGER, isArchived INTEGER, createdAt INTEGER, lastUpdatedAt INTEGER, value BLOB)",
            "CREATE TABLE cursorDiskKV (key TEXT PRIMARY KEY, value BLOB)",
            "CREATE TABLE ItemTable (key TEXT PRIMARY KEY, value BLOB)",
        ],
    )
    .await;
    for (id, subagent, archived, parent) in [
        (ACTIVE, 0, 0, None),
        (HISTORY, 0, 0, None),
        (EMPTY, 0, 0, None),
        (ARCHIVED, 0, 1, None),
        (SUBAGENT, 1, 0, Some(HISTORY)),
        (DRAFT, 0, 0, None),
    ] {
        let value = serde_json::json!({
            "name": format!("session {id}"),
            "isDraft": id == DRAFT,
            "subagentInfo": parent.map(|parent| serde_json::json!({ "parentComposerId": parent })),
        });
        sqlx::query("INSERT INTO composerHeaders VALUES (?, ?, ?, ?, ?, ?)")
            .bind(id)
            .bind(subagent)
            .bind(archived)
            .bind(TIMESTAMP)
            .bind(TIMESTAMP)
            .bind(serde_json::to_vec(&value).unwrap())
            .execute(&mut connection)
            .await
            .unwrap();
    }
    // One stored message each for the active and history conversations.
    for id in [ACTIVE, HISTORY] {
        insert(
            &mut connection,
            "cursorDiskKV",
            &format!("bubbleId:{id}:bubble-1"),
            br#"{"text":"hello"}"#,
        )
        .await;
    }
    // One digest has a text reference here; the other has a binary reference in a workspace.
    insert(
        &mut connection,
        "cursorDiskKV",
        &format!("agentKv:blob:{BLOB_LIVE}"),
        br#"{"payload":"live"}"#,
    )
    .await;
    insert(
        &mut connection,
        "cursorDiskKV",
        &format!("agentKv:blob:{BLOB_BINARY_REF}"),
        br#"{"payload":"dead"}"#,
    )
    .await;
    // The live blob is referenced by a row no cleanup ever deletes.
    insert(
        &mut connection,
        "ItemTable",
        "workbench.survivingState",
        format!("{{\"digest\":\"{BLOB_LIVE}\"}}").as_bytes(),
    )
    .await;
    connection.close().await.unwrap();
}

pub(super) async fn write_workspace_db(path: &Path) {
    let mut connection = open(path).await;
    create(
        &mut connection,
        &[
            "CREATE TABLE ItemTable (key TEXT PRIMARY KEY, value BLOB)",
            "CREATE TABLE cursorDiskKV (key TEXT PRIMARY KEY, value BLOB)",
        ],
    )
    .await;
    insert(
        &mut connection,
        "cursorDiskKV",
        &format!("bubbleId:{HISTORY}:bubble-2"),
        br#"{"text":"workspace copy"}"#,
    )
    .await;
    insert(
        &mut connection,
        "ItemTable",
        "opaque.binary-reference",
        &[0xbb; 32],
    )
    .await;
    connection.close().await.unwrap();
}

pub(super) async fn write_agent_host_db(path: &Path) {
    let mut connection = open(path).await;
    create(
        &mut connection,
        &["CREATE TABLE cursorDiskKV (key TEXT PRIMARY KEY, value BLOB)"],
    )
    .await;
    insert(
        &mut connection,
        "cursorDiskKV",
        &format!("composerData:{HISTORY}"),
        br#"{}"#,
    )
    .await;
    connection.close().await.unwrap();
}
