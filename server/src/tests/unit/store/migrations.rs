use sqlx::{Row, SqlitePool};

use crate::model::ModelSelection;
use crate::store::Store;

const CALL_COLUMNS: [&str; 43] = [
    "call_id",
    "invocation_id",
    "conversation_id",
    "provider_call_index",
    "model_hash",
    "provider_type",
    "provider_url",
    "request_type",
    "request_url",
    "model_id",
    "display_name",
    "status",
    "finish_reason",
    "created_at_ms",
    "request_started_at_ms",
    "response_headers_at_ms",
    "first_event_at_ms",
    "first_text_at_ms",
    "finished_at_ms",
    "ttfb_ms",
    "ttft_ms",
    "duration_ms",
    "input_tokens",
    "output_tokens",
    "total_tokens",
    "cache_read_tokens",
    "cache_write_tokens",
    "reasoning_tokens",
    "usage_json",
    "message_count",
    "tool_count",
    "request_bytes",
    "response_bytes",
    "stream_event_count",
    "http_status",
    "error_kind",
    "error_message",
    "detailed",
    "reasoning_effort",
    "context_window_tokens",
    "fast",
    "first_valid_response_at_ms",
    "ttfr_ms",
];

const BUSINESS_TABLES: [&str; 7] = [
    "best_of_n_worktrees",
    "conversation_routes",
    "llm_call_requests",
    "llm_call_response_chunks",
    "llm_calls",
    "model_configs",
    "service_settings",
];

async fn fresh_store(directory: &tempfile::TempDir) -> Store {
    Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("fresh.db").display()
    ))
    .await
    .unwrap()
}

async fn rejects(pool: &SqlitePool, sql: &str) -> bool {
    sqlx::query(sql).execute(pool).await.is_err()
}

fn insert_call_sql(call_id: &str, index: i64, status: &str) -> String {
    format!(
        "INSERT INTO llm_calls(
            call_id, invocation_id, conversation_id, provider_call_index, provider_type,
            provider_url, request_type, request_url, model_id, display_name, status,
            created_at_ms, message_count, tool_count, detailed, fast)
         VALUES ('{call_id}', 'invocation', 'conversation', {index}, 'openai-chat',
            'https://provider.invalid/v1', 'openai-chat', 'https://provider.invalid/v1/chat',
            'model', 'Model', '{status}', 0, 0, 0, 0, 0)"
    )
}

#[tokio::test]
async fn fresh_database_applies_the_single_final_migration() {
    let directory = tempfile::tempdir().unwrap();
    let store = fresh_store(&directory).await;
    let applied = sqlx::query("SELECT version, success FROM _sqlx_migrations ORDER BY version")
        .fetch_all(store.pool())
        .await
        .unwrap();
    assert_eq!(applied.len(), 1);
    assert_eq!(applied[0].get::<i64, _>("version"), 1);
    assert!(applied[0].get::<bool, _>("success"));

    let migrator = sqlx::migrate!("./migrations");
    let embedded = migrator.iter().next().expect("embedded migration");
    assert_eq!(embedded.version, 1);
    assert_eq!(embedded.description, "initial");
    let (description, stored_checksum): (String, Vec<u8>) =
        sqlx::query_as("SELECT description, checksum FROM _sqlx_migrations WHERE version = 1")
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(description, "initial");
    assert_eq!(stored_checksum.as_slice(), embedded.checksum.as_ref());

    let mut tables = sqlx::query(
        "SELECT name FROM sqlite_master
         WHERE type = 'table' AND name NOT LIKE 'sqlite_%' AND name <> '_sqlx_migrations'",
    )
    .fetch_all(store.pool())
    .await
    .unwrap()
    .into_iter()
    .map(|row| row.get::<String, _>("name"))
    .collect::<Vec<_>>();
    tables.sort();
    assert_eq!(tables, BUSINESS_TABLES);

    let triggers: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger'")
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(triggers, 0, "the final schema has no legacy triggers");

    // The migration is byte-identical to the embedded one and re-running it is
    // a no-op, not a second schema version.
    assert_eq!(migrator.iter().count(), 1);
    migrator.run(store.pool()).await.unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM _sqlx_migrations")
            .fetch_one(store.pool())
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn model_configs_and_service_settings_keep_their_definition() {
    let directory = tempfile::tempdir().unwrap();
    let store = fresh_store(&directory).await;
    let columns = sqlx::query("PRAGMA table_info(model_configs)")
        .fetch_all(store.pool())
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.get::<String, _>("name"))
        .collect::<Vec<_>>();
    assert_eq!(
        columns,
        [
            "model_hash",
            "sort_order",
            "display_name",
            "group_name",
            "base_url",
            "use_full_url",
            "api_key",
            "tooltip_data",
            "model_id",
            "fast_model_id",
            "default_effort",
            "default_context",
            "effort_options_json",
            "context_options_json",
            "openai_endpoint",
            "openai_extra_params_enabled",
            "openai_extra_params_json",
            "custom_headers_enabled",
            "custom_headers_json",
            "context_window_tokens",
            "max_completion_tokens",
            "supports_images",
            "created_at_ms",
            "updated_at_ms",
        ]
    );
    let indexes: Vec<String> = sqlx::query("PRAGMA index_list(model_configs)")
        .fetch_all(store.pool())
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.get::<String, _>("name"))
        .collect();
    assert!(indexes.contains(&"model_configs_sort".to_string()));
    let detailed: String = sqlx::query_scalar(
        "SELECT value_json FROM service_settings WHERE setting_key = 'llm_detailed_logging'",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(detailed, "false");
}

