//! Publishes the configured model catalog to Cursor.
use axum::{
    body::{Body, Bytes},
    extract::{Extension, State},
    http::{header, HeaderValue, Request, Response, StatusCode},
};
use bytes::{BufMut, BytesMut};
use prost::Message;

use crate::{
    api::cursor::proxy::{self, CursorProxy},
    cursor::{protocol::proto::localmock::agent::v1 as agent, transport::TransportRegistry},
    local_app::{self, CursorIdentity},
    model::{
        format_token_count, parse_token_count, provider_host, ModelConfig, ModelType,
        ModelVariantAxis,
    },
    plugin::PluginModelDescriptor,
    Error, Result,
};

#[derive(Clone, PartialEq, Message)]
struct AvailableModelsAddition {
    #[prost(string, repeated, tag = "1")]
    model_names: Vec<String>,
    #[prost(message, repeated, tag = "2")]
    models: Vec<AvailableModel>,
}

#[derive(Clone, PartialEq, Message)]
struct AvailableModel {
    #[prost(string, tag = "1")]
    name: String,
    #[prost(bool, tag = "2")]
    default_on: bool,
    #[prost(bool, optional, tag = "5")]
    supports_agent: Option<bool>,
    #[prost(int32, optional, tag = "6")]
    degradation_status: Option<i32>,
    #[prost(message, optional, tag = "8")]
    tooltip_data: Option<TooltipData>,
    #[prost(bool, optional, tag = "9")]
    supports_thinking: Option<bool>,
    #[prost(bool, optional, tag = "10")]
    supports_images: Option<bool>,
    #[prost(bool, optional, tag = "14")]
    supports_max_mode: Option<bool>,
    #[prost(int32, optional, tag = "15")]
    context_token_limit: Option<i32>,
    #[prost(int32, optional, tag = "16")]
    context_token_limit_for_max_mode: Option<i32>,
    #[prost(string, optional, tag = "17")]
    client_display_name: Option<String>,
    #[prost(string, optional, tag = "18")]
    server_model_name: Option<String>,
    #[prost(bool, optional, tag = "19")]
    supports_non_max_mode: Option<bool>,
    #[prost(message, optional, tag = "20")]
    tooltip_data_for_max_mode: Option<TooltipData>,
    #[prost(bool, optional, tag = "21")]
    is_recommended_for_background_composer: Option<bool>,
    #[prost(bool, optional, tag = "22")]
    supports_plan_mode: Option<bool>,
    #[prost(string, optional, tag = "24")]
    inputbox_short_model_name: Option<String>,
    #[prost(bool, optional, tag = "25")]
    supports_sandboxing: Option<bool>,
    #[prost(bool, optional, tag = "26")]
    supports_cmd_k: Option<bool>,
    #[prost(message, repeated, tag = "29")]
    parameter_definitions: Vec<ModelParameterDefinition>,
    #[prost(message, repeated, tag = "30")]
    variants: Vec<ModelVariant>,
    #[prost(bool, optional, tag = "35")]
    is_hidden: Option<bool>,
    #[prost(string, repeated, tag = "36")]
    legacy_slugs: Vec<String>,
    #[prost(int32, optional, tag = "38")]
    named_model_section_index: Option<i32>,
    #[prost(bool, optional, tag = "40")]
    visible_in_routed_model_view: Option<bool>,
    #[prost(string, optional, tag = "41")]
    vendor_name: Option<String>,
    #[prost(message, optional, tag = "42")]
    vendor: Option<AvailableModelVendor>,
    #[prost(message, repeated, tag = "48")]
    model_picker_badges: Vec<ModelPickerBadge>,
}

