//! Persists model and provider configuration through caller-locked SQL helpers.
use sqlx::{Row, Sqlite, Transaction};
use tokio::sync::MutexGuard;

use crate::{
    model::{ModelConfig, ModelConfigInput},
    Error, Result,
};

use super::Store;

const MODEL_COLUMNS: &str = r#"
    model_hash, sort_order, display_name, group_name, base_url, use_full_url, api_key, tooltip_data,
    model_id, fast_model_id, default_context, default_effort, effort_options_json, context_options_json,
    openai_endpoint, openai_extra_params_enabled, openai_extra_params_json,
    custom_headers_enabled, custom_headers_json, context_window_tokens, max_completion_tokens,
    supports_images, created_at_ms, updated_at_ms
"#;

impl Store {
    pub async fn models(&self) -> Result<Vec<ModelConfig>> {
        query_models(&self.pool).await
    }

    pub async fn model(&self, hash: &str) -> Result<Option<ModelConfig>> {
        query_model(&self.pool, hash).await
    }

    /// Shared store write lock. Model mutations acquire the plugin model gate
    /// before this lock and hold it through their single SQLite transaction.
    pub(crate) async fn lock_writes(&self) -> MutexGuard<'_, ()> {
        self.writes.lock().await
    }
}

/// Deletes one model row inside the caller's transaction. Deleting the selected
/// Commit model restores direct forwarding while preserving prompt preferences,
/// and historical Calls unlink in the same transaction. A missing row fails so
/// the caller rolls back every earlier write.
pub(crate) async fn delete_model_tx(
    transaction: &mut Transaction<'_, Sqlite>,
    hash: &str,
) -> Result<()> {
    clear_deleted_commit_model_tx(transaction, hash).await?;
    sqlx::query("UPDATE llm_calls SET model_hash = NULL WHERE model_hash = ?")
        .bind(hash)
        .execute(&mut **transaction)
        .await?;
    let result = sqlx::query("DELETE FROM model_configs WHERE model_hash = ?")
        .bind(hash)
        .execute(&mut **transaction)
        .await?;
    if result.rows_affected() != 1 {
        return Err(Error::ModelNotFound(format!("model {hash}")));
    }
    Ok(())
}

/// Applies contiguous sort order and one timestamp inside the caller's
/// transaction. Model identity, Commit settings, and Calls stay untouched.
pub(crate) async fn reorder_models_tx(
    transaction: &mut Transaction<'_, Sqlite>,
    model_hashes: &[String],
    now: i64,
) -> Result<()> {
    for (index, hash) in model_hashes.iter().enumerate() {
        let result = sqlx::query(
            "UPDATE model_configs SET sort_order = ?, updated_at_ms = ? WHERE model_hash = ?",
        )
        .bind(i64::try_from(index + 1).expect("model order fits in i64"))
        .bind(now)
        .bind(hash)
        .execute(&mut **transaction)
        .await?;
        if result.rows_affected() != 1 {
            return Err(Error::ModelNotFound(format!("model {hash}")));
        }
    }
    Ok(())
}

async fn query_models(
    executor: impl sqlx::Executor<'_, Database = Sqlite>,
) -> Result<Vec<ModelConfig>> {
    let query =
        format!("SELECT {MODEL_COLUMNS} FROM model_configs ORDER BY sort_order, display_name");
    sqlx::query(&query)
        .fetch_all(executor)
        .await?
        .into_iter()
        .map(model_from_row)
        .collect()
}

async fn query_model(
    executor: impl sqlx::Executor<'_, Database = Sqlite>,
    hash: &str,
) -> Result<Option<ModelConfig>> {
    let query = format!("SELECT {MODEL_COLUMNS} FROM model_configs WHERE model_hash = ?");
    sqlx::query(&query)
        .bind(hash)
        .fetch_optional(executor)
        .await?
        .map(model_from_row)
        .transpose()
}

pub(crate) async fn load_models_tx(
    transaction: &mut Transaction<'_, Sqlite>,
) -> Result<Vec<ModelConfig>> {
    query_models(&mut **transaction).await
}