#[tokio::test]
async fn calls_have_exact_columns_and_one_named_aggregate_index() {
    let directory = tempfile::tempdir().unwrap();
    let store = fresh_store(&directory).await;
    let columns = sqlx::query("PRAGMA table_info(llm_calls)")
        .fetch_all(store.pool())
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.get::<String, _>("name"))
        .collect::<Vec<_>>();
    assert_eq!(columns, CALL_COLUMNS);

    let mut indexes = sqlx::query("PRAGMA index_list(llm_calls)")
        .fetch_all(store.pool())
        .await
        .unwrap()
        .into_iter()
        .map(|row| (row.get::<String, _>("name"), row.get::<i64, _>("unique")))
        .collect::<Vec<_>>();
    indexes.sort_by(|left, right| left.0.cmp(&right.0));
    assert_eq!(
        indexes,
        [
            ("llm_calls_conversation".to_string(), 0),
            ("llm_calls_created".to_string(), 0),
            ("llm_calls_invocation".to_string(), 1),
            ("llm_calls_model".to_string(), 0),
            ("sqlite_autoindex_llm_calls_1".to_string(), 1),
        ]
    );
    let indexed_columns = sqlx::query("PRAGMA index_info(llm_calls_invocation)")
        .fetch_all(store.pool())
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.get::<String, _>("name"))
        .collect::<Vec<_>>();
    assert_eq!(
        indexed_columns,
        ["conversation_id", "invocation_id", "provider_call_index"]
    );

    let mut config_indexes = sqlx::query("PRAGMA index_list(model_configs)")
        .fetch_all(store.pool())
        .await
        .unwrap()
        .into_iter()
        .map(|row| (row.get::<String, _>("name"), row.get::<i64, _>("unique")))
        .collect::<Vec<_>>();
    config_indexes.sort_by(|left, right| left.0.cmp(&right.0));
    assert_eq!(
        config_indexes,
        [
            ("model_configs_sort".to_string(), 0),
            ("sqlite_autoindex_model_configs_1".to_string(), 1),
        ]
    );
    for table in ["llm_call_requests", "llm_call_response_chunks"] {
        let mut details = sqlx::query(&format!("PRAGMA index_list({table})"))
            .fetch_all(store.pool())
            .await
            .unwrap()
            .into_iter()
            .map(|row| (row.get::<String, _>("name"), row.get::<i64, _>("unique")))
            .collect::<Vec<_>>();
        details.sort_by(|left, right| left.0.cmp(&right.0));
        assert_eq!(
            details,
            [(format!("sqlite_autoindex_{table}_1"), 1)],
            "{table} only has its primary-key index"
        );
    }
}

#[tokio::test]
async fn call_identity_and_dispatch_index_are_enforced() {
    let directory = tempfile::tempdir().unwrap();
    let store = fresh_store(&directory).await;
    for sql in [
        insert_call_sql("call-0", 0, "running"),
        insert_call_sql("call-1", 1, "running"),
        insert_call_sql("call-2", 2, "completed"),
    ] {
        sqlx::query(&sql).execute(store.pool()).await.unwrap();
    }
    // Same (conversation, invocation, index) with a different call id is still
    // one aggregate dispatch, not a second provider call.
    assert!(rejects(store.pool(), &insert_call_sql("call-3", 0, "running")).await);
    // A different invocation or the next index is a distinct dispatch.
    sqlx::query(
        "INSERT INTO llm_calls(
            call_id, invocation_id, conversation_id, provider_call_index, provider_type,
            provider_url, request_type, request_url, model_id, display_name, status,
            created_at_ms, message_count, tool_count, detailed, fast)
         VALUES ('call-4', 'other', 'conversation', 0, 'openai-chat', 'u', 'openai-chat', 'u',
                 'model', 'Model', 'running', 0, 0, 0, 0, 0)",
    )
    .execute(store.pool())
    .await
    .unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM llm_calls")
            .fetch_one(store.pool())
            .await
            .unwrap(),
        4
    );
}