#[derive(Clone, PartialEq, Message)]
struct TooltipData {
    #[prost(string, optional, tag = "7")]
    markdown_content: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct ModelParameterDefinition {
    #[prost(string, tag = "1")]
    id: String,
    #[prost(string, tag = "2")]
    name: String,
    #[prost(string, optional, tag = "3")]
    markdown_tooltip: Option<String>,
    #[prost(message, optional, tag = "4")]
    parameter_type: Option<ModelParameterType>,
    #[prost(bool, optional, tag = "5")]
    is_cycleable_by_hotkey: Option<bool>,
}

#[derive(Clone, PartialEq, Message)]
struct ModelParameterType {
    #[prost(message, optional, tag = "1")]
    boolean_parameter: Option<BooleanParameter>,
    #[prost(message, optional, tag = "2")]
    enum_parameter: Option<EnumParameter>,
}

#[derive(Clone, PartialEq, Message)]
struct BooleanParameter {
    #[prost(message, repeated, tag = "1")]
    values: Vec<BooleanParameterValue>,
}

#[derive(Clone, PartialEq, Message)]
struct BooleanParameterValue {
    #[prost(string, tag = "1")]
    value: String,
    #[prost(string, optional, tag = "2")]
    display_name: Option<String>,
    #[prost(bool, optional, tag = "3")]
    increases_model_cost: Option<bool>,
}

#[derive(Clone, PartialEq, Message)]
struct EnumParameter {
    #[prost(message, repeated, tag = "1")]
    values: Vec<EnumParameterValue>,
}

#[derive(Clone, PartialEq, Message)]
struct EnumParameterValue {
    #[prost(string, tag = "1")]
    value: String,
    #[prost(string, optional, tag = "2")]
    display_name: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct ModelVariant {
    #[prost(message, repeated, tag = "1")]
    parameter_values: Vec<ModelParameterValue>,
    #[prost(string, tag = "2")]
    display_name: String,
    #[prost(bool, tag = "3")]
    is_max_mode: bool,
    #[prost(bool, optional, tag = "4")]
    is_default_max_config: Option<bool>,
    #[prost(bool, optional, tag = "5")]
    is_default_non_max_config: Option<bool>,
    #[prost(message, optional, tag = "6")]
    tooltip_data: Option<TooltipData>,
    #[prost(string, optional, tag = "8")]
    display_name_outside_picker: Option<String>,
    #[prost(string, optional, tag = "9")]
    variant_string_representation: Option<String>,
    #[prost(string, optional, tag = "11")]
    legacy_slug: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct ModelParameterValue {
    #[prost(string, tag = "1")]
    id: String,
    #[prost(string, tag = "2")]
    value: String,
}

#[derive(Clone, PartialEq, Message)]
struct ModelPickerBadge {
    #[prost(string, tag = "1")]
    label: String,
    #[prost(int32, tag = "2")]
    variant: i32,
    #[prost(bool, tag = "3")]
    dismiss_on_selection: bool,
}

#[derive(Clone, PartialEq, Message)]
struct AvailableModelVendor {
    #[prost(int32, tag = "1")]
    id: i32,
    #[prost(string, tag = "2")]
    display_name: String,
}

#[derive(Clone, PartialEq, Message)]
struct UsableModelsAddition {
    #[prost(message, repeated, tag = "1")]
    models: Vec<agent::ModelDetails>,
}

#[derive(Clone, PartialEq, Message)]
struct DefaultModelResponse {
    #[prost(string, tag = "1")]
    model: String,
    #[prost(string, tag = "2")]
    thinking_model: String,
    #[prost(bool, tag = "3")]
    max_mode: bool,
    #[prost(string, tag = "4")]
    next_default_set_date: String,
}

#[derive(Clone, PartialEq, Message)]
struct DefaultModelNudgeDataResponse {
    #[prost(string, tag = "1")]
    nudge_date: String,
    #[prost(bool, tag = "2")]
    should_default_switch_on_new_chat: bool,
    #[prost(string, repeated, tag = "3")]
    models_with_no_default_switch: Vec<String>,
    #[prost(string, tag = "4")]
    conversion_model_override: String,
}

/// Wire-format validator for official catalog payloads whose schema is owned by
/// Cursor. Unknown fields are allowed for forward compatibility, but the body
/// must carry at least one known catalog field with a non-empty model name.
#[derive(Clone, PartialEq, Message)]
struct CatalogResponse {
    #[prost(string, repeated, tag = "1")]
    model_names: Vec<String>,
    #[prost(message, repeated, tag = "2")]
    models: Vec<CatalogModel>,
    #[prost(message, optional, tag = "4")]
    composer_model_config: Option<FeatureModelConfig>,
    #[prost(message, optional, tag = "5")]
    cmd_k_model_config: Option<FeatureModelConfig>,
    #[prost(message, optional, tag = "6")]
    background_composer_model_config: Option<FeatureModelConfig>,
    #[prost(message, optional, tag = "7")]
    plan_execution_model_config: Option<FeatureModelConfig>,
    #[prost(message, optional, tag = "8")]
    spec_model_config: Option<FeatureModelConfig>,
    #[prost(message, optional, tag = "9")]
    deep_search_model_config: Option<FeatureModelConfig>,
    #[prost(message, optional, tag = "10")]
    quick_agent_model_config: Option<FeatureModelConfig>,
    #[prost(map = "string, message", tag = "16")]
    subagent_model_configs: std::collections::HashMap<String, FeatureModelConfig>,
    #[prost(bool, optional, tag = "11")]
    use_model_parameters: Option<bool>,
    #[prost(int32, optional, tag = "12")]
    disable_unused_models_after_n_hours: Option<i32>,
    #[prost(int32, optional, tag = "13")]
    upgrade_unchanged_models_after_n_hours: Option<i32>,
    #[prost(message, optional, tag = "15")]
    display_configuration: Option<DisplayConfiguration>,
    #[prost(string, optional, tag = "19")]
    experimental_model_id: Option<String>,
    #[prost(string, optional, tag = "20")]
    experimental_model_display_name: Option<String>,
    #[prost(string, optional, tag = "21")]
    nudge_new_chats_to_auto_optimize_for: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct FeatureModelConfig {
    #[prost(string, tag = "1")]
    default_model: String,
    #[prost(string, repeated, tag = "2")]
    fallback_models: Vec<String>,
    #[prost(string, repeated, tag = "3")]
    best_of_n_default_models: Vec<String>,
}

/// Presence of this known top-level field is enough to prove the body is a
/// catalog response. Its nested picker configuration is not consumed by this
/// service, so it stays opaque here.
#[derive(Clone, PartialEq, Message)]
struct DisplayConfiguration {}

#[derive(Clone, PartialEq, Message)]
struct CatalogModel {
    #[prost(string, tag = "1")]
    name: String,
}

const CLI_LOCAL_MODEL_API_KEY: &str = "cursor-byok-local";
/// `AvailableModelsResponse.ModelVendorId` in the extracted protocol. Cursor's
/// model settings page only lists models under a recognised vendor.
const MODEL_VENDOR_ID_CURSOR: i32 = 6;

fn context_options(axis: &ModelVariantAxis) -> Vec<(String, String)> {
    axis.context_options
        .iter()
        .map(|value| {
            let display_name = display_token_count(value);
            (value.clone(), display_name)
        })
        .collect()
}

fn display_token_count(value: &str) -> String {
    parse_token_count(value)
        .map(format_token_count)
        .unwrap_or_else(|| value.to_owned())
}

fn effort_options(values: &[String]) -> Vec<(String, String)> {
    values
        .iter()
        .map(|value| (value.clone(), effort_display_name(value)))
        .collect()
}

fn effort_display_name(value: &str) -> String {
    match value {
        "low" => "Low".into(),
        "medium" => "Medium".into(),
        "high" => "High".into(),
        "xhigh" => "Extra High".into(),
        "max" => "Max".into(),
        _ => value.into(),
    }
}

pub async fn available_models(
    State(registry): State<TransportRegistry>,
    Extension(proxy): Extension<CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let (models, plugin_models) = configured_models(&registry).await?;
    tracing::info!(
        model_count = models.len(),
        plugin_model_count = plugin_models.len(),
        "appending BYOK models to Cursor AvailableModels"
    );
    let quota_summaries = plugin_quota_summaries(&registry, &plugin_models).await;
    let model_notes = plugin_model_notes(&registry, &plugin_models).await;
    let mut available_models = models
        .iter()
        .flat_map(|model| with_variant_resolution_models(available_model(model)))
        .collect::<Vec<_>>();
    available_models.extend(plugin_models.iter().flat_map(|model| {
        let quota = quota_summaries
            .get(&format!("{}/{}", model.plugin_id, model.provider_id))
            .map(String::as_str);
        let note = model_notes
            .get(&model_note_key(
                &model.plugin_id,
                &model.provider_id,
                &model.model_id,
            ))
            .map(String::as_str);
        with_variant_resolution_models(available_plugin_model(model, quota, note))
    }));
    let local = AvailableModelsAddition {
        model_names: models
            .iter()
            .map(|model| model.model_hash.clone())
            .chain(plugin_models.iter().map(|model| model.id.clone()))
            .collect(),
        models: available_models,
    }
    .encode_to_vec();
    if local_app::cursor_identity(request.headers()) == CursorIdentity::LocalMock {
        super::consume_local_request_body(request).await?;
        return Ok(local_response(local));
    }
    let upstream = match proxy::forward_buffered(&proxy, request).await {
        Ok(upstream) => upstream,
        Err(error) => {
            tracing::warn!(%error, "Cursor AvailableModels upstream unavailable; using local catalog");
            return Ok(local_response(local));
        }
    };
    // When BYOK models exist they are the product default. Official models stay
    // selectable but must not also arrive checked as default-on.
    if local.is_empty() {
        merge_response(upstream, local)
    } else {
        merge_response_clearing_official_defaults(upstream, local)
    }
}

pub async fn usable_models(
    State(registry): State<TransportRegistry>,
    Extension(proxy): Extension<CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let (models, plugin_models) = configured_models(&registry).await?;
    tracing::info!(
        model_count = models.len(),
        plugin_model_count = plugin_models.len(),
        "appending BYOK models to Cursor GetUsableModels"
    );
    let local = UsableModelsAddition {
        models: models
            .iter()
            .map(usable_model)
            .chain(plugin_models.iter().map(usable_plugin_model))
            .collect(),
    }
    .encode_to_vec();
    if local_app::cursor_identity(request.headers()) == CursorIdentity::LocalMock {
        super::consume_local_request_body(request).await?;
        return Ok(local_response(local));
    }
    let upstream = match proxy::forward_buffered(&proxy, request).await {
        Ok(upstream) => upstream,
        Err(error) => {
            tracing::warn!(%error, "Cursor GetUsableModels upstream unavailable; using local catalog");
            return Ok(local_response(local));
        }
    };
    // Both registered routes use the client's agent.v1.GetUsableModelsResponse
    // schema (the aiserver service description maps to agent VVs/qVs too).
    merge_usable_models_response(upstream, local)
}

pub async fn default_model_for_cli(
    State(registry): State<TransportRegistry>,
    Extension(proxy): Extension<CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    local_or_forward(
        State(registry),
        Extension(proxy),
        request,
        |models, plugins| {
            agent::GetDefaultModelForCliResponse {
                model: default_model_details(models, plugins),
            }
            .encode_to_vec()
        },
    )
    .await
}

pub async fn default_model(
    State(registry): State<TransportRegistry>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    local_catalog(registry, request, |models, plugins| {
        default_model_response(models, plugins).encode_to_vec()
    })
    .await
}

pub async fn default_model_nudge(
    State(registry): State<TransportRegistry>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    local_catalog(registry, request, |models, plugins| {
        default_model_nudge_response(models, plugins).encode_to_vec()
    })
    .await
}

/// CLI defaults still honor an official account. The interactive default-model
/// and nudge RPCs are local product choices for both identities.
async fn local_or_forward<F>(
    State(registry): State<TransportRegistry>,
    Extension(proxy): Extension<CursorProxy>,
    request: Request<Body>,
    build: F,
) -> Result<Response<Body>>
where
    F: FnOnce(&[ModelConfig], &[PluginModelDescriptor]) -> Vec<u8>,
{
    if local_app::cursor_identity(request.headers()) == CursorIdentity::Official {
        return Ok(proxy::forward_buffered(&proxy, request)
            .await?
            .into_response());
    }
    local_catalog(registry, request, build).await
}

async fn local_catalog<F>(
    registry: TransportRegistry,
    request: Request<Body>,
    build: F,
) -> Result<Response<Body>>
where
    F: FnOnce(&[ModelConfig], &[PluginModelDescriptor]) -> Vec<u8>,
{
    super::consume_local_request_body(request).await?;
    let (models, plugin_models) = configured_models(&registry).await?;
    Ok(local_response(build(&models, &plugin_models)))
}

async fn configured_models(
    registry: &TransportRegistry,
) -> Result<(Vec<ModelConfig>, Vec<PluginModelDescriptor>)> {
    let directory =
        crate::model::ModelDirectory::configured(registry.store(), registry.plugins()).await?;
    let mut builtins = Vec::new();
    let mut plugins = Vec::new();
    for entry in directory.published() {
        match &entry.model {
            crate::model::ConfiguredModel::Builtin(model) => builtins.push(model.clone()),
            crate::model::ConfiguredModel::Plugin(descriptor) => plugins.push(descriptor.clone()),
        }
    }
    Ok((builtins, plugins))
}

fn default_model_details(
    models: &[ModelConfig],
    plugin_models: &[PluginModelDescriptor],
) -> Option<agent::ModelDetails> {
    models
        .first()
        .map(usable_model)
        .or_else(|| plugin_models.first().map(usable_plugin_model))
}

fn default_model_id<'a>(
    models: &'a [ModelConfig],
    plugin_models: &'a [PluginModelDescriptor],
) -> &'a str {
    models
        .first()
        .map(|model| model.model_hash.as_str())
        .or_else(|| plugin_models.first().map(|model| model.id.as_str()))
        .unwrap_or_default()
}

fn default_model_response(
    models: &[ModelConfig],
    plugin_models: &[PluginModelDescriptor],
) -> DefaultModelResponse {
    let model = default_model_id(models, plugin_models).to_owned();
    DefaultModelResponse {
        thinking_model: model.clone(),
        model,
        max_mode: false,
        next_default_set_date: String::new(),
    }
}

fn default_model_nudge_response(
    models: &[ModelConfig],
    plugin_models: &[PluginModelDescriptor],
) -> DefaultModelNudgeDataResponse {
    DefaultModelNudgeDataResponse {
        nudge_date: "0".into(),
        should_default_switch_on_new_chat: false,
        models_with_no_default_switch: models
            .iter()
            .map(|model| model.model_hash.clone())
            .chain(plugin_models.iter().map(|model| model.id.clone()))
            .collect(),
        conversion_model_override: String::new(),
    }
}

fn merge_response(upstream: proxy::BufferedResponse, extra: Vec<u8>) -> Result<Response<Body>> {
    merge_response_with(
        upstream,
        extra,
        "Cursor model catalog",
        validate_catalog_payload,
        false,
    )
}

/// Merges a catalog whose official models must arrive not default-on.
fn merge_response_clearing_official_defaults(
    upstream: proxy::BufferedResponse,
    extra: Vec<u8>,
) -> Result<Response<Body>> {
    merge_response_with(
        upstream,
        extra,
        "Cursor model catalog",
        validate_catalog_payload,
        true,
    )
}

fn merge_usable_models_response(
    upstream: proxy::BufferedResponse,
    extra: Vec<u8>,
) -> Result<Response<Body>> {
    merge_response_with(
        upstream,
        extra,
        "Cursor GetUsableModels",
        validate_usable_models_payload,
        false,
    )
}

fn merge_response_with(
    upstream: proxy::BufferedResponse,
    extra: Vec<u8>,
    service: &str,
    validate: impl FnOnce(&axum::http::HeaderMap, &[u8]) -> Result<()>,
    clear_official_defaults: bool,
) -> Result<Response<Body>> {
    if !upstream.status.is_success() {
        tracing::warn!(
            status = %upstream.status,
            service,
            "Cursor model catalog upstream rejected request; using local catalog"
        );
        return Ok(local_response(extra));
    }
    let (framed, payload) = unary_payload(&upstream.body)?;
    validate(&upstream.headers, payload)?;
    let normalized;
    let payload = if clear_official_defaults {
        normalized = clear_official_default_on(payload)?;
        normalized.as_slice()
    } else {
        payload
    };
    let body = if framed {
        let mut merged = BytesMut::with_capacity(5 + payload.len() + extra.len());
        merged.put_u8(0);
        merged.put_u32((payload.len() + extra.len()) as u32);
        merged.extend_from_slice(payload);
        merged.extend_from_slice(&extra);
        merged.freeze()
    } else {
        let mut merged = BytesMut::with_capacity(payload.len() + extra.len());
        merged.extend_from_slice(payload);
        merged.extend_from_slice(&extra);
        merged.freeze()
    };
    Ok(upstream.with_body(body))
}

/// Clears `AvailableModel.default_on` (field 2) on every official model while
/// preserving every other byte, including fields this crate does not model.
fn clear_official_default_on(payload: &[u8]) -> Result<Vec<u8>> {
    use prost::encoding::{
        decode_key, decode_varint, encode_key, encode_varint, skip_field, DecodeContext, WireType,
    };

    fn error(error: impl std::fmt::Display) -> Error {
        Error::Provider(format!("cannot normalize Cursor model catalog: {error}"))
    }

    fn clear_model(payload: &[u8]) -> Result<Vec<u8>> {
        let mut remaining = payload;
        let mut cleared = Vec::with_capacity(payload.len());
        while !remaining.is_empty() {
            let field = remaining;
            let mut cursor = remaining;
            let (tag, wire_type) = decode_key(&mut cursor).map_err(error)?;
            if tag == 2 && wire_type == WireType::Varint {
                decode_varint(&mut cursor).map_err(error)?;
                encode_key(2, WireType::Varint, &mut cleared);
                encode_varint(0, &mut cleared);
            } else {
                skip_field(wire_type, tag, &mut cursor, DecodeContext::default()).map_err(error)?;
                cleared.extend_from_slice(&field[..field.len() - cursor.len()]);
            }
            remaining = cursor;
        }
        Ok(cleared)
    }

    let mut remaining = payload;
    let mut cleared = Vec::with_capacity(payload.len());
    while !remaining.is_empty() {
        let field = remaining;
        let mut cursor = remaining;
        let (tag, wire_type) = decode_key(&mut cursor).map_err(error)?;
        if tag == 2 {
            if wire_type != WireType::LengthDelimited {
                return Err(error("models field is not length-delimited"));
            }
            let len = decode_varint(&mut cursor).map_err(error)?;
            let len = usize::try_from(len).map_err(|_| error("models field is too long"))?;
            if cursor.len() < len {
                return Err(error("models field is truncated"));
            }
            let model = clear_model(&cursor[..len])?;
            encode_key(2, WireType::LengthDelimited, &mut cleared);
            encode_varint(model.len() as u64, &mut cleared);
            cleared.extend_from_slice(&model);
            remaining = &cursor[len..];
        } else {
            skip_field(wire_type, tag, &mut cursor, DecodeContext::default()).map_err(error)?;
            cleared.extend_from_slice(&field[..field.len() - cursor.len()]);
            remaining = cursor;
        }
    }
    Ok(cleared)
}

fn validate_proto_content_type(headers: &axum::http::HeaderMap, service: &str) -> Result<()> {
    if let Some(content_type) = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
    {
        if !content_type.starts_with("application/proto")
            && !content_type.starts_with("application/connect+proto")
            && !content_type.starts_with("application/octet-stream")
        {
            return Err(Error::Provider(format!(
                "{service} returned unexpected content type: {content_type}"
            )));
        }
    }
    Ok(())
}

/// Rejects a successful upstream response that is not a protobuf catalog.
/// Appending local bytes to an unknown body would corrupt the client catalog.
fn validate_catalog_payload(headers: &axum::http::HeaderMap, payload: &[u8]) -> Result<()> {
    validate_proto_content_type(headers, "Cursor model catalog")?;
    if payload.is_empty() {
        // Zero bytes is the wire form of a valid empty AvailableModelsResponse.
        return Ok(());
    }
    let catalog = CatalogResponse::decode(payload).map_err(|error| {
        Error::Provider(format!(
            "Cursor model catalog returned an invalid protobuf body: {error}"
        ))
    })?;
    if catalog
        .models
        .iter()
        .any(|model| model.name.trim().is_empty())
    {
        return Err(Error::Provider(
            "Cursor model catalog returned a model without a name".into(),
        ));
    }
    if catalog
        .model_names
        .iter()
        .any(|name| name.trim().is_empty())
    {
        return Err(Error::Provider(
            "Cursor model catalog returned an empty model name".into(),
        ));
    }
    if !has_known_catalog_field(&catalog) {
        return Err(Error::Provider(
            "Cursor model catalog response does not contain a model catalog".into(),
        ));
    }
    Ok(())
}

/// Validates the official `agent.v1.GetUsableModelsResponse` schema. Decoding
/// tag 1 as a repeated `ModelDetails` message keeps long nested strings (for
/// example an api_key longer than 127 bytes) out of UTF-8 validation; the
/// original bytes are still appended unchanged.
fn validate_usable_models_payload(headers: &axum::http::HeaderMap, payload: &[u8]) -> Result<()> {
    validate_proto_content_type(headers, "Cursor GetUsableModels")?;
    if payload.is_empty() {
        // An empty repeated field is the legal zero-byte response.
        return Ok(());
    }
    let response = agent::GetUsableModelsResponse::decode(payload).map_err(|error| {
        Error::Provider(format!(
            "Cursor GetUsableModels returned an invalid protobuf body: {error}"
        ))
    })?;
    if response.models.is_empty() {
        return Err(Error::Provider(
            "Cursor GetUsableModels response does not contain usable models".into(),
        ));
    }
    if response
        .models
        .iter()
        .any(|model| model.model_id.trim().is_empty() && model.display_model_id.trim().is_empty())
    {
        return Err(Error::Provider(
            "Cursor GetUsableModels returned a model without an id".into(),
        ));
    }
    Ok(())
}

/// A legal empty catalog may carry only non-model configuration fields. Unknown
/// fields alone are not evidence of an AvailableModelsResponse.
fn has_known_catalog_field(catalog: &CatalogResponse) -> bool {
    !catalog.model_names.is_empty()
        || !catalog.models.is_empty()
        || catalog.composer_model_config.is_some()
        || catalog.cmd_k_model_config.is_some()
        || catalog.background_composer_model_config.is_some()
        || catalog.plan_execution_model_config.is_some()
        || catalog.spec_model_config.is_some()
        || catalog.deep_search_model_config.is_some()
        || catalog.quick_agent_model_config.is_some()
        || !catalog.subagent_model_configs.is_empty()
        || catalog.use_model_parameters.is_some()
        || catalog.disable_unused_models_after_n_hours.is_some()
        || catalog.upgrade_unchanged_models_after_n_hours.is_some()
        || catalog.display_configuration.is_some()
        || catalog.experimental_model_id.is_some()
        || catalog.experimental_model_display_name.is_some()
        || catalog.nudge_new_chats_to_auto_optimize_for.is_some()
}

fn local_response(body: Vec<u8>) -> Response<Body> {
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = StatusCode::OK;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/proto"),
    );
    response
}

fn unary_payload(body: &Bytes) -> Result<(bool, &[u8])> {
    if body.len() < 5 {
        return Ok((false, body));
    }
    let flags = body[0];
    let length = u32::from_be_bytes([body[1], body[2], body[3], body[4]]) as usize;
    if length != body.len() - 5 {
        return Ok((false, body));
    }
    if flags != 0 {
        return Err(Error::Provider(format!(
            "cannot merge compressed or terminal model catalog frame: flags={flags}"
        )));
    }
    Ok((true, &body[5..]))
}

/// Inputs every catalog entry shares. Built-in and plugin models differ only in
/// identity, images, context limit, the thinking axis, and the picker badge.
struct AvailableModelSource<'a> {
    id: &'a str,
    display_name: &'a str,
    tooltip: TooltipData,
    axis: &'a ModelVariantAxis,
    effort_options: &'a [String],
    supports_images: bool,
    context_token_limit: Option<i32>,
    supports_fast: bool,
    /// Anthropic accepts a fixed thinking budget without an effort axis.
    thinking_budget: bool,
    badge_label: String,
}

