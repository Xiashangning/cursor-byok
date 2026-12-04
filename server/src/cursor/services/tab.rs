//! Implements Cursor tab metadata services.
use axum::{
    body::Body,
    extract::{Extension, State},
    http::{Request, Response},
    routing::post,
    Router,
};

use crate::{api::cursor::proxy, cursor::transport::TransportRegistry, store::TabMode, Result};

pub const TAB_PATHS: [&str; 15] = [
    "/aiserver.v1.AiService/StreamCpp",
    "/aiserver.v1.AiService/StreamNextCursorPrediction",
    "/aiserver.v1.AiService/GetCppEditClassification",
    "/aiserver.v1.AiService/RefreshTabContext",
    "/aiserver.v1.AiService/CppConfig",
    "/aiserver.v1.AiService/CppEditHistoryStatus",
    "/aiserver.v1.AiService/CppAppend",
    "/aiserver.v1.AiService/CppEditHistoryAppend",
    "/aiserver.v1.AiService/WriteGitBranchName",
    "/aiserver.v1.CppService/AvailableModels",
    "/aiserver.v1.CppService/RecordCppFate",
    "/aiserver.v1.FileSyncService/FSSyncFile",
    "/aiserver.v1.FileSyncService/FSIsEnabledForUser",
    "/aiserver.v1.FileSyncService/FSConfig",
    "/aiserver.v1.FileSyncService/FSUploadFile",
];

pub fn is_tab_path(path: &str) -> bool {
    TAB_PATHS.contains(&path)
}

pub fn router() -> Router<TransportRegistry> {
    TAB_PATHS.into_iter().fold(Router::new(), |router, path| {
        router.route(path, post(forward))
    })
}

async fn forward(
    State(registry): State<TransportRegistry>,
    Extension(upstream): Extension<proxy::CursorProxy>,
    mut request: Request<Body>,
) -> Result<Response<Body>> {
    let settings = registry.store().tab_settings().await?;
    // Custom relays to the user address; Direct forwards to the Cursor upstream.
    // TAB settings never reach Commit.
    let service_url = match settings.mode {
        TabMode::Direct => None,
        TabMode::Custom => Some(settings.address),
    };
    match service_url {
        Some(service_url) => {
            remove_client_credentials(request.headers_mut());
            proxy::forward_to_service(&upstream, request, &service_url).await
        }
        None => proxy::forward(Extension(upstream), request).await,
    }
}

/// Neither the fixed public service nor a user TAB address is the owner of the
/// Cursor account credentials the client attaches to TAB RPCs. A TAB relay
/// authenticates with its own token, so only the request content is forwarded.
fn remove_client_credentials(headers: &mut axum::http::HeaderMap) {
    headers.remove(axum::http::header::AUTHORIZATION);
    headers.remove(axum::http::header::COOKIE);
    headers.remove("x-cursor-checksum");
}
