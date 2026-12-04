//! Persists model and provider configuration.
use std::{collections::HashSet, str::FromStr};

use sqlx::{Row, Sqlite, Transaction};

use crate::{
    model::{
        normalize_model_input, provider_host, ModelConfig, ModelConfigInput, ModelDirectory,
        ModelType,
    },
    Error, Result,
};

use super::{now_ms, Store};

const MODEL_COLUMNS: &str = r#"
    model_hash, sort_order, display_name, group_name, model_type, base_url, use_full_url, api_key, tooltip_data,
    model_id, fast_model_id, default_context, default_effort, effort_options_json, context_options_json, openai_endpoint, openai_extra_params_enabled,
    openai_extra_params_json, custom_headers_enabled, custom_headers_json,
    anthropic_extra_params_enabled, anthropic_extra_params_json, context_window_tokens,
    max_completion_tokens, anthropic_max_tokens,
    thinking_budget_tokens, supports_images, created_at_ms, updated_at_ms
"#;

impl Store {
    pub async fn models(&self) -> Result<Vec<ModelConfig>> {
        let query =
            format!("SELECT {MODEL_COLUMNS} FROM model_configs ORDER BY sort_order, display_name");
        sqlx::query(&query)
            .fetch_all(&self.pool)
            .await?
            .into_iter()
            .map(model_from_row)
            .collect()
    }

    pub async fn model(&self, hash: &str) -> Result<Option<ModelConfig>> {
        let query = format!("SELECT {MODEL_COLUMNS} FROM model_configs WHERE model_hash = ?");
        sqlx::query(&query)
            .bind(hash)
            .fetch_optional(&self.pool)
            .await?
            .map(model_from_row)
            .transpose()
    }

    pub async fn create_model(&self, input: &ModelConfigInput) -> Result<ModelConfig> {
        let mut models = self.create_models(std::slice::from_ref(input)).await?;
        Ok(models.remove(0))
    }

    pub async fn create_models(&self, inputs: &[ModelConfigInput]) -> Result<Vec<ModelConfig>> {
        self.create_models_checked(inputs, &[]).await
    }

    pub(crate) async fn create_models_checked(
        &self,
        inputs: &[ModelConfigInput],
        plugins: &[crate::plugin::PluginModelDescriptor],
    ) -> Result<Vec<ModelConfig>> {
        if inputs.is_empty() {
            return Err(Error::Config("at least one model is required".into()));
        }
        let mut normalized = Vec::with_capacity(inputs.len());
        let mut hashes = HashSet::with_capacity(inputs.len());
        for input in inputs {
            let input = normalize_model_input(input)?;
            let hash = if input.model_id.is_empty() {
                let mut identity = input.clone();
                identity.model_id = uuid::Uuid::new_v4().to_string();
                ModelDirectory::model_hash(&identity)?
            } else {
                ModelDirectory::model_hash(&input)?
            };
            if !hashes.insert(hash.clone()) {
                return Err(Error::Config("model configurations must be unique".into()));
            }
            normalized.push((hash, input));
        }
        let now = now_ms();
        let _write = self.writes.lock().await;
        let existing = self.models().await?;
        let directory = crate::model::ModelDirectory::new(&existing, plugins)?;
        for (hash, _) in &normalized {
            if directory.contains(hash) {
                return Err(Error::Config(format!(
                    "model ID conflict: '{hash}' is already configured"
                )));
            }
        }
        let mut transaction = self.pool.begin().await?;
        for (hash, input) in &normalized {
            let input = inherit_group_name(input, &existing);
            insert_model(&mut transaction, hash, &input, now).await?;
        }
        transaction.commit().await?;

        let mut saved = Vec::with_capacity(normalized.len());
        for (hash, _) in normalized {
            saved.push(self.model(&hash).await?.expect("inserted model must exist"));
        }
        Ok(saved)
    }

    pub async fn update_model(
        &self,
        current_hash: &str,
        input: &ModelConfigInput,
    ) -> Result<ModelConfig> {
        self.update_model_checked(current_hash, input, &[]).await
    }

    pub(crate) async fn update_model_checked(
        &self,
        current_hash: &str,
        input: &ModelConfigInput,
        plugins: &[crate::plugin::PluginModelDescriptor],
    ) -> Result<ModelConfig> {
        let _write = self.writes.lock().await;
        let current = self
            .model(current_hash)
            .await?
            .ok_or_else(|| Error::RunNotFound(format!("model {current_hash}")))?;
        let input = normalize_model_input(input)?;
        let next_hash = next_model_hash(&input, &current)?;
        let now = now_ms();
        let others: Vec<_> = self
            .models()
            .await?
            .into_iter()
            .filter(|model| model.model_hash != current_hash)
            .collect();
        let directory = crate::model::ModelDirectory::new(&others, plugins)?;
        if directory.contains(&next_hash) {
            return Err(Error::Config(format!(
                "model ID conflict: '{next_hash}' is already configured"
            )));
        }
        let mut transaction = self.pool.begin().await?;
        update_model_row(&mut transaction, current_hash, &next_hash, &input, now).await?;
        transaction.commit().await?;
        Ok(self
            .model(&next_hash)
            .await?
            .expect("updated model must exist"))
    }