fn available_model_from(source: AvailableModelSource<'_>) -> AvailableModel {
    let defaults = source.axis.default_parts();
    let contexts = context_options(source.axis);
    let efforts = effort_options(source.effort_options);
    let supports_thinking = advertises_thinking(source.effort_options, source.thinking_budget);
    let variants = model_variants(
        source.id,
        source.display_name,
        &source.tooltip,
        &contexts,
        &efforts,
        source.supports_fast,
        defaults.as_ref(),
    );
    let supports_max_mode = variants.iter().any(|variant| variant.is_max_mode);
    AvailableModel {
        name: source.id.to_owned(),
        default_on: true,
        supports_agent: Some(true),
        degradation_status: Some(0),
        tooltip_data: Some(source.tooltip.clone()),
        supports_thinking: Some(supports_thinking),
        supports_images: Some(source.supports_images),
        supports_max_mode: Some(supports_max_mode),
        context_token_limit: source.context_token_limit,
        // BYOK models advertise a single context window; max mode shares the same limit.
        context_token_limit_for_max_mode: source.context_token_limit,
        client_display_name: Some(source.display_name.to_owned()),
        server_model_name: Some(source.id.to_owned()),
        supports_non_max_mode: Some(true),
        tooltip_data_for_max_mode: Some(source.tooltip),
        is_recommended_for_background_composer: Some(false),
        supports_plan_mode: Some(true),
        inputbox_short_model_name: Some(source.display_name.to_owned()),
        supports_sandboxing: Some(true),
        supports_cmd_k: Some(false),
        parameter_definitions: model_parameters(&contexts, &efforts, source.supports_fast),
        variants,
        is_hidden: None,
        legacy_slugs: Vec::new(),
        named_model_section_index: Some(1),
        visible_in_routed_model_view: Some(false),
        vendor_name: Some("cursor".into()),
        vendor: Some(cursor_vendor()),
        model_picker_badges: vec![ModelPickerBadge {
            label: source.badge_label,
            variant: 1,
            dismiss_on_selection: false,
        }],
    }
}