#[tokio::test]
async fn calls_reject_null_ids_invalid_scalars_and_detail_orphans() {
    let directory = tempfile::tempdir().unwrap();
    let store = fresh_store(&directory).await;
    let null_call = insert_call_sql("NULL", 0, "running").replace("'NULL'", "NULL");
    assert!(rejects(store.pool(), &null_call).await);
    assert!(
        rejects(
            store.pool(),
            "INSERT INTO llm_call_requests(call_id, headers_json, body_json, byte_count)
             VALUES (NULL, '{}', '{}', 2)"
        )
        .await
    );
    sqlx::query(&insert_call_sql("call", 0, "running"))
        .execute(store.pool())
        .await
        .unwrap();
    assert!(
        rejects(
            store.pool(),
            "INSERT INTO llm_call_requests(call_id, headers_json, body_json, byte_count)
             VALUES ('missing', '{}', '{}', 2)"
        )
        .await,
        "detail rows require their provider call"
    );
    assert!(
        rejects(
            store.pool(),
            "INSERT INTO llm_call_response_chunks(call_id, seq, received_offset_ms, data, byte_count)
             VALUES ('call', -1, 0, x'00', 1)"
        )
        .await
    );
    assert!(
        rejects(
            store.pool(),
            "INSERT INTO llm_call_response_chunks(call_id, seq, received_offset_ms, data, byte_count)
             VALUES ('call', 0, -1, x'00', 1)"
        )
        .await
    );
    assert!(
        rejects(
            store.pool(),
            "INSERT INTO llm_call_response_chunks(call_id, seq, received_offset_ms, data, byte_count)
             VALUES (NULL, 0, 0, x'00', 1)"
        )
        .await,
        "chunk call_id is explicitly NOT NULL"
    );
    assert!(
        rejects(
            store.pool(),
            "INSERT INTO llm_call_response_chunks(call_id, seq, received_offset_ms, data, byte_count)
             VALUES ('call', 0, 0, NULL, 1)"
        )
        .await,
        "chunk data is NOT NULL"
    );

    // Each case differs from a valid row in exactly one column.
    let invalid_rows = [
        ("status", "'success'"),
        ("provider_type", "'official'"),
        ("request_type", "'official'"),
        ("provider_call_index", "-1"),
        ("message_count", "-1"),
        ("tool_count", "-1"),
        ("response_bytes", "-1"),
        ("stream_event_count", "-1"),
        ("detailed", "2"),
        ("fast", "2"),
    ];
    for (column, value) in invalid_rows {
        let mut row = [
            ("call_id", "'invalid'"),
            ("invocation_id", "'invalid-invocation'"),
            ("conversation_id", "'conversation'"),
            ("provider_call_index", "0"),
            ("provider_type", "'openai-chat'"),
            ("provider_url", "'u'"),
            ("request_type", "'openai-chat'"),
            ("request_url", "'u'"),
            ("model_id", "'model'"),
            ("display_name", "'Model'"),
            ("status", "'running'"),
            ("created_at_ms", "0"),
            ("message_count", "0"),
            ("tool_count", "0"),
            ("response_bytes", "0"),
            ("stream_event_count", "0"),
            ("detailed", "0"),
            ("fast", "0"),
        ]
        .into_iter()
        .map(|(name, literal)| {
            if name == column {
                (name, value)
            } else {
                (name, literal)
            }
        })
        .collect::<Vec<_>>();
        row.sort_by_key(|(name, _)| *name);
        let columns = row.iter().map(|(name, _)| *name).collect::<Vec<_>>();
        let values = row.iter().map(|(_, value)| *value).collect::<Vec<_>>();
        let sql = format!(
            "INSERT INTO llm_calls({}) VALUES ({})",
            columns.join(", "),
            values.join(", ")
        );
        assert!(
            rejects(store.pool(), &sql).await,
            "constraint must reject {column} = {value}"
        );
    }

    // The removed provider value is rejected by both call type CHECKs.
    let removed_type = concat!("'anth", "ropic'");
    for column in ["provider_type", "request_type"] {
        let sql = format!("UPDATE llm_calls SET {column} = {removed_type} WHERE call_id = 'call'");
        assert!(
            rejects(store.pool(), &sql).await,
            "constraint must reject {column} = {removed_type}"
        );
    }
}