pub(crate) async fn load_model_tx(
    transaction: &mut Transaction<'_, Sqlite>,
    hash: &str,
) -> Result<Option<ModelConfig>> {
    query_model(&mut **transaction, hash).await
}

/// Restore the existing direct selection without discarding prompt preferences.
/// This uses the deletion transaction; a later unlink/delete failure restores it.
async fn clear_deleted_commit_model_tx(
    transaction: &mut Transaction<'_, Sqlite>,
    hash: &str,
) -> Result<()> {
    let value: Option<String> = sqlx::query_scalar(
        "SELECT value_json FROM service_settings WHERE setting_key = 'commit_settings'",
    )
    .fetch_optional(&mut **transaction)
    .await?;
    let Some(value) = value else {
        return Ok(());
    };
    let mut settings: super::CommitSettings = serde_json::from_str(&value).map_err(|error| {
        Error::Config(format!(
            "invalid commit_settings: {error}; model deletion was not applied and Commit settings were not reset"
        ))
    })?;
    if settings.mode != super::CommitMode::Custom || settings.model_id != hash {
        return Ok(());
    }
    settings.mode = super::CommitMode::Direct;
    settings.model_id.clear();
    settings.parameters = Default::default();
    sqlx::query("UPDATE service_settings SET value_json = ? WHERE setting_key = 'commit_settings'")
        .bind(serde_json::to_string(&settings)?)
        .execute(&mut **transaction)
        .await?;
    Ok(())
}

/// Updates one row inside the caller's transaction. Identity changes rewrite a
/// matching custom Commit selection and unlink historical Calls in that same
/// transaction.
pub(crate) async fn update_model_tx(
    transaction: &mut Transaction<'_, Sqlite>,
    current_hash: &str,
    next_hash: &str,
    input: &ModelConfigInput,
    now: i64,
) -> Result<()> {
    if next_hash != current_hash {
        Store::replace_commit_model_tx(transaction, current_hash, Some(next_hash)).await?;
        sqlx::query("UPDATE llm_calls SET model_hash = NULL WHERE model_hash = ?")
            .bind(current_hash)
            .execute(&mut **transaction)
            .await?;
    }
    let result = sqlx::query(
        r#"UPDATE model_configs SET
            model_hash = ?, sort_order = ?, display_name = ?, group_name = ?, base_url = ?,
            use_full_url = ?, api_key = ?, tooltip_data = ?, model_id = ?, fast_model_id = ?,
            default_context = ?, default_effort = ?, effort_options_json = ?, context_options_json = ?,
            openai_endpoint = ?, openai_extra_params_enabled = ?, openai_extra_params_json = ?,
            custom_headers_enabled = ?, custom_headers_json = ?, context_window_tokens = ?,
            max_completion_tokens = ?, supports_images = ?, updated_at_ms = ?
        WHERE model_hash = ?"#,
    )
    .bind(next_hash)
    .bind(input.sort_order)
    .bind(&input.display_name)
    .bind(&input.group_name)
    .bind(&input.base_url)
    .bind(input.use_full_url)
    .bind(&input.api_key)
    .bind(&input.tooltip_data)
    .bind(&input.model_id)
    .bind(&input.fast_model_id)
    .bind(&input.default_context)
    .bind(&input.default_effort)
    .bind(serde_json::to_string(&input.effort_options)?)
    .bind(serde_json::to_string(&input.context_options)?)
    .bind(&input.openai_endpoint)
    .bind(input.openai_extra_params_enabled)
    .bind(serde_json::to_string(&input.openai_extra_params)?)
    .bind(input.custom_headers_enabled)
    .bind(serde_json::to_string(&input.custom_headers)?)
    .bind(input.context_window_tokens.map(to_i64).transpose()?)
    .bind(input.max_completion_tokens.map(to_i64).transpose()?)
    .bind(input.supports_images)
    .bind(now)
    .bind(current_hash)
    .execute(&mut **transaction)
    .await?;
    if result.rows_affected() != 1 {
        return Err(Error::ModelNotFound(format!("model {current_hash}")));
    }
    Ok(())
}

