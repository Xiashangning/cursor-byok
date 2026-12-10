//! Deletes exactly what a resolved plan names, then reclaims the freed space.
use std::{
    collections::{BTreeSet, HashMap},
    path::Path,
};

use sqlx::{Connection, SqliteConnection};

use super::{paths, plan::Targets, sql, Error, Result};

pub(super) async fn execute(paths: &paths::CursorPaths, targets: Targets) -> Result<()> {
    if !targets.conversation_ids.is_empty() {
        delete_search_rows(&paths.search_db(), &targets.conversation_ids).await?;
    }
    for group in [
        &targets.session_paths,
        &targets.cache_paths,
        &targets.browser_paths,
        &targets.history_paths,
        &targets.ai_tracking_paths,
        &targets.stale_workspace_paths,
        &targets.project_paths,
    ] {
        paths::remove(group)?;
    }
    for directory in &targets.project_empty_dirs {
        paths::remove_empty_dir(directory)?;
    }

    let mut keys_by_database = targets.database_keys.clone();
    merge_keys(&mut keys_by_database, &targets.orphan_database_keys);
    merge_keys(&mut keys_by_database, &targets.orphan_layout_keys);
    for (database, planned) in &keys_by_database {
        let mut connection = sql::open(database).await?;
        let mut deleted = delete_rows(&mut connection, &targets.conversation_ids, planned).await?;
        if database == &paths.global_db() {
            deleted += update_items(&mut connection, &targets.item_updates).await?;
        }
        if deleted > 0 {
            sql::compact(&mut connection).await?;
        }
    }
    if let Some(bytes) = &targets.storage_json {
        paths::write(&paths.storage_file(), bytes)?;
    }
    Ok(())
}

fn merge_keys(
    target: &mut HashMap<std::path::PathBuf, HashMap<String, Vec<String>>>,
    source: &HashMap<std::path::PathBuf, HashMap<String, Vec<String>>>,
) {
    for (database, tables) in source {
        for (table, keys) in tables {
            target
                .entry(database.clone())
                .or_default()
                .entry(table.clone())
                .or_default()
                .extend(keys.iter().cloned());
        }
    }
}

async fn delete_rows(
    connection: &mut SqliteConnection,
    conversation_ids: &BTreeSet<String>,
    planned: &HashMap<String, Vec<String>>,
) -> Result<u64> {
    let mut deleted = 0;
    if sql::table_exists(connection, "composerHeaders").await? {
        for id in conversation_ids {
            deleted += sqlx::query("DELETE FROM composerHeaders WHERE composerId = ?")
                .bind(id)
                .execute(&mut *connection)
                .await?
                .rows_affected();
        }
    }
    for (table, keys) in planned {
        deleted += delete_keys(connection, table, keys).await?;
    }
    Ok(deleted)
}

async fn delete_keys(
    connection: &mut SqliteConnection,
    table: &str,
    keys: &[String],
) -> Result<u64> {
    let mut deleted = 0;
    for chunk in keys.chunks(200) {
        let placeholders = vec!["?"; chunk.len()].join(",");
        let statement = format!("DELETE FROM {table} WHERE key IN ({placeholders})");
        let mut query = sqlx::query(&statement);
        for key in chunk {
            query = query.bind(key);
        }
        deleted += query.execute(&mut *connection).await?.rows_affected();
    }
    Ok(deleted)
}

async fn update_items(
    connection: &mut SqliteConnection,
    updates: &[(String, Vec<u8>)],
) -> Result<u64> {
    let mut updated = 0;
    for (key, value) in updates {
        let affected = sqlx::query("UPDATE ItemTable SET value = ? WHERE key = ?")
            .bind(value)
            .bind(key)
            .execute(&mut *connection)
            .await?
            .rows_affected();
        if affected != 1 {
            return Err(Error::Config(format!("清理目标已变化，请重新预览：{key}")));
        }
        updated += affected;
    }
    Ok(updated)
}

async fn delete_search_rows(path: &Path, ids: &BTreeSet<String>) -> Result<()> {
    if !path.is_file() {
        return Ok(());
    }
    let mut connection = sql::open(path).await?;
    let mut transaction = connection.begin().await?;
    // FTS rows must be deleted before the conversations that map their rowids.
    // An explicit rollback leaves no journal sidecar behind when a statement fails.
    let deleted = match async {
        let mut deleted = 0;
        for (table, statement) in [
            ("conversation_fts", "DELETE FROM conversation_fts WHERE rowid IN (SELECT conversations.fts_rowid FROM conversations WHERE conversations.id = ?)"),
            ("conversation_search_candidates", "DELETE FROM conversation_search_candidates WHERE id = ?"),
            ("conversations", "DELETE FROM conversations WHERE id = ?"),
        ] {
            if sql::table_exists(&mut transaction, table).await? {
                for id in ids {
                    deleted += sqlx::query(statement)
                        .bind(id)
                        .execute(&mut *transaction)
                        .await?
                        .rows_affected();
                }
            }
        }
        Ok::<_, Error>(deleted)
    }
    .await
    {
        Ok(deleted) => deleted,
        Err(error) => {
            transaction.rollback().await?;
            return Err(error);
        }
    };
    transaction.commit().await?;
    if deleted > 0 {
        sql::compact(&mut connection).await?;
    }
    Ok(())
}
