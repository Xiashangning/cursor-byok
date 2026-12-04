//! Routes Cursor metadata calls according to the supplied authentication token.
use axum::{
    body::Body,
    extract::{Extension, Request},
    http::{header, HeaderValue, Response, StatusCode},
};
use prost::Message;

use crate::{
    api::cursor::proxy::{self, CursorProxy},
    cursor::protocol::proto::localmock::agent::v1 as agent,
    local_app, Result,
};

use super::consume_local_request_body;

#[derive(Clone, Copy, PartialEq, Message)]
struct EmptyResponse {}

#[derive(Clone, Copy, PartialEq, Message)]
struct GetUserPrivacyModeResponse {
    #[prost(int32, tag = "1")]
    privacy_mode: i32,
}

#[derive(Clone, Copy, PartialEq, Message)]
struct IsTerminalFinishedResponseV2 {
    #[prost(bool, tag = "1")]
    is_finished: bool,
    #[prost(int32, optional, tag = "2")]
    ended_reason: Option<i32>,
    #[prost(int32, optional, tag = "3")]
    exit_code: Option<i32>,
    #[prost(bool, tag = "4")]
    is_hanging: bool,
}

#[derive(Clone, Copy, PartialEq, Message)]
struct ServerTimeResponse {
    #[prost(double, tag = "1")]
    receive_timestamp: f64,
    #[prost(double, tag = "2")]
    transmit_timestamp: f64,
}

pub async fn available_docs(
    Extension(proxy): Extension<CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    route(&proxy, request, EmptyResponse {}).await
}

pub async fn effective_user_plugins(
    Extension(proxy): Extension<CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    route(&proxy, request, EmptyResponse {}).await
}

/// Local BYOK never persists conversation content on Cursor's servers. This is
/// a product policy for both identities, not an official account entitlement.
pub async fn user_privacy_mode(request: Request<Body>) -> Result<Response<Body>> {
    local(
        request,
        GetUserPrivacyModeResponse {
            // PRIVACY_MODE_NO_STORAGE.
            privacy_mode: 1,
        },
    )
    .await
}

// The built-in local BYOK identity has no Cursor organization. Real account
// tokens must still fetch repository policies from Cursor rather than losing them.
pub async fn team_configuration(
    Extension(proxy): Extension<CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    route(&proxy, request, EmptyResponse {}).await
}

/// There is no team administration boundary in the local-only product.
pub async fn team_admin_settings(request: Request<Body>) -> Result<Response<Body>> {
    local_empty(request).await
}

pub async fn update_conversation_metadata(
    Extension(proxy): Extension<CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    route(
        &proxy,
        request,
        agent::UpdateConversationMetadataResponse {},
    )
    .await
}

pub async fn notify_conversation_clone(
    Extension(proxy): Extension<CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    route(&proxy, request, agent::NotifyConversationCloneResponse {}).await
}

pub async fn update_vscode_profile(
    Extension(proxy): Extension<CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    route(&proxy, request, EmptyResponse {}).await
}

pub async fn name_tab(
    Extension(proxy): Extension<CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    if local_app::cursor_identity(request.headers()) == local_app::CursorIdentity::Official {
        return proxy::forward(Extension(proxy), request).await;
    }
    unsupported(request).await
}

pub async fn is_terminal_finished_v2(
    Extension(proxy): Extension<CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    route(
        &proxy,
        request,
        IsTerminalFinishedResponseV2 {
            is_finished: false,
            ended_reason: None,
            exit_code: None,
            is_hanging: false,
        },
    )
    .await
}

pub async fn server_time(
    Extension(proxy): Extension<CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let receive_timestamp = unix_seconds();
    if local_app::cursor_identity(request.headers()) == local_app::CursorIdentity::Official {
        return proxy::forward(Extension(proxy), request).await;
    }
    consume_local_request_body(request).await?;
    Ok(proto(ServerTimeResponse {
        receive_timestamp,
        transmit_timestamp: unix_seconds(),
    }))
}

/// Metrics that have no local sink are acknowledged for both identities.
pub async fn local_empty(request: Request<Body>) -> Result<Response<Body>> {
    local(request, EmptyResponse {}).await
}

/// Sharing, media upload URLs, and queue position require services that BYOK
/// does not provide. Refuse before any upstream request instead of inventing
/// URLs, queue state, or a successful remote side effect.
pub async fn unsupported(request: Request<Body>) -> Result<Response<Body>> {
    let path = request.uri().path().to_owned();
    consume_local_request_body(request).await?;
    let mut response = Response::new(Body::from(format!(
        "BYOK does not support Cursor endpoint: {path}"
    )));
    *response.status_mut() = StatusCode::NOT_IMPLEMENTED;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    Ok(response)
}

async fn route<M: Message>(
    proxy: &CursorProxy,
    request: Request<Body>,
    mock: M,
) -> Result<Response<Body>> {
    if local_app::cursor_identity(request.headers()) == local_app::CursorIdentity::Official {
        return proxy::forward(Extension(proxy.clone()), request).await;
    }
    local(request, mock).await
}

async fn local<M: Message>(request: Request<Body>, response: M) -> Result<Response<Body>> {
    consume_local_request_body(request).await?;
    Ok(proto(response))
}

fn unix_seconds() -> f64 {
    chrono::Utc::now().timestamp_micros() as f64 / 1_000_000.0
}

fn proto(message: impl Message) -> Response<Body> {
    let body = message.encode_to_vec();
    let length = body.len();
    let mut response = Response::new(Body::from(body));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/proto"),
    );
    response.headers_mut().insert(
        header::CONTENT_LENGTH,
        HeaderValue::from_str(&length.to_string()).expect("body length is valid"),
    );
    response
}

#[cfg(test)]
#[path = "../../tests/unit/cursor/services/compatibility.rs"]
mod tests;
