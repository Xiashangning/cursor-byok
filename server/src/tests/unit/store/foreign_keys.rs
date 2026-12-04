use crate::store::Store;

/// The fresh-database path must enforce foreign keys through the pooled
/// connection: only the two detail tables declare them, both cascading from
/// `llm_calls`.
#[tokio::test]
async fn fresh_database_enforces_foreign_keys_from_connection_options() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let foreign_keys: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(foreign_keys, 1);

    let error = sqlx::query(
        "INSERT INTO llm_call_requests(call_id, headers_json, body_json, byte_count)
         VALUES ('missing', '{}', '{}', 2)",
    )
    .execute(store.pool())
    .await
    .unwrap_err();
    let database = error.as_database_error().unwrap();
    assert_eq!(database.code().as_deref(), Some("787"), "{error}");
}
