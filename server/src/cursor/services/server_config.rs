//! Serves the local server config and normalizes official transport responses.
//!
//! Contract:
//! - LocalMock/anonymous requests get exactly three fields — `config_version`,
//!   `http2_config` (`HTTP2_CONFIG_FORCE_ALL_DISABLED`) and
//!   `cli_sandbox_default_enabled` — and never reach Cursor.
//! - This is deliberately not an official config: every other
//!   `GetServerConfigResponse` field (model migrations, client version status,
//!   agent URL config, chat config, …) stays absent for a local account rather
//!   than being invented here.
//! - Official-form requests are forwarded. Successful responses keep the
//!   original protobuf wire fields, except `http2_config` is normalized to
//!   `HTTP2_CONFIG_FORCE_ALL_DISABLED`; non-2xx responses pass through unchanged.
use axum::{
    body::Body,
    extract::Extension,
    http::{header, HeaderValue, Request, Response, StatusCode},
};
use prost::Message;

use crate::{
    api::cursor::proxy,
    local_app::{self, CursorIdentity},
    Result,
};

const HTTP2_CONFIG_FORCE_ALL_DISABLED: i32 = 1;

#[derive(Clone, PartialEq, Message)]
struct ServerConfigResponse {
    #[prost(string, tag = "6")]
    config_version: String,
    #[prost(int32, tag = "7")]
    http2_config: i32,
    #[prost(bool, optional, tag = "28")]
    cli_sandbox_default_enabled: Option<bool>,
}

pub async fn get(
    Extension(upstream): Extension<proxy::CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    if local_app::cursor_identity(request.headers()) == CursorIdentity::Official {
        let response = proxy::forward_buffered(&upstream, request).await?;
        if !response.status.is_success() {
            return Ok(response.into_response());
        }
        let body = normalize_official_config(&response.body)?;
        return Ok(response.with_body(body.into()));
    }
    super::consume_local_request_body(request).await?;
    let payload = server_config().encode_to_vec();
    let mut response = Response::new(Body::from(payload));
    *response.status_mut() = StatusCode::OK;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/proto"),
    );
    Ok(response)
}

fn server_config() -> ServerConfigResponse {
    ServerConfigResponse {
        config_version: "cursor_byok_local_agent_v1".into(),
        http2_config: HTTP2_CONFIG_FORCE_ALL_DISABLED,
        cli_sandbox_default_enabled: Some(true),
    }
}

/// Rewrites only protobuf field 7. Every other field keeps its original key,
/// value and order, including fields unknown to this repository's proto.
fn normalize_official_config(payload: &[u8]) -> Result<Vec<u8>> {
    use prost::encoding::{decode_key, decode_varint, skip_field, DecodeContext, WireType};

    fn decode_error(error: prost::DecodeError) -> crate::Error {
        crate::Error::Protocol(format!(
            "cannot normalize official GetServerConfigResponse: {error}"
        ))
    }

    let mut remaining = payload;
    let mut normalized = Vec::with_capacity(payload.len() + 2);
    let mut found_http2_config = false;
    while !remaining.is_empty() {
        let field = remaining;
        let mut cursor = remaining;
        let (tag, wire_type) = decode_key(&mut cursor).map_err(decode_error)?;
        if tag == 7 {
            if wire_type != WireType::Varint {
                return Err(crate::Error::Protocol(
                    "cannot normalize official GetServerConfigResponse: http2_config is not a varint"
                        .into(),
                ));
            }
            decode_varint(&mut cursor).map_err(decode_error)?;
            normalized.extend_from_slice(&[0x38, HTTP2_CONFIG_FORCE_ALL_DISABLED as u8]);
            found_http2_config = true;
        } else {
            skip_field(wire_type, tag, &mut cursor, DecodeContext::default())
                .map_err(decode_error)?;
            normalized.extend_from_slice(&field[..field.len() - cursor.len()]);
        }
        remaining = &remaining[field.len() - cursor.len()..];
    }
    if !found_http2_config {
        normalized.extend_from_slice(&[0x38, HTTP2_CONFIG_FORCE_ALL_DISABLED as u8]);
    }
    Ok(normalized)
}

#[cfg(test)]
#[path = "../../tests/unit/cursor/services/server_config.rs"]
mod tests;