    /// 分组设置整批更新:每条编辑只携带用户修改的字段,存储层在写入锁内读取
    /// 当前配置、合并、归一并统一校验,全部条目在单个事务中生效;任一条目
    /// 失败即整体回滚。占位符密钥视为「未修改」,从现有配置回填。
    pub(crate) async fn update_models_group(
        &self,
        edits: &[crate::model::ModelGroupEdit],
        plugins: &[crate::plugin::PluginModelDescriptor],
    ) -> Result<Vec<ModelConfig>> {
        if edits.is_empty() {
            return Err(Error::Config("at least one model edit is required".into()));
        }
        let _write = self.writes.lock().await;
        let mut transaction = self.pool.begin().await?;
        let query =
            format!("SELECT {MODEL_COLUMNS} FROM model_configs ORDER BY sort_order, display_name");
        let all = sqlx::query(&query)
            .fetch_all(&mut *transaction)
            .await?
            .into_iter()
            .map(model_from_row)
            .collect::<Result<Vec<_>>>()?;
        let mut updates: Vec<(String, String, ModelConfigInput)> = Vec::with_capacity(edits.len());
        let mut batch_hashes = HashSet::with_capacity(edits.len());
        for edit in edits {
            let current = all
                .iter()
                .find(|model| model.model_hash == edit.model_hash)
                .ok_or_else(|| Error::RunNotFound(format!("model {}", edit.model_hash)))?;
            let mut input = current.clone().into_input();
            if let Some(group_name) = &edit.group_name {
                input.group_name = Some(group_name.clone());
            }
            if let Some(base_url) = &edit.base_url {
                input.base_url = base_url.clone();
            }
            if let Some(api_key) = &edit.api_key {
                if api_key != crate::model::REDACTED_SECRET {
                    input.api_key = api_key.clone();
                }
            }
            let input = normalize_model_input(&input)?;
            let next_hash = next_model_hash(&input, current)?;
            if !batch_hashes.insert(next_hash.clone()) {
                return Err(Error::Config(format!(
                    "model ID conflict: '{next_hash}' is already configured"
                )));
            }
            updates.push((current.model_hash.clone(), next_hash, input));
        }
        // 目录包含全量现配置:批内条目的新身份若与他人现有身份冲突,整批失败。
        let directory = crate::model::ModelDirectory::new(&all, plugins)?;
        for (current_hash, next_hash, _) in &updates {
            if next_hash != current_hash && directory.contains(next_hash) {
                return Err(Error::Config(format!(
                    "model ID conflict: '{next_hash}' is already configured"
                )));
            }
        }
        let now = now_ms();
        for (current_hash, next_hash, input) in &updates {
            update_model_row(&mut transaction, current_hash, next_hash, input, now).await?;
        }
        transaction.commit().await?;
        self.models().await
    }

    /// Deleting the selected Commit model restores Cursor's default direct
    /// forwarding. Callers must disclose this destination change before deletion.
    /// Selection, historical call references and model removal commit atomically.
    pub async fn delete_model(&self, hash: &str) -> Result<()> {
        let _write = self.writes.lock().await;
        let mut transaction = self.pool.begin().await?;
        clear_deleted_commit_model_tx(&mut transaction, hash).await?;
        sqlx::query("UPDATE llm_calls SET model_hash = NULL WHERE model_hash = ?")
            .bind(hash)
            .execute(&mut *transaction)
            .await?;
        let result = sqlx::query("DELETE FROM model_configs WHERE model_hash = ?")
            .bind(hash)
            .execute(&mut *transaction)
            .await?;
        if result.rows_affected() != 1 {
            return Err(Error::RunNotFound(format!("model {hash}")));
        }
        transaction.commit().await?;
        Ok(())
    }

    pub async fn reorder_models(&self, model_hashes: &[String]) -> Result<Vec<ModelConfig>> {
        let _write = self.writes.lock().await;
        let current = self.models().await?;
        let current_hashes = current
            .iter()
            .map(|model| model.model_hash.as_str())
            .collect::<HashSet<_>>();
        let requested_hashes = model_hashes
            .iter()
            .map(String::as_str)
            .collect::<HashSet<_>>();
        if model_hashes.len() != current.len()
            || requested_hashes.len() != current.len()
            || requested_hashes != current_hashes
        {
            return Err(Error::Config(
                "model configuration changed; refresh and try sorting again".into(),
            ));
        }

        let now = now_ms();
        let mut transaction = self.pool.begin().await?;
        for (index, hash) in model_hashes.iter().enumerate() {
            sqlx::query(
                "UPDATE model_configs SET sort_order = ?, updated_at_ms = ? WHERE model_hash = ?",
            )
            .bind(i64::try_from(index + 1).expect("model order fits in i64"))
            .bind(now)
            .bind(hash)
            .execute(&mut *transaction)
            .await?;
        }
        transaction.commit().await?;
        self.models().await
    }
}

