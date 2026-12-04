use sqlx::Row;

use super::*;

const LOCAL_MARKER: &str = "cursorAuth/byokLocalAccount";
const LOCAL_MARKER_VALUE: &str = "local-mock";

async fn seed_state(path: &Path, values: &[(&str, &[u8])]) {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await.unwrap();
    }
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true);
    let mut connection = SqliteConnection::connect_with(&options).await.unwrap();
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS ItemTable (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB)",
    )
    .execute(&mut connection)
    .await
    .unwrap();
    for (key, value) in values {
        sqlx::query("INSERT OR REPLACE INTO ItemTable(key, value) VALUES(?, ?)")
            .bind(*key)
            .bind(*value)
            .execute(&mut connection)
            .await
            .unwrap();
    }
}

async fn read_state(path: &Path) -> std::collections::HashMap<String, Vec<u8>> {
    let options = sqlx::sqlite::SqliteConnectOptions::new().filename(path);
    let mut connection = SqliteConnection::connect_with(&options).await.unwrap();
    sqlx::query("SELECT key, value FROM ItemTable")
        .fetch_all(&mut connection)
        .await
        .unwrap()
        .into_iter()
        .map(|row| (row.get::<String, _>("key"), row.get::<Vec<u8>, _>("value")))
        .collect()
}

fn text<'a>(values: &'a std::collections::HashMap<String, Vec<u8>>, key: &str) -> Option<&'a str> {
    values
        .get(key)
        .map(|value| std::str::from_utf8(value).unwrap())
}

#[test]
fn only_the_injected_token_is_a_local_token() {
    let token = local_token().unwrap();
    assert!(is_local_cursor_token(&token));
    assert!(!is_local_cursor_token("real-account-token"));
    assert!(!is_local_cursor_token(""));
}

#[tokio::test]
async fn reinjection_repairs_local_identity_without_replacing_real_identity() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.vscdb");
    ensure_local_account_at(&path).await.unwrap();
    let options = sqlx::sqlite::SqliteConnectOptions::new().filename(&path);
    let mut connection = SqliteConnection::connect_with(&options).await.unwrap();
    sqlx::query("DELETE FROM ItemTable WHERE key = 'cursorAuth/stripeMembershipAuthId'")
        .execute(&mut connection)
        .await
        .unwrap();
    ensure_local_account_at(&path).await.unwrap();
    let id: String = sqlx::query_scalar(
        "SELECT CAST(value AS TEXT) FROM ItemTable WHERE key = 'cursorAuth/stripeMembershipAuthId'",
    )
    .fetch_one(&mut connection)
    .await
    .unwrap();
    assert_eq!(id, SUBJECT);
    for (key, value) in [
        ("cursorAuth/accessToken", "real-token"),
        ("cursorAuth/cachedEmail", "real@example.com"),
        ("cursorAuth/stripeMembershipAuthId", "real-user"),
    ] {
        sqlx::query("UPDATE ItemTable SET value = ? WHERE key = ?")
            .bind(value)
            .bind(key)
            .execute(&mut connection)
            .await
            .unwrap();
    }
    ensure_local_account_at(&path).await.unwrap();
    for (key, expected) in [
        ("cursorAuth/accessToken", "real-token"),
        ("cursorAuth/cachedEmail", "real@example.com"),
        ("cursorAuth/stripeMembershipAuthId", "real-user"),
    ] {
        let value: String =
            sqlx::query_scalar("SELECT CAST(value AS TEXT) FROM ItemTable WHERE key = ?")
                .bind(key)
                .fetch_one(&mut connection)
                .await
                .unwrap();
        assert_eq!(value, expected);
    }
}

#[tokio::test]
async fn injects_the_local_account_only_when_missing() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.vscdb");

    ensure_local_account_at(&path).await.unwrap();

    let options = sqlx::sqlite::SqliteConnectOptions::new().filename(&path);
    let mut connection = SqliteConnection::connect_with(&options).await.unwrap();
    let values = sqlx::query("SELECT key, CAST(value AS TEXT) AS value FROM ItemTable")
        .fetch_all(&mut connection)
        .await
        .unwrap()
        .into_iter()
        .map(|row| (row.get::<String, _>("key"), row.get::<String, _>("value")))
        .collect::<std::collections::HashMap<_, _>>();
    let token = &values["cursorAuth/accessToken"];
    assert_eq!(values["cursorAuth/refreshToken"], *token);
    assert_eq!(values["cursorAuth/cachedEmail"], EMAIL);
    assert_eq!(values["cursorAuth/cachedSignUpType"], SIGN_UP_TYPE);
    assert_eq!(values["cursorAuth/stripeMembershipType"], "free");
    assert_eq!(values["cursorAuth/stripeSubscriptionStatus"], "none");
    let payload = token.split('.').nth(1).unwrap();
    let payload: serde_json::Value =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).unwrap()).unwrap();
    assert_eq!(payload["sub"], SUBJECT);
    assert_eq!(payload["email"], EMAIL);
    assert_eq!(payload["exp"], 4070908800_u64);

    sqlx::query("UPDATE ItemTable SET value = 'existing-token' WHERE key = ?")
        .bind("cursorAuth/accessToken")
        .execute(&mut connection)
        .await
        .unwrap();
    drop(connection);
    ensure_local_account_at(&path).await.unwrap();

    let options = sqlx::sqlite::SqliteConnectOptions::new().filename(&path);
    let mut connection = SqliteConnection::connect_with(&options).await.unwrap();
    let token: String =
        sqlx::query_scalar("SELECT CAST(value AS TEXT) FROM ItemTable WHERE key = ?")
            .bind("cursorAuth/accessToken")
            .fetch_one(&mut connection)
            .await
            .unwrap();
    assert_eq!(token, "existing-token");
}