/// Cursor collapses AvailableModel.legacy_slugs to the base model and redirects
/// unknown names to `default`. A hidden entry whose real name is the full
/// variant slug keeps subagent dispatch intact; the visible base variant still
/// owns the readable label used by both subagent surfaces.
fn variant_resolution_models(model: &AvailableModel) -> Vec<AvailableModel> {
    model
        .variants
        .iter()
        .filter_map(|variant| {
            let slug = variant.legacy_slug.clone()?;
            let mut resolved = model.clone();
            resolved.name = slug.clone();
            resolved.server_model_name = Some(slug);
            resolved.client_display_name = Some(variant.display_name.clone());
            resolved.inputbox_short_model_name = Some(variant.display_name.clone());
            resolved.supports_agent = Some(false);
            resolved.supports_max_mode = Some(false);
            resolved.supports_non_max_mode = Some(true);
            resolved.parameter_definitions.clear();
            resolved.variants.clear();
            resolved.legacy_slugs.clear();
            resolved.is_hidden = Some(true);
            resolved.named_model_section_index = None;
            resolved.visible_in_routed_model_view = Some(false);
            resolved.model_picker_badges.clear();
            Some(resolved)
        })
        .collect()
}

fn with_variant_resolution_models(model: AvailableModel) -> Vec<AvailableModel> {
    let mut models = Vec::with_capacity(1 + model.variants.len());
    models.extend(variant_resolution_models(&model));
    models.insert(0, model);
    models
}