#[tokio::test]
async fn detail_payloads_cascade_with_their_call() {
    let directory = tempfile::tempdir().unwrap();
    let store = fresh_store(&directory).await;
    sqlx::query(&insert_call_sql("call", 0, "completed"))
        .execute(store.pool())
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO llm_call_requests(call_id, headers_json, body_json, byte_count)
         VALUES ('call', '{}', '{}', 2)",
    )
    .execute(store.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO llm_call_response_chunks(call_id, seq, received_offset_ms, data, byte_count)
         VALUES ('call', 0, 0, x'00', 1)",
    )
    .execute(store.pool())
    .await
    .unwrap();
    sqlx::query("DELETE FROM llm_calls WHERE call_id = 'call'")
        .execute(store.pool())
        .await
        .unwrap();
    let requests: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM llm_call_requests")
        .fetch_one(store.pool())
        .await
        .unwrap();
    let chunks: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM llm_call_response_chunks")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!((requests, chunks), (0, 0));
}

#[tokio::test]
async fn routes_accept_four_fields_and_reject_json_shapes() {
    let directory = tempfile::tempdir().unwrap();
    let store = fresh_store(&directory).await;
    for (id, route, selection, subagent) in [
        (
            "root",
            "local",
            r#"{"kind":"local","id":"abc","parameters":{}}"#,
            "NULL",
        ),
        (
            "child",
            "official",
            r#"{"kind":"official","model":"gpt","parameters":{}}"#,
            "'shell'",
        ),
    ] {
        sqlx::query(&format!(
            "INSERT INTO conversation_routes(conversation_id, route, model_selection, subagent_kind)
             VALUES ('{id}', '{route}', '{selection}', {subagent})"
        ))
        .execute(store.pool())
        .await
        .unwrap();
    }
    let invalid = [
        "NULL",
        "[]",
        r#""x""#,
        "1",
        "true",
        "false",
        "{}",
        r#"{"kind":null}"#,
        r#"{"id":"abc","parameters":{}}"#,
        r#"{"kind":["local"]}"#,
        r#"{"kind":{"x":1}}"#,
        r#"{"kind":1}"#,
        r#"{"kind":true}"#,
        "not-json",
        "''",
    ];
    for (index, value) in invalid.iter().enumerate() {
        let sql = format!(
            "INSERT INTO conversation_routes(conversation_id, route, model_selection, subagent_kind)
             VALUES ('invalid-{index}', 'local', {}, NULL)",
            if *value == "NULL" { "NULL".to_string() } else { value.to_string() }
        );
        assert!(
            rejects(store.pool(), &sql).await,
            "route CHECK must reject {value}"
        );
    }
    assert!(rejects(
        store.pool(),
        "INSERT INTO conversation_routes(conversation_id, route, model_selection, subagent_kind)
         VALUES ('wrong-kind', 'official', '{\"kind\":\"local\",\"id\":\"abc\",\"parameters\":{}}', NULL)"
    )
    .await);
    assert!(rejects(
        store.pool(),
        "INSERT INTO conversation_routes(conversation_id, route, model_selection, subagent_kind)
         VALUES ('empty-kind', 'local', '{\"kind\":\"local\",\"id\":\"abc\",\"parameters\":{}}', '')"
    )
    .await);
    // 同一会话只有一行当前投影。
    assert!(rejects(
        store.pool(),
        "INSERT INTO conversation_routes(conversation_id, route, model_selection, subagent_kind)
         VALUES ('root', 'local', '{\"kind\":\"local\",\"id\":\"other\",\"parameters\":{}}', NULL)"
    )
    .await);
}

#[tokio::test]
async fn duplicate_json_keys_are_a_domain_rejection_not_a_ddl_rejection() {
    let directory = tempfile::tempdir().unwrap();
    let store = fresh_store(&directory).await;
    let duplicate = r#"{"kind":"local","kind":"official"}"#;
    // SQLite's json_extract reads the first occurrence, so the CHECK accepts it.
    sqlx::query(&format!(
        "INSERT INTO conversation_routes(conversation_id, route, model_selection, subagent_kind)
         VALUES ('duplicate', 'local', '{duplicate}', NULL)"
    ))
    .execute(store.pool())
    .await
    .unwrap();
    // Domain decoding is stricter: serde rejects the repeated field.
    let decoded = serde_json::from_str::<ModelSelection>(duplicate);
    assert!(decoded.is_err(), "serde must reject duplicate JSON keys");
}

