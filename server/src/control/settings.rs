//! Settings endpoints: access token, observability, storage, ports, proxy,
//! Tab, desktop, app API, commit, and Cursor data cleanup.
use crate::Result;
use axum::{
    extract::State,
    http::{header, HeaderMap},
    response::{IntoResponse, Response},
    Json,
};
use serde::Serialize;

use crate::local_app::cursor_cleanup::{self, CleanupRequest, Plan, Scan};
use crate::store::{
    AppApiSettings, CommitMode, CommitPromptLocale, CommitSettings, DesktopSettings,
    ImageGenerationSettings, ImageGenerationSettingsInput, PortSettingsPatch, ProxySettings,
    ProxySettingsInput, TabSettings,
};

use super::{
    service::PortSettingsView, AccessTokenView, ControlService, ObservabilitySettings,
    StorageCleanup, StorageStatistics,
};

pub async fn get_access_token(State(service): State<ControlService>) -> Json<AccessTokenView> {
    Json(service.access_token_view())
}

pub async fn regenerate_access_token(
    State(service): State<ControlService>,
) -> Result<Json<AccessTokenView>> {
    Ok(Json(service.regenerate_access_token().await?))
}

pub async fn get(State(service): State<ControlService>) -> Result<Json<ObservabilitySettings>> {
    Ok(Json(service.observability().await?))
}

pub async fn update(
    State(service): State<ControlService>,
    Json(settings): Json<ObservabilitySettings>,
) -> Result<Json<ObservabilitySettings>> {
    Ok(Json(service.set_observability(settings).await?))
}

pub async fn get_app_api(State(service): State<ControlService>) -> Result<Json<AppApiSettings>> {
    Ok(Json(service.app_api_settings().await?))
}

pub async fn update_app_api(
    State(service): State<ControlService>,
    Json(settings): Json<AppApiSettings>,
) -> Result<Json<AppApiSettings>> {
    Ok(Json(service.set_app_api_settings(settings).await?))
}

pub async fn get_ports(State(service): State<ControlService>) -> Result<Json<PortSettingsView>> {
    Ok(Json(service.ports().await?))
}

pub async fn update_ports(
    State(service): State<ControlService>,
    Json(patch): Json<PortSettingsPatch>,
) -> Result<Json<PortSettingsView>> {
    Ok(Json(service.patch_ports(patch).await?))
}

pub async fn get_storage(State(service): State<ControlService>) -> Result<Json<StorageStatistics>> {
    Ok(Json(service.statistics_storage().await?))
}

pub async fn clean_storage(State(service): State<ControlService>) -> Result<Json<StorageCleanup>> {
    Ok(Json(service.clean_storage().await?))
}

pub async fn get_proxy(State(service): State<ControlService>) -> Result<Json<ProxySettings>> {
    Ok(Json(service.proxy_settings().await?))
}

pub async fn update_proxy(
    State(service): State<ControlService>,
    Json(settings): Json<ProxySettingsInput>,
) -> Result<Json<ProxySettings>> {
    Ok(Json(service.set_proxy_settings(settings).await?))
}

pub async fn replace_proxy(
    State(service): State<ControlService>,
    Json(settings): Json<ProxySettingsInput>,
) -> Result<Json<ProxySettings>> {
    Ok(Json(service.replace_proxy_settings(settings).await?))
}

pub async fn get_image_generation(
    State(service): State<ControlService>,
) -> Result<Json<ImageGenerationSettings>> {
    Ok(Json(service.image_generation_settings().await?))
}

pub async fn update_image_generation(
    State(service): State<ControlService>,
    Json(settings): Json<ImageGenerationSettingsInput>,
) -> Result<Json<ImageGenerationSettings>> {
    Ok(Json(service.set_image_generation_settings(settings).await?))
}
pub async fn get_tab(State(service): State<ControlService>) -> Result<Json<TabSettings>> {
    Ok(Json(service.tab_settings().await?))
}

pub async fn update_tab(
    State(service): State<ControlService>,
    Json(settings): Json<TabSettings>,
) -> Result<Json<TabSettings>> {
    Ok(Json(service.set_tab_settings(settings).await?))
}

/// Scanning, planning and applying run on the blocking pool: they walk whole
/// directory trees and compact multi-gigabyte databases.
pub async fn scan_cursor_cleanup() -> Result<Json<Scan>> {
    Ok(Json(blocking(cursor_cleanup::scan()).await?))
}

