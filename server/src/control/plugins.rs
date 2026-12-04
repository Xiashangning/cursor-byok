//! Plugin discovery, resource lifecycle, model sync, and runtime endpoints.
use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use serde::Deserialize;

use crate::{
    plugin::{
        ImportResponse, InstallPluginResponse, OAuthBeginResponse, OAuthPollResponse,
        PluginDescriptor, PluginRuntimeStatus,
    },
    store::PluginModelOverride,
    Result,
};

use super::ControlService;

pub async fn list(State(service): State<ControlService>) -> Result<Json<Vec<PluginDescriptor>>> {
    Ok(Json(service.plugins.plugins().await?))
}

pub async fn install(
    State(service): State<ControlService>,
    Json(request): Json<InstallPluginRequest>,
) -> Result<Json<InstallPluginResponse>> {
    Ok(Json(
        service
            .plugins
            .install_plugin(std::path::Path::new(&request.path), request.replace)
            .await?,
    ))
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct InstallPluginRequest {
    path: String,
    replace: bool,
}

pub async fn clear_data(
    State(service): State<ControlService>,
    Path(plugin_id): Path<String>,
) -> Result<StatusCode> {
    service.plugins.clear_data(&plugin_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn oauth_begin(
    State(service): State<ControlService>,
    Path((plugin_id, resource_type, method_id)): Path<(String, String, String)>,
) -> Result<Json<OAuthBeginResponse>> {
    Ok(Json(
        service
            .plugins
            .oauth_begin(&plugin_id, &resource_type, &method_id)
            .await?,
    ))
}

pub async fn oauth_poll(
    State(service): State<ControlService>,
    Path(session_id): Path<String>,
) -> Result<Json<OAuthPollResponse>> {
    Ok(Json(service.plugins.oauth_poll(&session_id).await?))
}

pub async fn import(
    State(service): State<ControlService>,
    Path((plugin_id, resource_type)): Path<(String, String)>,
    Json(files): Json<serde_json::Value>,
) -> Result<Json<ImportResponse>> {
    Ok(Json(
        service
            .plugins
            .import_resources(&plugin_id, &resource_type, files)
            .await?,
    ))
}

/// 以附件形式返回账号资源导出文件,便于浏览器直接下载。
pub async fn export_resources(
    State(service): State<ControlService>,
    Path((plugin_id, resource_type)): Path<(String, String)>,
) -> Result<axum::response::Response> {
    let value = service
        .plugins
        .export_resources(&plugin_id, &resource_type)
        .await?;
    let body = serde_json::to_vec_pretty(&value)?;
    let response = axum::response::Response::builder()
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .header(
            axum::http::header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{plugin_id}-{resource_type}.json\""),
        )
        .body(axum::body::Body::from(body))
        .expect("static export response");
    Ok(response)
}

pub async fn refresh_resource(
    State(service): State<ControlService>,
    Path((plugin_id, resource_type, resource_id)): Path<(String, String, String)>,
) -> Result<StatusCode> {
    service
        .plugins
        .refresh_resource(&plugin_id, &resource_type, &resource_id)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn action(
    State(service): State<ControlService>,
    Path((plugin_id, resource_type, resource_id, action_id)): Path<(
        String,
        String,
        String,
        String,
    )>,
    Json(input): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>> {
    Ok(Json(
        service
            .plugins
            .resource_action(&plugin_id, &resource_type, &resource_id, &action_id, input)
            .await?,
    ))
}

pub async fn delete_resource(
    State(service): State<ControlService>,
    Path((plugin_id, resource_type, resource_id)): Path<(String, String, String)>,
) -> Result<StatusCode> {
    service
        .plugins
        .delete_resource(&plugin_id, &resource_type, &resource_id)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn sync_models(
    State(service): State<ControlService>,
    Path((plugin_id, provider_id)): Path<(String, String)>,
) -> Result<Json<serde_json::Value>> {
    let count = service
        .plugins
        .sync_models(&plugin_id, &provider_id)
        .await?;
    Ok(Json(serde_json::json!({ "models": count })))
}

pub async fn runtime_status(
    State(service): State<ControlService>,
) -> Result<Json<PluginRuntimeStatus>> {
    Ok(Json(service.plugin_runtime.status()))
}

pub async fn initialize_runtime(
    State(service): State<ControlService>,
) -> Result<Json<PluginRuntimeStatus>> {
    Ok(Json(
        service.plugin_runtime.initialize(service.store.clone()),
    ))
}

pub async fn cancel_runtime_initialization(
    State(service): State<ControlService>,
) -> Result<Json<PluginRuntimeStatus>> {
    Ok(Json(service.plugin_runtime.cancel_initialization()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetDisabledModelsInput {
    pub model_ids: Vec<String>,
}

pub async fn get_disabled_models(
    State(service): State<ControlService>,
) -> Result<Json<Vec<String>>> {
    Ok(Json(disabled_models(&service).await?))
}

pub async fn set_disabled_models(
    State(service): State<ControlService>,
    Json(input): Json<SetDisabledModelsInput>,
) -> Result<Json<Vec<String>>> {
    let model_ids = input.model_ids.into_iter().collect();
    service.store.set_disabled_plugin_models(&model_ids).await?;
    Ok(Json(disabled_models(&service).await?))
}

async fn disabled_models(service: &ControlService) -> Result<Vec<String>> {
    let mut list: Vec<_> = service
        .store
        .disabled_plugin_models()
        .await?
        .into_iter()
        .collect();
    list.sort();
    Ok(list)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetDisabledAccountsInput {
    pub account_ids: Vec<String>,
}

pub async fn get_disabled_accounts(
    State(service): State<ControlService>,
) -> Result<Json<Vec<String>>> {
    Ok(Json(disabled_accounts(&service).await?))
}

pub async fn set_disabled_accounts(
    State(service): State<ControlService>,
    Json(input): Json<SetDisabledAccountsInput>,
) -> Result<Json<Vec<String>>> {
    let account_ids = input.account_ids.into_iter().collect();
    service
        .store
        .set_disabled_plugin_accounts(&account_ids)
        .await?;
    Ok(Json(disabled_accounts(&service).await?))
}

async fn disabled_accounts(service: &ControlService) -> Result<Vec<String>> {
    let mut list: Vec<_> = service
        .store
        .disabled_plugin_accounts()
        .await?
        .into_iter()
        .collect();
    list.sort();
    Ok(list)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetModelOverrideInput {
    /// 插件模型的统一 6 位 ID。
    pub id: String,
    pub display_name: String,
    pub tooltip: String,
    /// 空数组 ⇒ 重置 effort 轴与默认;非空数组为显式轴。
    pub effort_options: Vec<String>,
    pub context_options: Vec<String>,
    pub max_output_tokens: Option<u64>,
    pub default_effort: Option<String>,
    pub default_context: Option<String>,
    pub fast_model_id: String,
    pub supports_images: bool,
    pub custom_headers_enabled: bool,
    pub custom_headers: std::collections::HashMap<String, String>,
    pub extra_params_enabled: bool,
    pub extra_params: serde_json::Value,
}

/// 保存模型覆盖；effort_options 为空数组时重置轴与默认。
pub async fn set_model_override(
    State(service): State<ControlService>,
    Json(input): Json<SetModelOverrideInput>,
) -> Result<StatusCode> {
    crate::model::validate_object(&input.extra_params, "plugin extra params")?;
    let _write = service.plugins.lock_model_writes().await;
    let previous = service.store.plugin_model_overrides().await?;
    let previous_headers = previous
        .get(&input.id)
        .and_then(|over| over.custom_headers.as_ref());
    let mut custom_headers = serde_json::to_value(&input.custom_headers)?;
    super::service::restore_redacted_headers(
        &mut custom_headers,
        &serde_json::to_value(previous_headers)?,
    );
    crate::model::validate_headers(&custom_headers)?;
    let custom_headers = serde_json::from_value(custom_headers)?;
    service
        .store
        .set_plugin_model_override(
            &input.id,
            PluginModelOverride {
                display_name: Some(input.display_name),
                tooltip: Some(input.tooltip),
                effort_options: Some(input.effort_options),
                context_options: Some(input.context_options),
                max_output_tokens: input.max_output_tokens,
                default_effort: input.default_effort,
                default_context: input.default_context,
                fast_model_id: Some(input.fast_model_id),
                supports_images: Some(input.supports_images),
                custom_headers_enabled: Some(input.custom_headers_enabled),
                custom_headers: Some(custom_headers),
                extra_params_enabled: Some(input.extra_params_enabled),
                extra_params: Some(input.extra_params),
            },
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