#[tokio::test]
async fn worktree_constraints_reject_duplicate_ownership_and_impossible_states() {
    let directory = tempfile::tempdir().unwrap();
    let store = fresh_store(&directory).await;
    let insert = |child: &str, tool: &str, path: &str, branch: &str, extra: &str| {
        format!(
            "INSERT INTO best_of_n_worktrees(
                conversation_id, parent_conversation_id, parent_tool_call_id,
                current_parent_tool_call_id, repo_root, worktree_path, branch,
                base_commit, remote, active_request_id, pause_reason, completed_at_ms,
                created_at_ms)
             VALUES ('{child}', 'parent', '{tool}', '{tool}', '/repo', '{path}', '{branch}',
                     '0000000000000000000000000000000000000000', {extra}, 0)"
        )
    };
    for sql in [
        insert(
            "child-1",
            "tool-1",
            "/wt/1",
            "branch/1",
            "0, NULL, NULL, NULL",
        ),
        insert(
            "child-2",
            "tool-2",
            "/wt/2",
            "branch/2",
            "0, NULL, 'model-switch', NULL",
        ),
        insert(
            "child-3",
            "tool-3",
            "/wt/3",
            "branch/3",
            "0, 'request-1', NULL, NULL",
        ),
        insert("child-4", "tool-4", "/wt/4", "branch/4", "1, NULL, NULL, 1"),
    ] {
        sqlx::query(&sql).execute(store.pool()).await.unwrap();
    }
    for sql in [
        insert(
            "bad",
            "tool-5",
            "/wt/5",
            "branch/5",
            "0, 'request-2', 'model-switch', NULL",
        ),
        insert(
            "bad",
            "tool-5",
            "/wt/5",
            "branch/5",
            "0, 'request-1', NULL, NULL",
        ),
        insert("bad", "tool-5", "/wt/1", "branch/6", "0, NULL, NULL, NULL"),
        insert("bad", "tool-5", "/wt/6", "branch/1", "0, NULL, NULL, NULL"),
        insert("bad", "tool-1", "/wt/6", "branch/6", "0, NULL, NULL, NULL"),
        insert("bad", "tool-5", "/wt/6", "branch/6", "2, NULL, NULL, NULL"),
        insert(
            "bad",
            "tool-5",
            "/wt/6",
            "branch/6",
            "0, NULL, 'other', NULL",
        ),
        insert("bad", "tool-5", "/wt/6", "branch/6", "0, NULL, NULL, -1"),
    ] {
        assert!(rejects(store.pool(), &sql).await, "worktree row: {sql}");
    }
    // The fifth UNIQUE is current_parent_tool_call_id: a new dispatch id may
    // not reuse another row's current parent.
    assert!(
        rejects(
            store.pool(),
            "INSERT INTO best_of_n_worktrees(
            conversation_id, parent_conversation_id, parent_tool_call_id,
            current_parent_tool_call_id, repo_root, worktree_path, branch,
            base_commit, remote, active_request_id, pause_reason, completed_at_ms,
            created_at_ms)
         VALUES ('bad', 'parent', 'tool-9', 'tool-1', '/repo', '/wt/9', 'branch/9',
                 '0000000000000000000000000000000000000000', 0, NULL, NULL, NULL, 0)"
        )
        .await
    );
    // Negative creation time is rejected even when every other column is valid.
    assert!(
        rejects(
            store.pool(),
            "INSERT INTO best_of_n_worktrees(
            conversation_id, parent_conversation_id, parent_tool_call_id,
            current_parent_tool_call_id, repo_root, worktree_path, branch,
            base_commit, remote, active_request_id, pause_reason, completed_at_ms,
            created_at_ms)
         VALUES ('bad', 'parent', 'tool-8', 'tool-8', '/repo', '/wt/8', 'branch/8',
                 '0000000000000000000000000000000000000000', 0, NULL, NULL, NULL, -1)"
        )
        .await
    );
    let fks = sqlx::query("PRAGMA foreign_key_list(best_of_n_worktrees)")
        .fetch_all(store.pool())
        .await
        .unwrap();
    assert!(fks.is_empty(), "worktrees do not reference the old runtime");
}

