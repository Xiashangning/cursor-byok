//! Model configuration endpoints: CRUD, ordering, discovery, and connectivity tests.
use axum::{
    extract::{rejection::JsonRejection, Path, State},
    http::StatusCode,
    Json,
};
use serde::Deserialize;

use crate::{
    model::{ModelBatchUpdateItem, ModelConfig, ModelTargetInput},
    Result,
};

use super::{ControlService, DiscoveredModels, ModelConnectivityResult, ModelDiscoveryInput};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveModels {
    pub models: Vec<ModelTargetInput>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateModels {
    pub models: Vec<ModelBatchUpdateItem>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelOrder {
    pub model_hashes: Vec<String>,
}

pub async fn list(State(service): State<ControlService>) -> Result<Json<Vec<ModelConfig>>> {
    Ok(Json(redact(service.models().await?)))
}

pub async fn defaults() -> Json<crate::model_catalog::ModelEditorDefaults> {
    Json(crate::model_catalog::editor_defaults())
}

pub async fn create(
    State(service): State<ControlService>,
    payload: std::result::Result<Json<SaveModels>, JsonRejection>,
) -> Result<(StatusCode, Json<Vec<ModelConfig>>)> {
    let input = json_body(payload)?;
    let saved = service.catalog().create_models(&input.models).await?;
    Ok((StatusCode::CREATED, Json(redact(saved))))
}

pub async fn update_batch(
    State(service): State<ControlService>,
    payload: std::result::Result<Json<UpdateModels>, JsonRejection>,
) -> Result<Json<Vec<ModelConfig>>> {
    let input = json_body(payload)?;
    Ok(Json(redact(
        service.catalog().update_models(&input.models).await?,
    )))
}

pub async fn reorder(
    State(service): State<ControlService>,
    payload: std::result::Result<Json<ModelOrder>, JsonRejection>,
) -> Result<Json<Vec<ModelConfig>>> {
    let input = json_body(payload)?;
    Ok(Json(redact(
        service
            .catalog()
            .reorder_models(&input.model_hashes)
            .await?,
    )))
}

pub async fn remove(
    State(service): State<ControlService>,
    Path(model_hash): Path<String>,
) -> Result<StatusCode> {
    service.catalog().delete_model(&model_hash).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Atomic duplicate save: the source model is read and the target inserted in
/// one gated SQLite transaction. Preserve operations resolve from the source.
pub async fn duplicate(
    State(service): State<ControlService>,
    Path(model_hash): Path<String>,
    payload: std::result::Result<Json<ModelTargetInput>, JsonRejection>,
) -> Result<(StatusCode, Json<ModelConfig>)> {
    let input = json_body(payload)?;
    let model = service
        .catalog()
        .duplicate_model(&model_hash, &input)
        .await?
        .redact_secrets();
    Ok((StatusCode::CREATED, Json(model)))
}

pub async fn test(
    State(service): State<ControlService>,
    Path((model_hash, test_id)): Path<(String, String)>,
) -> Result<Json<ModelConnectivityResult>> {
    Ok(Json(service.test_model(&model_hash, &test_id).await?))
}

pub async fn cancel(
    State(service): State<ControlService>,
    Path((_model_hash, test_id)): Path<(String, String)>,
) -> Result<StatusCode> {
    service.cancel_model_test(&test_id);
    Ok(StatusCode::NO_CONTENT)
}

pub async fn discover(
    State(service): State<ControlService>,
    payload: std::result::Result<Json<ModelDiscoveryInput>, JsonRejection>,
) -> Result<Json<DiscoveredModels>> {
    let input = json_body(payload)?;
    Ok(Json(service.discover_models(&input).await?))
}

pub(super) fn json_body<T>(payload: std::result::Result<Json<T>, JsonRejection>) -> Result<T> {
    payload.map(|Json(value)| value).map_err(|rejection| {
        let message = match &rejection {
            JsonRejection::JsonDataError(_) => "invalid request payload",
            JsonRejection::MissingJsonContentType(_) => "missing JSON content type",
            _ => "invalid JSON request body",
        };
        crate::Error::ModelValidation(message.into())
    })
}

fn redact(models: Vec<ModelConfig>) -> Vec<ModelConfig> {
    models
        .into_iter()
        .map(ModelConfig::redact_secrets)
        .collect()
}

#[cfg(test)]
#[path = "../tests/unit/control/models.rs"]
mod tests;