#[tokio::test]
async fn never_rewrites_a_real_account_membership() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.vscdb");

    ensure_local_account_at(&path).await.unwrap();

    let options = sqlx::sqlite::SqliteConnectOptions::new().filename(&path);
    let mut connection = SqliteConnection::connect_with(&options).await.unwrap();
    for (key, value) in [
        ("cursorAuth/accessToken", "existing-token"),
        ("cursorAuth/cachedEmail", "real@example.com"),
        ("cursorAuth/stripeMembershipAuthId", "real-user"),
        ("cursorAuth/stripeMembershipType", "pro"),
        ("cursorAuth/stripeSubscriptionStatus", "active"),
    ] {
        sqlx::query("UPDATE ItemTable SET value = ? WHERE key = ?")
            .bind(value)
            .bind(key)
            .execute(&mut connection)
            .await
            .unwrap();
    }
    drop(connection);

    ensure_local_account_at(&path).await.unwrap();

    let mut connection = SqliteConnection::connect_with(&options).await.unwrap();
    let values = sqlx::query("SELECT key, CAST(value AS TEXT) AS value FROM ItemTable")
        .fetch_all(&mut connection)
        .await
        .unwrap()
        .into_iter()
        .map(|row| (row.get::<String, _>("key"), row.get::<String, _>("value")))
        .collect::<std::collections::HashMap<_, _>>();
    assert_eq!(values["cursorAuth/accessToken"], "existing-token");
    assert_eq!(values["cursorAuth/cachedEmail"], "real@example.com");
    assert_eq!(values["cursorAuth/stripeMembershipAuthId"], "real-user");
    assert_eq!(values["cursorAuth/stripeMembershipType"], "pro");
    assert_eq!(values["cursorAuth/stripeSubscriptionStatus"], "active");
}

#[tokio::test]
async fn missing_access_token_does_not_replace_the_real_account() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.vscdb");
    seed_state(
        &path,
        &[
            ("cursorAuth/refreshToken", b"real-refresh-token"),
            ("cursorAuth/cachedEmail", b"real@example.com"),
            ("cursorAuth/cachedSignUpType", b"Github"),
            ("cursorAuth/stripeMembershipAuthId", b"real-user"),
            ("cursorAuth/stripeMembershipType", b"pro"),
            ("cursorAuth/stripeSubscriptionStatus", b"active"),
        ],
    )
    .await;

    ensure_local_account_at(&path).await.unwrap();

    let values = read_state(&path).await;
    assert_eq!(
        text(&values, "cursorAuth/refreshToken"),
        Some("real-refresh-token")
    );
    assert_eq!(
        text(&values, "cursorAuth/cachedEmail"),
        Some("real@example.com")
    );
    assert_eq!(
        text(&values, "cursorAuth/stripeMembershipType"),
        Some("pro")
    );
    assert_eq!(
        text(&values, "cursorAuth/stripeSubscriptionStatus"),
        Some("active")
    );
    assert!(!values.contains_key("cursorAuth/accessToken"));
    assert!(!values.contains_key(LOCAL_MARKER));
}

#[tokio::test]
async fn empty_or_whitespace_access_token_does_not_replace_the_real_account() {
    for access_token in [b"".as_slice(), b"   ".as_slice()] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.vscdb");
        seed_state(
            &path,
            &[
                ("cursorAuth/accessToken", access_token),
                ("cursorAuth/refreshToken", b"real-refresh-token"),
                ("cursorAuth/cachedEmail", b"real@example.com"),
                ("cursorAuth/stripeMembershipType", b"pro"),
                ("cursorAuth/stripeSubscriptionStatus", b"active"),
            ],
        )
        .await;

        ensure_local_account_at(&path).await.unwrap();

        let values = read_state(&path).await;
        assert_eq!(
            values["cursorAuth/accessToken"].as_slice(),
            access_token,
            "access token must be preserved"
        );
        assert_eq!(
            text(&values, "cursorAuth/refreshToken"),
            Some("real-refresh-token")
        );
        assert_eq!(
            text(&values, "cursorAuth/cachedEmail"),
            Some("real@example.com")
        );
        assert_eq!(
            text(&values, "cursorAuth/stripeMembershipType"),
            Some("pro")
        );
        assert!(!values.contains_key(LOCAL_MARKER));
    }
}