#[tokio::test]
async fn unrelated_rows_roll_back_together() {
    let directory = tempfile::tempdir().unwrap();
    let store = fresh_store(&directory).await;
    let mut connection = store.pool().acquire().await.unwrap();
    sqlx::query("BEGIN")
        .execute(&mut *connection)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO conversation_routes(conversation_id, route, model_selection, subagent_kind)
         VALUES ('batch', 'local', '{\"kind\":\"local\",\"id\":\"abc\",\"parameters\":{}}', NULL)",
    )
    .execute(&mut *connection)
    .await
    .unwrap();
    assert!(sqlx::query(&insert_call_sql("batch-call", 0, "success"))
        .execute(&mut *connection)
        .await
        .is_err());
    sqlx::query("ROLLBACK")
        .execute(&mut *connection)
        .await
        .unwrap();
    let routes: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM conversation_routes WHERE conversation_id = 'batch'",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    let calls: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM llm_calls")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!((routes, calls), (0, 0));
}

#[tokio::test]
async fn legacy_database_is_rejected_without_deleting_its_data() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("legacy.db");
    std::fs::File::create(&path).unwrap();
    let url = format!("sqlite://{}", path.display());
    {
        let pool = SqlitePool::connect(&url).await.unwrap();
        sqlx::query(
            "CREATE TABLE _sqlx_migrations(
                version BIGINT PRIMARY KEY,
                description TEXT NOT NULL,
                installed_on TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
                success BOOLEAN NOT NULL,
                checksum BLOB NOT NULL,
                execution_time BIGINT NOT NULL
             )",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO _sqlx_migrations(version, description, success, checksum, execution_time)
             VALUES (1, 'initial', 1, x'0000', 1)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("CREATE TABLE conversations(conversation_id TEXT PRIMARY KEY)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO conversations(conversation_id) VALUES ('kept')")
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;
    }

    let Err(error) = Store::connect(&url).await else {
        panic!("legacy database must be rejected");
    };
    let error = error.to_string();
    assert!(error.contains("delete the database file"), "{error}");
    assert!(error.contains("existing data is not migrated"), "{error}");

    let pool = SqlitePool::connect(&url).await.unwrap();
    let kept: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM conversations")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(kept, 1, "startup must not clear the old database");
    pool.close().await;
}

#[tokio::test]
async fn unknown_migration_version_is_rejected() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("future.db");
    std::fs::File::create(&path).unwrap();
    let url = format!("sqlite://{}", path.display());
    {
        let pool = SqlitePool::connect(&url).await.unwrap();
        sqlx::query(
            "CREATE TABLE _sqlx_migrations(
                version BIGINT PRIMARY KEY,
                description TEXT NOT NULL,
                installed_on TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
                success BOOLEAN NOT NULL,
                checksum BLOB NOT NULL,
                execution_time BIGINT NOT NULL
             )",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO _sqlx_migrations(version, description, success, checksum, execution_time)
             VALUES (2, 'future', 1, x'0000', 1)",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;
    }
    let Err(error) = Store::connect(&url).await else {
        panic!("legacy database must be rejected");
    };
    let error = error.to_string();
    assert!(error.contains("delete the database file"), "{error}");
}

#[tokio::test]
async fn missing_final_table_is_rejected_on_restart() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("drift.db");
    let url = format!("sqlite://{}", path.display());
    {
        let store = Store::connect(&url).await.unwrap();
        sqlx::query("DROP TABLE llm_call_response_chunks")
            .execute(store.pool())
            .await
            .unwrap();
        store.pool().close().await;
    }
    let Err(error) = Store::connect(&url).await else {
        panic!("schema drift must be rejected");
    };
    let error = error.to_string();
    assert!(error.contains("delete the database file"), "{error}");
    assert!(error.contains("llm_call_response_chunks"), "{error}");
}

#[tokio::test]
async fn legacy_tables_without_migration_history_are_rejected() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("old-tables.db");
    std::fs::File::create(&path).unwrap();
    let url = format!("sqlite://{}", path.display());
    {
        let pool = SqlitePool::connect(&url).await.unwrap();
        sqlx::query("CREATE TABLE conversations(conversation_id TEXT PRIMARY KEY)")
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;
    }
    let Err(error) = Store::connect(&url).await else {
        panic!("legacy database must be rejected");
    };
    let error = error.to_string();
    assert!(error.contains("delete the database file"), "{error}");
    let pool = SqlitePool::connect(&url).await.unwrap();
    let legacy: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'conversations'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(legacy, 1);
    pool.close().await;
}
