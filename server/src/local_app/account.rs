//! Integrates local Cursor account state.
use std::path::{Path, PathBuf};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde_json::json;
use sqlx::{Connection, SqliteConnection};

use crate::{Error, Result};

const EMAIL: &str = "cursor@ai.com";
const SIGN_UP_TYPE: &str = "Google";
const SUBJECT: &str = "cursor-local-user";
const MEMBERSHIP_TYPE: &str = "free";
const SUBSCRIPTION_STATUS: &str = "none";
const LOCAL_ACCOUNT_KEY: &str = "cursorAuth/byokLocalAccount";
const LOCAL_ACCOUNT_VALUE: &str = "local-mock";
const ACCESS_TOKEN_KEY: &str = "cursorAuth/accessToken";
const REFRESH_TOKEN_KEY: &str = "cursorAuth/refreshToken";
const CACHED_EMAIL_KEY: &str = "cursorAuth/cachedEmail";
const CACHED_SIGN_UP_TYPE_KEY: &str = "cursorAuth/cachedSignUpType";
const MEMBERSHIP_AUTH_ID_KEY: &str = "cursorAuth/stripeMembershipAuthId";
const MEMBERSHIP_TYPE_KEY: &str = "cursorAuth/stripeMembershipType";
const SUBSCRIPTION_STATUS_KEY: &str = "cursorAuth/stripeSubscriptionStatus";
const CURSOR_SERVER_CONFIG_KEY: &str = "cursorai/serverConfig";

pub(crate) fn state_db_path() -> Result<PathBuf> {
    let home = dirs::home_dir()
        .ok_or_else(|| Error::Config("cannot resolve user home directory".into()))?;
    match std::env::consts::OS {
        "macos" => {
            Ok(home.join("Library/Application Support/Cursor/User/globalStorage/state.vscdb"))
        }
        "windows" => Ok(std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData/Roaming"))
            .join("Cursor/User/globalStorage/state.vscdb")),
        "linux" => Ok(std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"))
            .join("Cursor/User/globalStorage/state.vscdb")),
        platform => Err(Error::Config(format!(
            "Cursor account injection is unsupported on {platform}"
        ))),
    }
}

pub(crate) async fn ensure_local_account_at(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true);
    let mut connection = SqliteConnection::connect_with(&options).await?;
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS ItemTable (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB)",
    )
    .execute(&mut connection)
    .await?;

    // Cursor is stopped during takeover. Drop the daemon's cached transport
    // decision so startup uses the managed host setting (disableHttp2=true)
    // instead of replaying a stale official HTTP/2 preference.
    sqlx::query("DELETE FROM ItemTable WHERE key = ?")
        .bind(CURSOR_SERVER_CONFIG_KEY)
        .execute(&mut connection)
        .await?;

    let token = local_token()?;
    let values = [
        (LOCAL_ACCOUNT_KEY, LOCAL_ACCOUNT_VALUE),
        (ACCESS_TOKEN_KEY, token.as_str()),
        (REFRESH_TOKEN_KEY, token.as_str()),
        (CACHED_EMAIL_KEY, EMAIL),
        (CACHED_SIGN_UP_TYPE_KEY, SIGN_UP_TYPE),
        (MEMBERSHIP_AUTH_ID_KEY, SUBJECT),
        (MEMBERSHIP_TYPE_KEY, MEMBERSHIP_TYPE),
        (SUBSCRIPTION_STATUS_KEY, SUBSCRIPTION_STATUS),
    ];

    // Hold the write lock while deciding, so a login or another injector cannot
    // land between the read and the write. Any value that is not ours is user
    // state (a real or partially cleared account) and must be preserved whole.
    // A local-equal value alone is not proof of ownership: the explicit marker
    // or the injected token must be present before rewriting the account.
    let mut transaction = connection.begin_with("BEGIN IMMEDIATE").await?;
    let mut has_account_state = false;
    let mut has_local_identity = false;
    for (key, local) in values {
        let stored: Option<Vec<u8>> =
            sqlx::query_scalar("SELECT value FROM ItemTable WHERE key = ?")
                .bind(key)
                .fetch_optional(&mut *transaction)
                .await?;
        let Some(stored) = stored else {
            continue;
        };
        let stored = stored.trim_ascii();
        if stored.is_empty() {
            continue;
        }
        if stored != local.as_bytes() {
            transaction.rollback().await?;
            tracing::info!(key, "preserved existing Cursor account state");
            return Ok(());
        }
        has_account_state = true;
        if key == LOCAL_ACCOUNT_KEY || key == ACCESS_TOKEN_KEY || key == REFRESH_TOKEN_KEY {
            has_local_identity = true;
        }
    }
    if has_account_state && !has_local_identity {
        transaction.rollback().await?;
        tracing::info!("preserved account state without a local identity marker");
        return Ok(());
    }

    for (key, value) in values {
        sqlx::query("INSERT OR REPLACE INTO ItemTable(key, value) VALUES(?, ?)")
            .bind(key)
            .bind(value)
            .execute(&mut *transaction)
            .await?;
    }
    transaction.commit().await?;
    tracing::info!(
        email = EMAIL,
        subject = SUBJECT,
        "injected local Cursor account"
    );
    Ok(())
}

pub(crate) async fn clear_cached_server_config_at(path: &Path) -> Result<()> {
    if !tokio::fs::try_exists(path).await? {
        return Ok(());
    }
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(false);
    let mut connection = SqliteConnection::connect_with(&options).await?;
    sqlx::query("DELETE FROM ItemTable WHERE key = ?")
        .bind(CURSOR_SERVER_CONFIG_KEY)
        .execute(&mut connection)
        .await?;
    Ok(())
}

pub(crate) fn is_local_cursor_token(token: &str) -> bool {
    local_token().is_ok_and(|local| local == token)
}

pub(super) fn local_token() -> Result<String> {
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256","typ":"JWT"}"#);
    let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&json!({
        "sub": SUBJECT,
        "email": EMAIL,
        "type": "session",
        "iss": "cursor-client",
        "scope": "openid profile email",
        "exp": 4070908800_u64
    }))?);
    Ok(format!("{header}.{payload}.{SUBJECT}"))
}
#[cfg(test)]
#[path = "../tests/unit/local_app/account.rs"]
mod tests;