pub async fn plan_cursor_cleanup(Json(request): Json<CleanupRequest>) -> Result<Json<Plan>> {
    Ok(Json(blocking(cursor_cleanup::plan(request)).await?))
}

pub async fn apply_cursor_cleanup(Json(request): Json<Plan>) -> Result<Json<Plan>> {
    Ok(Json(blocking(cursor_cleanup::apply(request)).await?))
}

async fn blocking<T: Send + 'static>(
    work: impl std::future::Future<Output = Result<T>> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(move || tokio::runtime::Handle::current().block_on(work))
        .await
        .map_err(|error| crate::Error::Store(format!("Cursor cleanup task failed: {error}")))?
}

pub async fn get_desktop(State(service): State<ControlService>) -> Result<Json<DesktopSettings>> {
    Ok(Json(service.desktop_settings().await?))
}

pub async fn update_desktop(
    State(service): State<ControlService>,
    Json(settings): Json<DesktopSettings>,
) -> Result<Json<DesktopSettings>> {
    service.set_desktop_settings(settings).await?;
    get_desktop(State(service)).await
}

/// Settings view for commit message generation. `mode` is the only destination
/// selector. `model_id`/`parameters` are meaningful only for `custom`; `direct`
/// persists them empty. Commit has no public endpoint, so the view carries no
/// `public_url`.
#[derive(Serialize)]
pub struct CommitSettingsView {
    pub mode: CommitMode,
    pub model_id: String,
    pub parameters: crate::model::SelectionParameters,
    pub prompt: String,
    pub prompt_locale: CommitPromptLocale,
    pub default_prompt: &'static str,
}

impl CommitSettingsView {
    fn new(settings: CommitSettings, default_locale: CommitPromptLocale) -> Self {
        Self {
            mode: settings.mode,
            model_id: settings.model_id,
            parameters: settings.parameters,
            prompt: settings.prompt,
            prompt_locale: settings.prompt_locale,
            default_prompt: default_locale.default_prompt(),
        }
    }
}

pub async fn get_commit(
    State(service): State<ControlService>,
    headers: HeaderMap,
) -> Result<Response> {
    let settings = service.commit_settings().await?;
    Ok((
        [(header::VARY, "Accept-Language")],
        Json(CommitSettingsView::new(
            settings,
            requested_commit_locale(&headers),
        )),
    )
        .into_response())
}

pub async fn update_commit(
    State(service): State<ControlService>,
    Json(settings): Json<CommitSettings>,
) -> Result<Json<CommitSettingsView>> {
    let saved = service.catalog().set_commit_settings(settings).await?;
    let default_locale = saved.prompt_locale;
    Ok(Json(CommitSettingsView::new(saved, default_locale)))
}

fn requested_commit_locale(headers: &HeaderMap) -> CommitPromptLocale {
    let Some(value) = headers
        .get(header::ACCEPT_LANGUAGE)
        .and_then(|value| value.to_str().ok())
    else {
        return CommitPromptLocale::EnUs;
    };
    let mut choices = value
        .split(',')
        .filter_map(|entry| {
            let mut parts = entry.trim().split(';');
            let language = parts.next()?.trim().to_ascii_lowercase();
            let mut quality = 1.0_f32;
            for parameter in parts {
                let (name, value) = parameter.trim().split_once('=')?;
                if name.trim().eq_ignore_ascii_case("q") {
                    quality = value.trim().parse().ok()?;
                }
            }
            let locale = if language == "zh" || language.starts_with("zh-") {
                CommitPromptLocale::ZhCn
            } else if language == "en" || language.starts_with("en-") || language == "*" {
                CommitPromptLocale::EnUs
            } else {
                return None;
            };
            (quality > 0.0 && quality <= 1.0).then_some((quality, locale))
        })
        .collect::<Vec<_>>();
    // Stable ordering preserves the client's preference for equal weights.
    choices.sort_by(|a, b| b.0.total_cmp(&a.0));
    choices
        .first()
        .map_or(CommitPromptLocale::EnUs, |(_, locale)| *locale)
}

#[cfg(test)]
#[path = "../tests/unit/control/settings.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/unit/control/ports.rs"]
mod ports;

#[cfg(test)]
#[path = "../tests/unit/control/settings_http.rs"]
mod settings_tests;

#[cfg(test)]
#[path = "../tests/unit/control/port_settings.rs"]
mod port_settings_tests;
