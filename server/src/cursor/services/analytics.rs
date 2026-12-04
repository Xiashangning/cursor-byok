//! Implements Cursor analytics endpoints and event handling.
use axum::{
    body::{Body, Bytes},
    extract::Extension,
    http::{header, HeaderValue, Request, Response, StatusCode},
};
use bytes::{BufMut, BytesMut};
use prost::Message;
use serde_json::{json, Map, Value};

use crate::{
    api::cursor::proxy,
    local_app::{self, CursorIdentity},
    Error, Result,
};

pub const BOOTSTRAP_STATSIG_PATH: &str = "/aiserver.v1.AnalyticsService/BootstrapStatsig";
#[cfg(test)]
#[path = "../../tests/unit/cursor/services/analytics.rs"]
mod tests;

const AGENT_RETRIES_GATE: &str = "nal_agent_retries";
const LOCAL_RULE: &str = "local_enabled";

#[derive(Clone, PartialEq, Message)]
struct BootstrapStatsigResponse {
    #[prost(string, tag = "1")]
    config: String,
    #[prost(uint64, tag = "2")]
    generated_at_ms: u64,
}

pub async fn bootstrap_statsig(
    Extension(upstream): Extension<proxy::CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    if local_app::cursor_identity(request.headers()) == CursorIdentity::LocalMock {
        return local_refusal(request).await;
    }
    let response = proxy::forward_buffered(&upstream, request).await?;
    if !response.status.is_success() {
        tracing::warn!(status = %response.status, "Statsig upstream rejected bootstrap");
        return Ok(response.into_response());
    }
    patch_upstream(response)
}

// A local request carries no Cursor account credential. Forwarding it would
// leak the injected local token (or an anonymous request) to Cursor and still
// fetch official gates without a real account. A 501 is an explicit failure:
// the client keeps its bundled/cached gates instead of caching an empty success.
async fn local_refusal(request: Request<Body>) -> Result<Response<Body>> {
    let path = request.uri().path().to_owned();
    super::consume_local_request_body(request).await?;
    let mut response = Response::new(Body::from(format!(
        "BYOK local mock does not proxy Cursor analytics endpoint: {path}"
    )));
    *response.status_mut() = StatusCode::NOT_IMPLEMENTED;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    Ok(response)
}

fn patch_upstream(response: proxy::BufferedResponse) -> Result<Response<Body>> {
    let (framed, payload) = unary_payload(&response.body)
        .map_err(|error| Error::Provider(format!("invalid Statsig frame: {error}")))?;
    let mut message = BootstrapStatsigResponse::decode(payload)
        .map_err(|error| Error::Provider(format!("invalid Statsig protobuf: {error}")))?;
    let mut config = serde_json::from_str::<Value>(&message.config)
        .map_err(|error| Error::Provider(format!("invalid Statsig JSON: {error}")))?;
    if !config.is_object() {
        return Err(Error::Provider(
            "Statsig bootstrap config must be an object".into(),
        ));
    }
    if config.get("has_updates").and_then(Value::as_bool) == Some(false) {
        return Ok(response.into_response());
    }
    // An unknown hash scheme is valid upstream data; preserve its exact bytes
    // rather than inventing a key or rejecting the whole bootstrap.
    if statsig_key(&config, AGENT_RETRIES_GATE).is_none() {
        return Ok(response.into_response());
    }
    enable_agent_retries(&mut config)
        .map_err(|error| Error::Provider(format!("invalid Statsig config: {error}")))?;
    configure_renderer_subagents(&mut config)
        .map_err(|error| Error::Provider(format!("invalid Statsig config: {error}")))?;
    message.config = config.to_string();
    Ok(response.with_body(encode_unary(&message, framed)))
}

fn enable_agent_retries(config: &mut Value) -> Result<()> {
    set_gate(config, AGENT_RETRIES_GATE, true)
}

fn configure_renderer_subagents(config: &mut Value) -> Result<()> {
    // Renderer-owned Tasks retain the controllers used by native bubble and
    // background-row Stop. Host-mirrored children do not populate those maps.
    for (name, value) in [
        ("cursor_agent_host", false),
        ("agent_host_local_loop", false),
        ("nal_websocket_client", false),
        ("long_running_jobs", true),
        ("subagent_support_interrupt", true),
        ("desktop_bridge", true),
        ("agent_context_injection", true),
    ] {
        set_gate(config, name, value)?;
    }
    Ok(())
}

fn set_gate(config: &mut Value, name: &str, value: bool) -> Result<()> {
    let Some(gate_key) = statsig_key(config, name) else {
        return Ok(());
    };
    let root = config
        .as_object_mut()
        .ok_or_else(|| Error::Protocol("Statsig bootstrap config must be an object".into()))?;
    let gates = root
        .entry("feature_gates")
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or_else(|| Error::Protocol("Statsig feature_gates must be an object".into()))?;
    gates.insert(gate_key.clone(), gate(&gate_key, value));
    Ok(())
}

fn statsig_key(config: &Value, name: &str) -> Option<String> {
    match config.get("hash_used").and_then(Value::as_str) {
        Some("djb2") => Some(djb2(name)),
        Some("none") | None => Some(name.to_owned()),
        Some(_) => None,
    }
}

fn djb2(value: &str) -> String {
    value
        .encode_utf16()
        .fold(0_u32, |hash, character| {
            hash.wrapping_mul(31).wrapping_add(u32::from(character))
        })
        .to_string()
}

fn gate(name: &str, value: bool) -> Value {
    json!({
        "name": name,
        "value": value,
        "rule_id": LOCAL_RULE,
        "ruleID": LOCAL_RULE,
        "group_name": LOCAL_RULE,
        "groupName": LOCAL_RULE,
        "secondary_exposures": [],
        "secondaryExposures": [],
        "undelegated_secondary_exposures": [],
        "undelegatedSecondaryExposures": [],
        "is_device_based": false,
        "isDeviceBased": false,
        "id_type": "userID",
        "idType": "userID"
    })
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
        return Err(Error::Protocol(format!(
            "cannot patch compressed or terminal Statsig frame: flags={flags}"
        )));
    }
    Ok((true, &body[5..]))
}

fn encode_unary(message: &impl Message, framed: bool) -> Bytes {
    let payload = message.encode_to_vec();
    if !framed {
        return Bytes::from(payload);
    }
    let mut output = BytesMut::with_capacity(5 + payload.len());
    output.put_u8(0);
    output.put_u32(payload.len() as u32);
    output.extend_from_slice(&payload);
    output.freeze()
}