#[tokio::test]
async fn non_utf8_access_token_does_not_replace_the_real_account() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.vscdb");
    seed_state(
        &path,
        &[
            ("cursorAuth/accessToken", &[0xff, 0xfe, 0x00]),
            ("cursorAuth/refreshToken", b"real-refresh-token"),
            ("cursorAuth/cachedEmail", b"real@example.com"),
            ("cursorAuth/stripeMembershipType", b"pro"),
        ],
    )
    .await;

    ensure_local_account_at(&path).await.unwrap();

    let values = read_state(&path).await;
    assert_eq!(
        values["cursorAuth/accessToken"].as_slice(),
        &[0xff, 0xfe, 0x00]
    );
    assert_eq!(
        text(&values, "cursorAuth/refreshToken"),
        Some("real-refresh-token")
    );
    assert_eq!(
        text(&values, "cursorAuth/cachedEmail"),
        Some("real@example.com")
    );
    assert_eq!(
        text(&values, "cursorAuth/stripeMembershipType"),
        Some("pro")
    );
    assert!(!values.contains_key(LOCAL_MARKER));
}

#[tokio::test]
async fn opaque_access_token_is_preserved_as_user_state() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.vscdb");
    seed_state(
        &path,
        &[
            ("cursorAuth/accessToken", b"not-a-jwt"),
            ("cursorAuth/refreshToken", b"real-refresh-token"),
            ("cursorAuth/cachedEmail", b"real@example.com"),
            ("cursorAuth/stripeMembershipType", b"pro"),
        ],
    )
    .await;

    ensure_local_account_at(&path).await.unwrap();

    let values = read_state(&path).await;
    assert_eq!(text(&values, "cursorAuth/accessToken"), Some("not-a-jwt"));
    assert_eq!(
        text(&values, "cursorAuth/refreshToken"),
        Some("real-refresh-token")
    );
    assert_eq!(
        text(&values, "cursorAuth/stripeMembershipType"),
        Some("pro")
    );
    assert!(!values.contains_key(LOCAL_MARKER));
}

#[tokio::test]
async fn a_local_equal_membership_alone_is_not_proof_of_ownership() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.vscdb");
    seed_state(&path, &[("cursorAuth/stripeMembershipType", b"free")]).await;

    ensure_local_account_at(&path).await.unwrap();

    let values = read_state(&path).await;
    assert_eq!(
        text(&values, "cursorAuth/stripeMembershipType"),
        Some("free")
    );
    assert!(!values.contains_key("cursorAuth/accessToken"));
    assert!(!values.contains_key(LOCAL_MARKER));
}

#[tokio::test]
async fn text_stored_account_values_are_preserved() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.vscdb");
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(&path)
        .create_if_missing(true);
    let mut connection = SqliteConnection::connect_with(&options).await.unwrap();
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS ItemTable (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB)",
    )
    .execute(&mut connection)
    .await
    .unwrap();
    // Real Cursor databases may store these as TEXT, not BLOB.
    for (key, value) in [
        ("cursorAuth/refreshToken", "real-refresh-token"),
        ("cursorAuth/cachedEmail", "real@example.com"),
        ("cursorAuth/stripeMembershipType", "pro"),
    ] {
        sqlx::query("INSERT OR REPLACE INTO ItemTable(key, value) VALUES(?, ?)")
            .bind(key)
            .bind(value)
            .execute(&mut connection)
            .await
            .unwrap();
    }

    ensure_local_account_at(&path).await.unwrap();

    let values = read_state(&path).await;
    assert_eq!(
        text(&values, "cursorAuth/refreshToken"),
        Some("real-refresh-token")
    );
    assert_eq!(
        text(&values, "cursorAuth/cachedEmail"),
        Some("real@example.com")
    );
    assert_eq!(
        text(&values, "cursorAuth/stripeMembershipType"),
        Some("pro")
    );
    assert!(!values.contains_key("cursorAuth/accessToken"));
    assert!(!values.contains_key(LOCAL_MARKER));
}