fn next_model_hash(input: &ModelConfigInput, current: &ModelConfig) -> Result<String> {
    if !input.model_id.is_empty() {
        return ModelDirectory::model_hash(input);
    }
    if current.model_id.is_empty() {
        return Ok(current.model_hash.clone());
    }
    let mut identity = input.clone();
    identity.model_id = uuid::Uuid::new_v4().to_string();
    ModelDirectory::model_hash(&identity)
}

/// New models join their provider group by request host: an omitted group name
/// defaults to the name already configured on that host. Explicit names win.
fn inherit_group_name(input: &ModelConfigInput, existing: &[ModelConfig]) -> ModelConfigInput {
    if input.group_name.is_some() {
        return input.clone();
    }
    let host = provider_host(&input.base_url);
    let group_name = existing
        .iter()
        .filter(|model| provider_host(&model.base_url) == host)
        .find_map(|model| model.group_name.clone());
    ModelConfigInput {
        group_name,
        ..input.clone()
    }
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

/// 单行更新;身份变化时在同一事务更新 Commit 选择并解除旧调用关联。
async fn update_model_row(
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
            model_hash = ?, sort_order = ?, display_name = ?, group_name = ?, model_type = ?, base_url = ?,
            use_full_url = ?, api_key = ?, tooltip_data = ?, model_id = ?, fast_model_id = ?, default_context = ?, default_effort = ?,
            effort_options_json = ?, context_options_json = ?, openai_endpoint = ?,
            openai_extra_params_enabled = ?, openai_extra_params_json = ?,
            custom_headers_enabled = ?, custom_headers_json = ?,
            anthropic_extra_params_enabled = ?, anthropic_extra_params_json = ?,
            context_window_tokens = ?, max_completion_tokens = ?, anthropic_max_tokens = ?,
            thinking_budget_tokens = ?, supports_images = ?, updated_at_ms = ?
        WHERE model_hash = ?"#,
    )
    .bind(next_hash)
    .bind(input.sort_order)
    .bind(&input.display_name)
    .bind(&input.group_name)
    .bind(input.model_type.as_str())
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
    .bind(input.anthropic_extra_params_enabled)
    .bind(serde_json::to_string(&input.anthropic_extra_params)?)
    .bind(input.context_window_tokens.map(to_i64).transpose()?)
    .bind(input.max_completion_tokens.map(to_i64).transpose()?)
    .bind(input.anthropic_max_tokens.map(to_i64).transpose()?)
    .bind(input.thinking_budget_tokens.map(to_i64).transpose()?)
    .bind(input.supports_images)
    .bind(now)
    .bind(current_hash)
    .execute(&mut **transaction)
    .await?;
    if result.rows_affected() != 1 {
        return Err(Error::RunNotFound(format!("model {current_hash}")));
    }
    Ok(())
}

async fn insert_model(
    transaction: &mut Transaction<'_, Sqlite>,
    hash: &str,
    input: &ModelConfigInput,
    now: i64,
) -> Result<()> {
    sqlx::query(
        r#"INSERT INTO model_configs(
            model_hash, sort_order, display_name, group_name, model_type, base_url, use_full_url, api_key, tooltip_data,
            model_id, fast_model_id, default_context, default_effort, effort_options_json, context_options_json, openai_endpoint, openai_extra_params_enabled,
            openai_extra_params_json, custom_headers_enabled, custom_headers_json,
            anthropic_extra_params_enabled, anthropic_extra_params_json, context_window_tokens,
            max_completion_tokens, anthropic_max_tokens,
            thinking_budget_tokens, supports_images, created_at_ms, updated_at_ms
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"#,
    )
        .bind(hash)
        .bind(input.sort_order)
        .bind(&input.display_name)
        .bind(&input.group_name)
        .bind(input.model_type.as_str())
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
        .bind(input.anthropic_extra_params_enabled)
        .bind(serde_json::to_string(&input.anthropic_extra_params)?)
        .bind(input.context_window_tokens.map(to_i64).transpose()?)
        .bind(input.max_completion_tokens.map(to_i64).transpose()?)
        .bind(input.anthropic_max_tokens.map(to_i64).transpose()?)
        .bind(input.thinking_budget_tokens.map(to_i64).transpose()?)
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
        model_type: ModelType::from_str(row.try_get("model_type")?)?,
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
        anthropic_extra_params_enabled: row.try_get("anthropic_extra_params_enabled")?,
        anthropic_extra_params: serde_json::from_str(
            row.try_get::<String, _>("anthropic_extra_params_json")?
                .as_str(),
        )?,
        context_window_tokens: optional_u64(&row, "context_window_tokens")?,
        max_completion_tokens: optional_u64(&row, "max_completion_tokens")?,
        anthropic_max_tokens: optional_u64(&row, "anthropic_max_tokens")?,
        thinking_budget_tokens: optional_u64(&row, "thinking_budget_tokens")?,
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
