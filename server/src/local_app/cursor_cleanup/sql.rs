//! SQLite access shared by the scan and apply.
use std::{path::Path, time::Duration};

use futures_util::TryStreamExt as _;
use sqlx::{sqlite::SqliteConnectOptions, Connection, SqliteConnection};

use crate::{Error, Result};

pub(super) async fn open(path: &Path) -> Result<SqliteConnection> {
    if !super::paths::unlinked(path) {
        return Err(Error::Config(format!(
            "cleanup requires a non-linked database: {}",
            path.display()
        )));
    }
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut sidecar = path.as_os_str().to_owned();
        sidecar.push(suffix);
        match std::fs::symlink_metadata(&sidecar) {
            Ok(metadata) if metadata.is_file() => (),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            _ => {
                return Err(Error::Config(format!(
                    "unsafe SQLite sidecar: {}",
                    Path::new(&sidecar).display()
                )))
            }
        }
    }
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(false)
        .busy_timeout(Duration::from_secs(30))
        .pragma("secure_delete", "ON");
    Ok(SqliteConnection::connect_with(&options).await?)
}

pub(super) async fn table_exists(connection: &mut SqliteConnection, table: &str) -> Result<bool> {
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?")
            .bind(table)
            .fetch_one(connection)
            .await?;
    Ok(count > 0)
}

pub(super) async fn for_each_row(
    connection: &mut SqliteConnection,
    query: &str,
    mut visit: impl FnMut(&sqlx::sqlite::SqliteRow),
) -> Result<()> {
    let mut rows = sqlx::query(query).fetch(connection);
    while let Some(row) = rows.try_next().await? {
        visit(&row);
    }
    Ok(())
}

pub(super) async fn compact(connection: &mut SqliteConnection) -> Result<()> {
    for statement in [
        "PRAGMA wal_checkpoint(TRUNCATE)",
        "VACUUM",
        "PRAGMA wal_checkpoint(TRUNCATE)",
    ] {
        sqlx::query(statement).execute(&mut *connection).await?;
    }
    Ok(())
}