#[tokio::test]
async fn a_single_foreign_key_is_preserved_rather_than_guessed_away() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.vscdb");
    seed_state(&path, &[("cursorAuth/stripeMembershipType", b"pro")]).await;

    ensure_local_account_at(&path).await.unwrap();

    let values = read_state(&path).await;
    assert_eq!(
        text(&values, "cursorAuth/stripeMembershipType"),
        Some("pro")
    );
    assert!(!values.contains_key("cursorAuth/accessToken"));
    assert!(!values.contains_key(LOCAL_MARKER));
}

#[tokio::test]
async fn the_local_marker_never_overrides_a_real_account() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.vscdb");
    // The client can keep our marker while the user signs in and writes a real
    // account. The marker alone must not authorize rewriting real membership.
    seed_state(
        &path,
        &[
            (LOCAL_MARKER, LOCAL_MARKER_VALUE.as_bytes()),
            ("cursorAuth/refreshToken", b"real-refresh-token"),
            ("cursorAuth/cachedEmail", b"real@example.com"),
            ("cursorAuth/stripeMembershipType", b"pro"),
        ],
    )
    .await;

    ensure_local_account_at(&path).await.unwrap();

    let values = read_state(&path).await;
    assert!(!values.contains_key("cursorAuth/accessToken"));
    assert_eq!(
        text(&values, "cursorAuth/refreshToken"),
        Some("real-refresh-token")
    );
    assert_eq!(
        text(&values, "cursorAuth/cachedEmail"),
        Some("real@example.com")
    );
    assert_eq!(
        text(&values, "cursorAuth/stripeMembershipType"),
        Some("pro")
    );
}

#[tokio::test]
async fn writes_an_explicit_local_marker_and_preserves_unrelated_state() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.vscdb");
    seed_state(&path, &[("workbench.example", b"keep-me")]).await;

    ensure_local_account_at(&path).await.unwrap();

    let values = read_state(&path).await;
    assert_eq!(text(&values, LOCAL_MARKER), Some(LOCAL_MARKER_VALUE));
    assert_eq!(text(&values, "workbench.example"), Some("keep-me"));
    assert_eq!(text(&values, "cursorAuth/cachedEmail"), Some(EMAIL));
}

#[tokio::test]
async fn clearing_a_missing_cached_server_config_db_is_a_noop() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("missing/Cursor/state.vscdb");

    clear_cached_server_config_at(&path).await.unwrap();

    assert!(!path.exists());
    assert!(!path.parent().unwrap().exists());
}

#[tokio::test]
async fn takeover_deletes_synthetic_cached_server_config_values() {
    for http2_config in [2, 4] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.vscdb");
        let cached = format!(r#"{{"http2Config":{http2_config}}}"#);
        seed_state(
            &path,
            &[
                (CURSOR_SERVER_CONFIG_KEY, cached.as_bytes()),
                ("workbench.example", b"keep-me"),
            ],
        )
        .await;

        ensure_local_account_at(&path).await.unwrap();

        let values = read_state(&path).await;
        assert!(!values.contains_key(CURSOR_SERVER_CONFIG_KEY));
        assert_eq!(text(&values, "workbench.example"), Some("keep-me"));
        assert_eq!(text(&values, LOCAL_MARKER), Some(LOCAL_MARKER_VALUE));
    }

    // Cache cleanup is independent of account ownership: preserving a real
    // account must not preserve the daemon's stale transport decision.
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.vscdb");
    seed_state(
        &path,
        &[
            ("cursorAuth/refreshToken", b"real-refresh-token"),
            (CURSOR_SERVER_CONFIG_KEY, br#"{"http2Config":4}"#),
        ],
    )
    .await;
    ensure_local_account_at(&path).await.unwrap();
    let values = read_state(&path).await;
    assert!(!values.contains_key(CURSOR_SERVER_CONFIG_KEY));
    assert_eq!(
        text(&values, "cursorAuth/refreshToken"),
        Some("real-refresh-token")
    );
    assert!(!values.contains_key(LOCAL_MARKER));
}

#[tokio::test]
async fn repairs_a_local_account_written_before_the_marker_existed() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.vscdb");
    let token = local_token().unwrap();
    seed_state(
        &path,
        &[
            ("cursorAuth/accessToken", token.as_bytes()),
            ("cursorAuth/refreshToken", token.as_bytes()),
            ("cursorAuth/cachedEmail", EMAIL.as_bytes()),
        ],
    )
    .await;

    ensure_local_account_at(&path).await.unwrap();

    let values = read_state(&path).await;
    assert_eq!(text(&values, LOCAL_MARKER), Some(LOCAL_MARKER_VALUE));
    assert_eq!(
        text(&values, "cursorAuth/stripeMembershipType"),
        Some("free")
    );
    assert_eq!(
        text(&values, "cursorAuth/stripeSubscriptionStatus"),
        Some("none")
    );
}