fn available_model(model: &ModelConfig) -> AvailableModel {
    let axis = model.variant_axis();
    available_model_from(AvailableModelSource {
        id: &model.model_hash,
        display_name: &model.display_name,
        tooltip: model_tooltip(model),
        axis: &axis,
        effort_options: &model.effort_options,
        supports_images: model.supports_images,
        context_token_limit: model
            .context_window_tokens
            .map(|tokens| tokens.min(i32::MAX as u64) as i32),
        supports_fast: !model.fast_model_id.trim().is_empty(),
        thinking_budget: model.model_type == ModelType::Anthropic
            && model.thinking_budget_tokens.is_some(),
        badge_label: model
            .group_name
            .clone()
            .unwrap_or_else(|| provider_host(&model.base_url)),
    })
}

/// Cursor's model settings page groups models by vendor and hides models with
/// an unspecified vendor; local models must therefore use the Cursor vendor id
/// while the picker badge still names the actual provider.
fn cursor_vendor() -> AvailableModelVendor {
    AvailableModelVendor {
        id: MODEL_VENDOR_ID_CURSOR,
        display_name: "Cursor".into(),
    }
}

/// `none`/`off` are axis-level disable markers, not provider effort levels.
/// A model declares reasoning only when at least one saved effort value can
/// enable it, or (Anthropic) when a fixed thinking budget is saved without a
/// disable-only axis. This mirrors `ModelConfig::configure`.
fn effort_enables_reasoning(value: &str) -> bool {
    let value = value.trim();
    !value.is_empty() && !value.eq_ignore_ascii_case("none") && !value.eq_ignore_ascii_case("off")
}

