//! Control HTTP router: API routes, console assets, and request auth.
mod app_api;
mod auth;
mod calls;
mod connectivity;
mod discovery;
mod harness;
mod models;
mod overview;
mod plugins;
mod service;
mod settings;
#[cfg(test)]
#[path = "../tests/unit/control/test_support.rs"]
pub(super) mod test_support;

use axum::{
    body::{to_bytes, Body},
    extract::State,
    http::{header, Request, Response, StatusCode},
    routing::{any, get, post, put},
    Router,
};
use tower_http::services::ServeDir;
use url::Url;

pub(crate) use auth::{require, require_access, PeerAddr};
pub use auth::{require_local, AccessToken, AccessTokenSource};
pub use connectivity::ModelConnectivityResult;
pub use discovery::{DiscoveredModels, ModelDiscoveryInput};
pub use service::{
    AccessTokenView, CallDetail, ControlService, ObservabilitySettings, StorageCleanup,
    StorageStatistics,
};

pub fn web_router(service: ControlService, assets: impl AsRef<std::path::Path>) -> Router {
    Router::new()
        .nest_service(
            "/__byok-api__",
            ServeDir::new(assets).append_index_html_on_directories(true),
        )
        .merge(api_router(service))
}

pub fn proxy_web_router(service: ControlService, target: Url) -> Router {
    frontend_proxy_router(target).merge(api_router(service))
}

fn frontend_proxy_router(target: Url) -> Router {
    let state = FrontendProxy {
        client: reqwest::Client::new(),
        target: target.as_str().trim_end_matches('/').to_string(),
    };
    Router::new()
        .route("/__byok-api__/", any(proxy_frontend))
        .route("/__byok-api__/{*path}", any(proxy_frontend))
        .with_state(state)
}

#[derive(Clone)]
struct FrontendProxy {
    client: reqwest::Client,
    target: String,
}

async fn proxy_frontend(
    State(proxy): State<FrontendProxy>,
    request: Request<Body>,
) -> Response<Body> {
    let (parts, body) = request.into_parts();
    let path = parts
        .uri
        .path_and_query()
        .map(|value| value.as_str())
        .unwrap_or("/__byok-api__/");
    let mut upstream = proxy
        .client
        .request(parts.method, format!("{}{path}", proxy.target));
    for (name, value) in &parts.headers {
        if name != header::HOST && name != header::CONNECTION {
            upstream = upstream.header(name, value);
        }
    }
    let body = match to_bytes(body, 64 * 1024 * 1024).await {
        Ok(body) => body,
        Err(error) => return proxy_error(error),
    };
    let upstream = match upstream.body(body).send().await {
        Ok(response) => response,
        Err(error) => return proxy_error(error),
    };
    let status = upstream.status();
    let headers = upstream.headers().clone();
    let body = match upstream.bytes().await {
        Ok(body) => body,
        Err(error) => return proxy_error(error),
    };
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = status;
    for (name, value) in &headers {
        if name != header::CONNECTION
            && name != header::TRANSFER_ENCODING
            && name != header::CONTENT_LENGTH
        {
            response.headers_mut().insert(name, value.clone());
        }
    }
    response
}

fn proxy_error(error: impl std::fmt::Display) -> Response<Body> {
    tracing::warn!(%error, "frontend development proxy failed");
    Response::builder()
        .status(StatusCode::BAD_GATEWAY)
        .body(Body::from("frontend development server is unavailable"))
        .expect("static proxy error response")
}