pub(crate) async fn insert_model_tx(
    transaction: &mut Transaction<'_, Sqlite>,
    hash: &str,
    input: &ModelConfigInput,
    now: i64,
) -> Result<()> {
    sqlx::query(
        r#"INSERT INTO model_configs(
            model_hash, sort_order, display_name, group_name, base_url, use_full_url, api_key, tooltip_data,
            model_id, fast_model_id, default_context, default_effort, effort_options_json, context_options_json,
            openai_endpoint, openai_extra_params_enabled, openai_extra_params_json,
            custom_headers_enabled, custom_headers_json, context_window_tokens, max_completion_tokens,
            supports_images, created_at_ms, updated_at_ms
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"#,
    )
    .bind(hash)
    .bind(input.sort_order)
    .bind(&input.display_name)
    .bind(&input.group_name)
    .bind(&input.base_url)
    .bind(input.use_full_url)
    .bind(&input.api_key)
    .bind(&input.tooltip_data)
    .bind(&input.model_id)
    .bind(&input.fast_model_id)
    .bind(&input.default_context)
    .bind(&input.default_effort)
    .bind(serde_json::to_string(&input.effort_options)?)
    .bind(serde_json::to_string(&input.context_options)?)
    .bind(&input.openai_endpoint)
    .bind(input.openai_extra_params_enabled)
    .bind(serde_json::to_string(&input.openai_extra_params)?)
    .bind(input.custom_headers_enabled)
    .bind(serde_json::to_string(&input.custom_headers)?)
    .bind(input.context_window_tokens.map(to_i64).transpose()?)
    .bind(input.max_completion_tokens.map(to_i64).transpose()?)
    .bind(input.supports_images)
    .bind(now)
    .bind(now)
    .execute(&mut **transaction)
    .await?;
    Ok(())
}

fn model_from_row(row: sqlx::sqlite::SqliteRow) -> Result<ModelConfig> {
    Ok(ModelConfig {
        model_hash: row.try_get("model_hash")?,
        sort_order: row.try_get("sort_order")?,
        display_name: row.try_get("display_name")?,
        group_name: row.try_get("group_name")?,
        base_url: row.try_get("base_url")?,
        use_full_url: row.try_get("use_full_url")?,
        api_key: row.try_get("api_key")?,
        tooltip_data: row.try_get("tooltip_data")?,
        model_id: row.try_get("model_id")?,
        fast_model_id: row.try_get("fast_model_id")?,
        default_context: row.try_get::<Option<String>, _>("default_context")?,
        default_effort: row.try_get::<Option<String>, _>("default_effort")?,
        effort_options: serde_json::from_str(
            row.try_get::<String, _>("effort_options_json")?.as_str(),
        )?,
        context_options: serde_json::from_str(
            row.try_get::<String, _>("context_options_json")?.as_str(),
        )?,
        openai_endpoint: row.try_get("openai_endpoint")?,
        openai_extra_params_enabled: row.try_get("openai_extra_params_enabled")?,
        openai_extra_params: serde_json::from_str(
            row.try_get::<String, _>("openai_extra_params_json")?
                .as_str(),
        )?,
        custom_headers_enabled: row.try_get("custom_headers_enabled")?,
        custom_headers: serde_json::from_str(
            row.try_get::<String, _>("custom_headers_json")?.as_str(),
        )?,
        context_window_tokens: optional_u64(&row, "context_window_tokens")?,
        max_completion_tokens: optional_u64(&row, "max_completion_tokens")?,
        supports_images: row.try_get("supports_images")?,
        created_at_ms: row.try_get("created_at_ms")?,
        updated_at_ms: row.try_get("updated_at_ms")?,
    })
}

fn optional_u64(row: &sqlx::sqlite::SqliteRow, column: &str) -> Result<Option<u64>> {
    row.try_get::<Option<i64>, _>(column)?
        .map(|value| {
            u64::try_from(value).map_err(|_| Error::Config(format!("{column} cannot be negative")))
        })
        .transpose()
}

fn to_i64(value: u64) -> Result<i64> {
    i64::try_from(value).map_err(|_| Error::Config("token value is too large".into()))
}

#[cfg(test)]
#[path = "../tests/unit/store/models.rs"]
mod tests;
