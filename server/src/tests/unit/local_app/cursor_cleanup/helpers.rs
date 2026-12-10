//! SQLite helpers shared by the fixture writers.
use std::path::Path;

use sqlx::{Connection, Executor, SqliteConnection};

pub(super) async fn open(path: &Path) -> SqliteConnection {
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true);
    SqliteConnection::connect_with(&options).await.unwrap()
}

pub(super) async fn create(connection: &mut SqliteConnection, statements: &[&str]) {
    for statement in statements {
        connection.execute(*statement).await.unwrap();
    }
}

pub(super) async fn insert(
    connection: &mut SqliteConnection,
    table: &str,
    key: &str,
    value: &[u8],
) {
    sqlx::query(&format!("INSERT INTO {table} VALUES (?, ?)"))
        .bind(key)
        .bind(value)
        .execute(connection)
        .await
        .unwrap();
}
