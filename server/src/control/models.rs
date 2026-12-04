//! Model configuration endpoints: CRUD, ordering, discovery, and connectivity tests.
use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use serde::Deserialize;

use crate::{
    model::{ModelConfig, ModelConfigInput},
    Result,
};

use super::{ControlService, DiscoveredModels, ModelConnectivityResult, ModelDiscoveryInput};

#[derive(Deserialize)]
pub struct SaveModels {
    pub models: Vec<ModelConfigInput>,
}

#[derive(Deserialize)]
pub struct ModelOrder {
    pub model_hashes: Vec<String>,
}

/// 分组设置整批请求:每条只携带用户编辑的字段,服务端读取现有配置合并。
#[derive(Deserialize)]
pub struct GroupModelsRequest {
    pub edits: Vec<crate::model::ModelGroupEdit>,
}

#[derive(Deserialize)]
pub struct DuplicateModel {
    pub display_name: String,
    #[serde(default)]
    pub sort_order: i64,
}

pub async fn list(State(service): State<ControlService>) -> Result<Json<Vec<ModelConfig>>> {
    Ok(Json(redact(service.models().await?)))
}

pub async fn create(
    State(service): State<ControlService>,
    Json(input): Json<SaveModels>,
) -> Result<(StatusCode, Json<Vec<ModelConfig>>)> {
    Ok((
        StatusCode::CREATED,
        Json(redact(service.create_models(&input.models).await?)),
    ))
}

pub async fn reorder(
    State(service): State<ControlService>,
    Json(input): Json<ModelOrder>,
) -> Result<Json<Vec<ModelConfig>>> {
    Ok(Json(redact(
        service.reorder_models(&input.model_hashes).await?,
    )))
}

pub async fn remove(
    State(service): State<ControlService>,
    Path(model_hash): Path<String>,
) -> Result<StatusCode> {
    service.delete_model(&model_hash).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// 复制模型:密钥与自定义头从存储中的现有配置克隆,不经过脱敏往返。
pub async fn duplicate(
    State(service): State<ControlService>,
    Path(model_hash): Path<String>,
    Json(input): Json<DuplicateModel>,
) -> Result<(StatusCode, Json<ModelConfig>)> {
    let model = service
        .duplicate_model(&model_hash, input.display_name, input.sort_order)
        .await?
        .redact_secrets();
    Ok((StatusCode::CREATED, Json(model)))
}

pub async fn update(
    State(service): State<ControlService>,
    Path(model_hash): Path<String>,
    Json(input): Json<ModelConfigInput>,
) -> Result<Json<ModelConfig>> {
    Ok(Json(
        service
            .update_model(&model_hash, &input)
            .await?
            .redact_secrets(),
    ))
}

/// 分组设置整批保存:一次请求合并并原子应用全部条目,失败整体回滚。
pub async fn update_group(
    State(service): State<ControlService>,
    Json(input): Json<GroupModelsRequest>,
) -> Result<Json<Vec<ModelConfig>>> {
    Ok(Json(redact(
        service.update_model_group(&input.edits).await?,
    )))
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
    Json(input): Json<ModelDiscoveryInput>,
) -> Result<Json<DiscoveredModels>> {
    Ok(Json(service.discover_models(&input).await?))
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