fn advertises_thinking(effort_options: &[String], anthropic_budget: bool) -> bool {
    let mut has_axis_value = false;
    for value in effort_options {
        if value.trim().is_empty() {
            continue;
        }
        has_axis_value = true;
        if effort_enables_reasoning(value) {
            return true;
        }
    }
    // An axis made only of none/off is an explicit disable: `configure` returns
    // before consulting the budget. Only a budget without an axis enables it.
    !has_axis_value && anthropic_budget
}

fn model_parameters(
    contexts: &[(String, String)],
    efforts: &[(String, String)],
    supports_fast: bool,
) -> Vec<ModelParameterDefinition> {
    let mut parameters = vec![ModelParameterDefinition {
        id: "context".into(),
        name: "Context".into(),
        markdown_tooltip: Some("Context size used to trigger conversation compaction.".into()),
        parameter_type: Some(ModelParameterType {
            boolean_parameter: None,
            enum_parameter: Some(EnumParameter {
                values: contexts
                    .iter()
                    .map(|(value, display_name)| EnumParameterValue {
                        value: value.clone(),
                        display_name: Some(display_name.clone()),
                    })
                    .collect(),
            }),
        }),
        is_cycleable_by_hotkey: Some(false),
    }];
    if !efforts.is_empty() {
        parameters.push(ModelParameterDefinition {
            id: "reasoning".into(),
            name: "Effort".into(),
            markdown_tooltip: Some("Effort the model uses to generate its response.".into()),
            parameter_type: Some(ModelParameterType {
                boolean_parameter: None,
                enum_parameter: Some(EnumParameter {
                    values: efforts
                        .iter()
                        .map(|(value, display_name)| EnumParameterValue {
                            value: value.clone(),
                            display_name: Some(display_name.clone()),
                        })
                        .collect(),
                }),
            }),
            is_cycleable_by_hotkey: Some(true),
        });
    }
    if supports_fast {
        parameters.push(ModelParameterDefinition {
            id: "fast".into(),
            name: "Fast".into(),
            markdown_tooltip: Some("Significantly faster but consumes more usage".into()),
            parameter_type: Some(ModelParameterType {
                boolean_parameter: Some(BooleanParameter {
                    values: vec![
                        BooleanParameterValue {
                            value: "false".into(),
                            display_name: None,
                            increases_model_cost: None,
                        },
                        BooleanParameterValue {
                            value: "true".into(),
                            display_name: Some("Fast".into()),
                            increases_model_cost: Some(true),
                        },
                    ],
                }),
                enum_parameter: None,
            }),
            is_cycleable_by_hotkey: Some(false),
        });
    }
    parameters
}