pub fn api_router(service: ControlService) -> Router {
    let api = Router::new()
        .route(
            "/__byok-api__/api/models",
            get(models::list).post(models::create),
        )
        .route(
            "/__byok-api__/api/models/defaults",
            get(models::defaults),
        )
        .route("/__byok-api__/api/models/batch", put(models::update_batch))
        .route("/__byok-api__/api/models/discover", post(models::discover))
        .route("/__byok-api__/api/models/order", put(models::reorder))
        .route(
            "/__byok-api__/api/models/{model_hash}/duplicate",
            post(models::duplicate),
        )
        .route("/__byok-api__/api/overview", get(overview::get))
        .route(
            "/__byok-api__/api/models/{model_hash}",
            axum::routing::delete(models::remove),
        )
        .route(
            "/__byok-api__/api/models/{model_hash}/test/{test_id}",
            post(models::test).delete(models::cancel),
        )
        .route("/__byok-api__/api/llm-calls", get(calls::list))
        .route("/__byok-api__/api/llm-calls/{call_id}", get(calls::detail))
        .route("/__byok-api__/api/plugins", get(plugins::list))
        .route("/__byok-api__/api/plugins/install", post(plugins::install))
        .route(
            "/__byok-api__/api/plugins/disabled-models",
            get(plugins::get_disabled_models).put(plugins::set_disabled_models),
        )
        .route(
            "/__byok-api__/api/plugins/model-overrides",
            put(plugins::set_model_override),
        )
        .route(
            "/__byok-api__/api/plugins/disabled-accounts",
            get(plugins::get_disabled_accounts).put(plugins::set_disabled_accounts),
        )
        .route(
            "/__byok-api__/api/plugins/runtime",
            get(plugins::runtime_status)
                .post(plugins::initialize_runtime)
                .delete(plugins::cancel_runtime_initialization),
        )
        .route(
            "/__byok-api__/api/plugins/oauth/{session_id}/poll",
            post(plugins::oauth_poll),
        )
        .route(
            "/__byok-api__/api/plugins/{plugin_id}/data",
            axum::routing::delete(plugins::clear_data),
        )
        .route(
            "/__byok-api__/api/plugins/{plugin_id}/resources/{resource_type}/add/{method_id}/begin",
            post(plugins::oauth_begin),
        )
        .route(
            "/__byok-api__/api/plugins/{plugin_id}/resources/{resource_type}/import",
            post(plugins::import),
        )
        .route(
            "/__byok-api__/api/plugins/{plugin_id}/resources/{resource_type}/export",
            get(plugins::export_resources),
        )
        .route(
            "/__byok-api__/api/plugins/{plugin_id}/resources/{resource_type}/{resource_id}",
            axum::routing::delete(plugins::delete_resource),
        )
        .route(
            "/__byok-api__/api/plugins/{plugin_id}/resources/{resource_type}/{resource_id}/actions/{action_id}",
            post(plugins::action),
        )
        .route(
            "/__byok-api__/api/plugins/{plugin_id}/resources/{resource_type}/{resource_id}/refresh",
            post(plugins::refresh_resource),
        )
        .route(
            "/__byok-api__/api/plugins/{plugin_id}/providers/{provider_id}/models/sync",
            post(plugins::sync_models),
        )
        .route(
            "/__byok-api__/api/settings/observability",
            get(settings::get).put(settings::update),
        )
        .route(
            "/__byok-api__/api/settings/ports",
            get(settings::get_ports).patch(settings::update_ports),
        )
        .route(
            "/__byok-api__/api/settings/storage/statistics",
            get(settings::get_storage),
        )
        .route(
            "/__byok-api__/api/settings/storage/cleanup",
            post(settings::clean_storage),
        )
        .route(
            "/__byok-api__/api/settings/proxy",
            get(settings::get_proxy).put(settings::update_proxy),
        )
        .route(
            "/__byok-api__/api/settings/tab",
            get(settings::get_tab).put(settings::update_tab),
        )
        .route(
            "/__byok-api__/api/settings/image-generation",
            get(settings::get_image_generation).put(settings::update_image_generation),
        )
        .route(
            "/__byok-api__/api/cursor/cleanup/scan",
            get(settings::scan_cursor_cleanup),
        )
        .route(
            "/__byok-api__/api/cursor/cleanup/plan",
            post(settings::plan_cursor_cleanup),
        )
        .route(
            "/__byok-api__/api/cursor/cleanup/apply",
            post(settings::apply_cursor_cleanup),
        )
        .route(
            "/__byok-api__/api/settings/desktop",
            get(settings::get_desktop).put(settings::update_desktop),
        )
        .route(
            "/__byok-api__/api/settings/commit",
            get(settings::get_commit).put(settings::update_commit),
        )
        .route(
            "/__byok-api__/api/settings/access-token",
            get(settings::get_access_token),
        )
        .route(
            "/__byok-api__/api/settings/access-token/regenerate",
            post(settings::regenerate_access_token),
        )
        .route(
            "/__byok-api__/api/settings/app-api",
            get(settings::get_app_api).put(settings::update_app_api),
        )
        .route(
            "/__byok-api__/api/harness/cursor/status",
            get(harness::status),
        )
        .route(
            "/__byok-api__/api/harness/cursor/ca/initialize",
            post(harness::initialize_ca),
        )
        .route(
            "/__byok-api__/api/harness/cursor/enabled",
            put(harness::set_enabled),
        )
        .route("/__byok-api__/api/settings/proxy/replace", post(settings::replace_proxy))
        .route("/__byok-api__/api/harness/cursor/ca/rebuild", post(harness::rebuild_ca))
        .with_state(service.clone());
    // 本机 Agent 管理入口(/byok/app/v1);与内部管理路由共用下方的访问令牌鉴权。
    app_api::attach(service.clone(), api)
        // 鉴权只约束 API;静态控制台页面保持可直接打开,由页面引导输入令牌。
        .layer(axum::middleware::from_fn_with_state(
            service.access_token().clone(),
            auth::require,
        ))
}