fn model_variants(
    name: &str,
    display_name: &str,
    tooltip: &TooltipData,
    contexts: &[(String, String)],
    efforts: &[(String, String)],
    supports_fast: bool,
    defaults: Option<&crate::model::ModelVariantParts>,
) -> Vec<ModelVariant> {
    let default_context = defaults.map(|parts| parts.context.as_str());
    let default_effort = defaults.and_then(|parts| parts.effort.as_deref());
    // 没有 Effort 轴的模型(非思考插件模型)变体网格只剩 Context;
    // Fast 维度只在配置了 Fast 上游变体时出现。
    let effort_axis = if efforts.is_empty() {
        vec![None]
    } else {
        efforts.iter().map(Some).collect::<Vec<_>>()
    };
    let fast_axis: &[bool] = if supports_fast {
        &[false, true]
    } else {
        &[false]
    };
    let mut variants = Vec::with_capacity(contexts.len() * effort_axis.len() * fast_axis.len());
    for (context, context_name) in contexts {
        for effort in &effort_axis {
            for fast in fast_axis.iter().copied() {
                variants.push(model_variant(
                    name,
                    display_name,
                    tooltip,
                    context,
                    context_name,
                    *effort,
                    fast,
                    supports_fast,
                    default_context,
                    default_effort,
                ));
            }
        }
    }
    variants
}

#[allow(clippy::too_many_arguments)]
fn model_variant(
    name: &str,
    display_name: &str,
    tooltip: &TooltipData,
    context: &str,
    context_name: &str,
    effort: Option<&(String, String)>,
    fast: bool,
    supports_fast: bool,
    default_context: Option<&str>,
    default_effort: Option<&str>,
) -> ModelVariant {
    let mut suffix = Vec::with_capacity(3);
    if Some(context) != default_context {
        suffix.push(context_name);
    }
    if let Some((_, effort_name)) = effort {
        suffix.push(effort_name);
    }
    if fast {
        suffix.push("Fast");
    }
    let suffix = suffix.join(" ");
    let display_name = if suffix.is_empty() {
        display_name.to_owned()
    } else {
        format!("{display_name} {suffix}")
    };
    let is_default = Some(context) == default_context
        && !fast
        && effort.map_or(default_effort.is_none(), |(effort, _)| {
            Some(effort.as_str()) == default_effort
        });
    let mut parameter_values = vec![ModelParameterValue {
        id: "context".into(),
        value: context.into(),
    }];
    if let Some((effort, _)) = effort {
        parameter_values.push(ModelParameterValue {
            id: "reasoning".into(),
            value: effort.clone(),
        });
    }
    if supports_fast {
        parameter_values.push(ModelParameterValue {
            id: "fast".into(),
            value: fast.to_string(),
        });
    }
    ModelVariant {
        parameter_values,
        display_name: display_name.clone(),
        is_max_mode: false,
        is_default_max_config: is_default.then_some(true),
        is_default_non_max_config: is_default.then_some(true),
        tooltip_data: Some(tooltip.clone()),
        display_name_outside_picker: Some(display_name),
        variant_string_representation: Some(match (effort, supports_fast) {
            (Some((effort, _)), true) => {
                format!("{name}[context={context},reasoning={effort},fast={fast}]")
            }
            (Some((effort, _)), false) => {
                format!("{name}[context={context},reasoning={effort}]")
            }
            (None, true) => format!("{name}[context={context},fast={fast}]"),
            (None, false) => format!("{name}[context={context}]"),
        }),
        legacy_slug: Some(format!(
            "{name}-{context}{}{}",
            effort
                .map(|(effort, _)| format!("-{effort}"))
                .unwrap_or_default(),
            if fast { "-fast" } else { "" }
        )),
    }
}

/// Cursor hover markdown always starts with the model display name in bold so
/// every built-in and plugin entry identifies itself, then the existing note.
fn tooltip_markdown(display_name: &str, note: Option<String>) -> Option<String> {
    let title = match display_name.trim() {
        "" => None,
        name => Some(format!("**{name}**")),
    };
    let note = note.filter(|text| !text.trim().is_empty());
    match (title, note) {
        (Some(title), Some(note)) => Some(format!("{title}<br>{note}")),
        (title, None) => title,
        (None, note) => note,
    }
}

fn model_tooltip(model: &ModelConfig) -> TooltipData {
    TooltipData {
        markdown_content: tooltip_markdown(&model.display_name, Some(model.tooltip_data.clone())),
    }
}

/// 各插件模型的单行额度摘要,key 为 `{plugin_id}/{provider_id}`。
async fn plugin_quota_summaries(
    registry: &TransportRegistry,
    models: &[PluginModelDescriptor],
) -> std::collections::HashMap<String, String> {
    let mut summaries = std::collections::HashMap::new();
    let Some(plugins) = registry.plugins() else {
        return summaries;
    };
    for model in models {
        let key = format!("{}/{}", model.plugin_id, model.provider_id);
        if summaries.contains_key(&key) {
            continue;
        }
        if let Some(line) = plugins
            .quota_summary(&model.plugin_id, &model.provider_id)
            .await
        {
            summaries.insert(key, line);
        }
    }
    summaries
}

/// 模型备注表的 key:`{plugin_id}/{provider_id}/{model_id}`。
fn model_note_key(plugin_id: &str, provider_id: &str, model_id: &str) -> String {
    format!("{plugin_id}/{provider_id}/{model_id}")
}

/// 各插件模型的动态备注,key 为 `{plugin_id}/{provider_id}/{model_id}`。
/// 按 provider 分组,每个 provider 只取一次整张备注表,再逐模型本地查找。
async fn plugin_model_notes(
    registry: &TransportRegistry,
    models: &[PluginModelDescriptor],
) -> std::collections::HashMap<String, String> {
    let mut notes = std::collections::HashMap::new();
    let Some(plugins) = registry.plugins() else {
        return notes;
    };
    // 同一 provider 的模型共享一张备注表;按 provider 去重后各取一次。
    let mut providers: Vec<(&str, &str)> = Vec::new();
    for model in models {
        let pair = (model.plugin_id.as_str(), model.provider_id.as_str());
        if !providers.contains(&pair) {
            providers.push(pair);
        }
    }
    for (plugin_id, provider_id) in providers {
        let Some(by_model) = plugins.model_notes(plugin_id, provider_id).await else {
            continue;
        };
        for model in models
            .iter()
            .filter(|m| m.plugin_id == plugin_id && m.provider_id == provider_id)
        {
            if let Some(text) = by_model.get(&model.model_id) {
                notes.insert(
                    model_note_key(plugin_id, provider_id, &model.model_id),
                    text.clone(),
                );
            }
        }
    }
    notes
}

/// 插件模型的 hover markdown:静态备注一段,与动态内容之间用 `<br><br>` 强制空一行
/// (普通 `\n\n` 在 Cursor hover 里会被折叠);额度块整段斜体且自身含多行列表,
/// 其余动态行(限免、额度消耗倍率等)各自用 `<u></u>` 包裹;三者皆无保持 None。
fn plugin_tooltip(
    description: Option<&str>,
    quota: Option<&str>,
    note: Option<&str>,
) -> Option<String> {
    let description = description
        .map(str::trim_end)
        .filter(|text| !text.trim().is_empty());
    // hover 中的换行必须显式写成 `<br>`,`\n` 会被折叠;斜体包裹整段列表。
    let dynamic = {
        let mut rows: Vec<String> = Vec::new();
        if let Some(quota) = quota {
            rows.push(format!("<i>{}</i>", quota.replace('\n', "<br>")));
        }
        if let Some(note) = note {
            rows.push(format!("<u>{note}</u>"));
        }
        rows.join("\n\n")
    };
    match (description, dynamic.is_empty()) {
        (Some(description), false) => Some(format!("{description}<br><br>{dynamic}")),
        (None, false) => Some(dynamic),
        (Some(description), true) => Some(description.to_owned()),
        (None, true) => None,
    }
}

fn available_plugin_model(
    model: &PluginModelDescriptor,
    quota: Option<&str>,
    note: Option<&str>,
) -> AvailableModel {
    let axis = model.variant_axis();
    available_model_from(AvailableModelSource {
        id: &model.id,
        display_name: &model.display_name,
        tooltip: TooltipData {
            markdown_content: tooltip_markdown(
                &model.display_name,
                plugin_tooltip(model.description.as_deref(), quota, note),
            ),
        },
        axis: &axis,
        effort_options: &model.effort_options,
        supports_images: model.images,
        context_token_limit: None,
        supports_fast: model
            .fast_model_id
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty()),
        thinking_budget: false,
        badge_label: model.plugin_name.clone(),
    })
}

fn cli_local_model_credentials() -> agent::model_details::Credentials {
    agent::model_details::Credentials::ApiKeyCredentials(agent::ApiKeyCredentials {
        api_key: CLI_LOCAL_MODEL_API_KEY.into(),
        base_url: None,
    })
}

fn usable_model_details(id: &str, display_name: &str) -> agent::ModelDetails {
    agent::ModelDetails {
        model_id: id.to_owned(),
        display_model_id: id.to_owned(),
        display_name: display_name.to_owned(),
        display_name_short: display_name.to_owned(),
        thinking_details: Some(agent::ThinkingDetails::default()),
        credentials: Some(cli_local_model_credentials()),
        ..Default::default()
    }
}

fn usable_plugin_model(model: &PluginModelDescriptor) -> agent::ModelDetails {
    usable_model_details(&model.id, &model.display_name)
}

fn usable_model(model: &ModelConfig) -> agent::ModelDetails {
    usable_model_details(&model.model_hash, &model.display_name)
}

#[cfg(test)]
#[path = "../../tests/unit/cursor/services/model_catalog.rs"]
mod tests;

#[cfg(test)]
#[path = "../../tests/unit/cursor/services/model_catalog_reasoning.rs"]
mod reasoning_tests;
