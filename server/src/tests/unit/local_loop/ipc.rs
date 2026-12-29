//! Framing, envelope, nested validation, queue, correlation, handshake, and EOF tests.
//! The schema mirrors `support/cursor-local-loop/bridge/protocol.cjs`.

use std::{collections::BTreeSet, time::Duration};

use serde_json::{json, Map, Value};
use tokio::io::{duplex, AsyncWriteExt};

use super::*;

fn common(kind: &str) -> Map<String, Value> {
    let mut map = Map::new();
    map.insert("protocol_version".into(), json!(2));
    map.insert("type".into(), json!(kind));
    map.insert(
        "lifecycle_id".into(),
        json!("22222222-2222-4222-8222-222222222222"),
    );
    map
}

const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn hello_payload() -> Value {
    let mut map = common("hello");
    for (key, value) in [
        ("client_version", "3.27.22"),
        ("target", "darwin-arm64"),
        ("storage_dir", "/tmp/storage"),
        ("data_dir", "/tmp/data"),
        ("model_catalog_version", "models-1"),
        ("node_version", "26.14.0"),
        ("runtime_sha256", SHA),
        ("manifest_sha256", SHA),
    ] {
        map.insert(key.into(), json!(value));
    }
    Value::Object(map)
}

fn hello_ready_payload() -> Value {
    let mut map = common("hello_ready");
    map.insert("client_version".into(), json!("3.27.22"));
    map.insert("target".into(), json!("darwin-arm64"));
    map.insert("manifest_sha256".into(), json!(SHA));
    Value::Object(map)
}

fn run_request_payload() -> Value {
    let mut map = common("run_request");
    map.insert("correlation_id".into(), json!(1));
    map.insert("request_id".into(), json!("request-1"));
    map.insert("session_id".into(), json!("session-1"));
    map.insert("turn_id".into(), json!("turn-1"));
    map.insert("data_base64".into(), json!(""));
    map.insert(
        "model_selection".into(),
        json!({"kind": "local", "id": "model-a", "parameters": {}}),
    );
    map.insert("model_config_fingerprint".into(), json!(SHA));
    map.insert(
        "conversation_identity".into(),
        json!({"subagent_kind": null, "parent_conversation_id": null, "parent_tool_call_id": null}),
    );
    map.insert("workspace_override".into(), Value::Null);
    map.insert("switch_revision".into(), Value::Null);
    map.insert("generate_image_enabled".into(), json!(false));
    Value::Object(map)
}

fn turn_end_payload(outcome: &str, reason: &str, drain: Value, error: Value) -> Value {
    let mut map = common("turn_end");
    map.insert("request_id".into(), json!("request-1"));
    map.insert("session_id".into(), json!("session-1"));
    map.insert("turn_id".into(), json!("turn-1"));
    map.insert("event_id".into(), json!("1"));
    map.insert("outcome".into(), json!(outcome));
    map.insert("reason".into(), json!(reason));
    map.insert("drain".into(), drain);
    map.insert("usage".into(), Value::Null);
    map.insert("error".into(), error);
    Value::Object(map)
}

fn drained() -> Value {
    json!({"status": "drained", "pending_exec_ids": []})
}

fn error_payload() -> Value {
    let mut map = common("error");
    map.insert("code".into(), json!("protocol-error"));
    map.insert("message".into(), json!("bad"));
    map.insert("retry".into(), json!("never"));
    Value::Object(map)
}

fn raw_wire(value: Value) -> Vec<u8> {
    let body = serde_json::to_vec(&value).unwrap();
    let mut wire = Vec::with_capacity(body.len() + 4);
    wire.extend_from_slice(&(body.len() as u32).to_be_bytes());
    wire.extend_from_slice(&body);
    wire
}

fn blob_frame(hash: &str, bytes: &[u8]) -> OutboundFrame {
    OutboundFrame::new(FrameType::CheckpointBlob, "l")
        .value("correlation_id", json!(1))
        .string("hash", hash.to_owned())
        .binary(bytes.to_vec())
}

#[test]
fn constants_match_the_frozen_contract() {
    assert_eq!(BINARY_MAX, 67_108_864);
    assert_eq!(BASE64_MAX, 89_478_488);
    assert_eq!(ENVELOPE_MAX, 65_536);
    assert_eq!(MAX_FRAME_BYTES, 89_544_024);
    assert_eq!(MAX_WIRE_BYTES, 89_544_028);
    assert_eq!(QUEUE_MAX_FRAMES, 64);
    assert_eq!(QUEUE_MAX_BYTES, 100_663_296);
    assert_eq!(RESPONSE_MAP_MAX, 256);
    assert_eq!(MAX_EVENT_ID, 9_007_199_254_740_991);
}

#[test]
fn binary_round_trip_preserves_bytes_and_unicode() {
    let bytes: Vec<u8> = (0..=255).collect();
    let wire = blob_frame(SHA, &bytes).encode().unwrap();
    let frame = decode_frame(&wire, Direction::RustToNode).unwrap();
    assert_eq!(frame.kind(), FrameType::CheckpointBlob);
    assert_eq!(frame.binary(), Some(bytes.as_slice()));
    assert_eq!(frame.u64("correlation_id"), Some(1));
    assert_eq!(frame.wire_bytes(), wire.len());

    let text = OutboundFrame::new(FrameType::Shutdown, "l")
        .value("correlation_id", json!(1))
        .value("reason", json!({"code": "shutdown", "message": "模型"}));
    let frame = decode_frame(&text.encode().unwrap(), Direction::RustToNode).unwrap();
    assert_eq!(frame.field("reason").unwrap()["message"], json!("模型"));
}

fn padding_frame(padding: usize, bytes: &[u8]) -> OutboundFrame {
    OutboundFrame::new(FrameType::RunRequest, "l")
        .value("correlation_id", json!(1))
        .string("request_id", "r")
        .string("session_id", "s")
        .string("turn_id", "t")
        .value(
            "model_selection",
            json!({"kind": "local", "id": "m", "parameters": {"padding": "x".repeat(padding)}}),
        )
        .string("model_config_fingerprint", SHA)
        .value(
            "conversation_identity",
            json!({"subagent_kind": null, "parent_conversation_id": null, "parent_tool_call_id": null}),
        )
        .value("workspace_override", Value::Null)
        .value("switch_revision", Value::Null)
        .value("generate_image_enabled", json!(false))
        .binary(bytes.to_vec())
}

#[test]
fn encoder_and_decoder_share_the_envelope_boundary() {
    let mut padding = 0;
    let wire = loop {
        let wire = padding_frame(padding, &[]).encode().unwrap();
        let body = wire.len() - 4;
        if body == ENVELOPE_MAX {
            break wire;
        }
        assert!(body < ENVELOPE_MAX);
        padding += ENVELOPE_MAX - body;
    };
    assert_eq!(wire.len() - 4, ENVELOPE_MAX);
    assert_eq!(
        decode_frame(&wire, Direction::RustToNode)
            .unwrap()
            .field("model_selection")
            .unwrap()["parameters"]["padding"]
            .as_str()
            .unwrap()
            .len(),
        padding
    );
    assert_eq!(
        padding_frame(padding + 1, &[]).encode().unwrap_err(),
        Error::FrameTooLarge
    );
}

#[test]
fn binary_envelope_boundary_is_also_exact() {
    let text_len = STANDARD.encode([0u8]).len();
    let mut padding = 0;
    let wire = loop {
        let wire = padding_frame(padding, &[0]).encode().unwrap();
        let envelope = wire.len() - 4 - text_len;
        if envelope == ENVELOPE_MAX {
            break wire;
        }
        assert!(envelope < ENVELOPE_MAX);
        padding += ENVELOPE_MAX - envelope;
    };
    assert_eq!(wire.len() - 4 - text_len, ENVELOPE_MAX);
    assert_eq!(
        decode_frame(&wire, Direction::RustToNode).unwrap().binary(),
        Some([0u8].as_slice())
    );
    assert_eq!(
        padding_frame(padding + 1, &[0]).encode().unwrap_err(),
        Error::FrameTooLarge
    );
}

#[tokio::test]
async fn declared_oversize_is_rejected_before_body_allocation() {
    let oversized = (MAX_FRAME_BYTES + 1) as u32;
    assert_eq!(
        decode_frame(&oversized.to_be_bytes(), Direction::NodeToRust).unwrap_err(),
        Error::FrameTooLarge
    );
    let (mut writer, reader) = duplex(64);
    writer.write_all(&oversized.to_be_bytes()).await.unwrap();
    let mut frames = FrameReader::new(reader);
    assert_eq!(
        frames.read(Direction::NodeToRust).await.unwrap_err(),
        Error::FrameTooLarge
    );
}

#[tokio::test]
async fn half_frame_eof_and_trailing_bytes_are_distinct() {
    let wire = OutboundFrame::new(FrameType::Shutdown, "l")
        .value("correlation_id", json!(1))
        .value("reason", json!({"code": "shutdown", "message": "done"}))
        .encode()
        .unwrap();
    for partial in [&wire[..1], &wire[..wire.len() - 1]] {
        assert_eq!(
            decode_frame(partial, Direction::RustToNode).unwrap_err(),
            Error::Eof
        );
    }
    let mut trailing = wire.clone();
    trailing.push(b'x');
    assert_eq!(
        decode_frame(&trailing, Direction::RustToNode).unwrap_err(),
        Error::FrameDecode
    );
    assert_eq!(
        decode_frame(&[0, 0, 0, 0], Direction::RustToNode).unwrap_err(),
        Error::FrameDecode
    );

    let (mut writer, reader) = duplex(128);
    writer.write_all(&wire[..wire.len() - 1]).await.unwrap();
    drop(writer);
    let mut frames = FrameReader::new(reader);
    assert_eq!(
        frames.read(Direction::RustToNode).await.unwrap_err(),
        Error::HalfFrame
    );

    let (writer, reader) = duplex(8);
    drop(writer);
    let mut frames = FrameReader::new(reader);
    assert_eq!(
        frames.read(Direction::RustToNode).await.unwrap_err(),
        Error::Eof
    );
}

#[test]
fn noncanonical_base64_scalar_json_and_wrong_types_are_rejected() {
    let mut value = common("checkpoint_blob");
    value.insert("correlation_id".into(), json!(1));
    value.insert("hash".into(), json!(SHA));
    value.insert("data_base64".into(), json!("AA==\n"));
    assert_eq!(
        decode_frame(&raw_wire(Value::Object(value)), Direction::RustToNode).unwrap_err(),
        Error::FrameDecode
    );

    let scalar = b"1";
    let mut wire = Vec::from((scalar.len() as u32).to_be_bytes());
    wire.extend_from_slice(scalar);
    assert_eq!(
        decode_frame(&wire, Direction::RustToNode).unwrap_err(),
        Error::FrameDecode
    );

    let mut value = common("checkpoint_blob");
    value.insert("correlation_id".into(), json!(1));
    value.insert("hash".into(), json!(SHA));
    value.insert("data_base64".into(), json!("AB=="));
    assert_eq!(
        decode_frame(&raw_wire(Value::Object(value)), Direction::RustToNode).unwrap_err(),
        Error::FrameDecode
    );
}

#[tokio::test]
async fn node_stdout_pollution_is_fatal_but_a_clean_eof_is_not() {
    let (mut writer, reader) = duplex(128);
    writer.write_all(b"console.log('pollution')").await.unwrap();
    drop(writer);
    let mut frames = FrameReader::new(reader);
    assert_eq!(
        read_node_frame(&mut frames).await.unwrap_err(),
        Error::StdoutProtocol
    );

    let (writer, reader) = duplex(8);
    drop(writer);
    let mut frames = FrameReader::new(reader);
    assert_eq!(read_node_frame(&mut frames).await.unwrap_err(), Error::Eof);
}

#[test]
fn envelope_rejects_unknown_missing_extra_and_wrong_direction() {
    assert_eq!(
        validate_envelope(&Value::Object(common("not-a-frame")), Direction::RustToNode)
            .unwrap_err(),
        Error::UnknownFrame
    );
    assert_eq!(
        validate_envelope(&hello_payload(), Direction::NodeToRust).unwrap_err(),
        Error::UnknownFrame
    );
    let mut missing = common("hello");
    missing.insert("client_version".into(), json!("3.27.22"));
    assert_eq!(
        validate_envelope(&Value::Object(missing), Direction::RustToNode).unwrap_err(),
        Error::FrameDecode
    );
    let mut extra = hello_payload();
    extra["unexpected"] = json!(true);
    assert_eq!(
        validate_envelope(&extra, Direction::RustToNode).unwrap_err(),
        Error::FrameDecode
    );
    for version in [json!(true), json!(1), json!("2")] {
        let mut value = hello_payload();
        value["protocol_version"] = version;
        assert_eq!(
            validate_envelope(&value, Direction::RustToNode).unwrap_err(),
            Error::FrameDecode
        );
    }
    assert!(validate_envelope(&hello_payload(), Direction::RustToNode).is_ok());
    assert!(validate_envelope(&hello_ready_payload(), Direction::NodeToRust).is_ok());
    let mut extra_ready = hello_ready_payload();
    extra_ready["storage_dir"] = json!("/tmp/storage");
    assert_eq!(
        validate_envelope(&extra_ready, Direction::NodeToRust).unwrap_err(),
        Error::FrameDecode
    );
}

#[test]
fn envelope_rejects_null_and_wrong_scalar_types() {
    let mut null_selection = run_request_payload();
    null_selection["model_selection"] = Value::Null;
    assert_eq!(
        validate_envelope(&null_selection, Direction::RustToNode).unwrap_err(),
        Error::FrameDecode
    );
    let mut null_bytes = run_request_payload();
    null_bytes["data_base64"] = Value::Null;
    assert_eq!(
        validate_envelope(&null_bytes, Direction::RustToNode).unwrap_err(),
        Error::FrameDecode
    );
    for request_id in [json!(""), json!("a\0b"), json!("x".repeat(513))] {
        let mut value = run_request_payload();
        value["request_id"] = request_id;
        assert_eq!(
            validate_envelope(&value, Direction::RustToNode).unwrap_err(),
            Error::FrameDecode
        );
    }
    for correlation in [json!(0), json!(u32::MAX as u64 + 1), json!(true)] {
        let mut value = common("checkpoint_blob");
        value.insert("correlation_id".into(), correlation);
        value.insert("hash".into(), json!(SHA));
        value.insert("data_base64".into(), json!(""));
        assert_eq!(
            validate_envelope(&Value::Object(value), Direction::RustToNode).unwrap_err(),
            Error::FrameDecode
        );
    }
    let mut switch = run_request_payload();
    switch["switch_revision"] = json!(0);
    assert_eq!(
        validate_envelope(&switch, Direction::RustToNode).unwrap_err(),
        Error::FrameDecode
    );
    let mut image_enabled = run_request_payload();
    image_enabled["generate_image_enabled"] = json!(1);
    assert_eq!(
        validate_envelope(&image_enabled, Direction::RustToNode).unwrap_err(),
        Error::FrameDecode
    );
    let mut uppercase = run_request_payload();
    uppercase["model_config_fingerprint"] = json!(SHA.to_uppercase());
    assert_eq!(
        validate_envelope(&uppercase, Direction::RustToNode).unwrap_err(),
        Error::FrameDecode
    );
}

#[test]
fn nested_objects_and_frame_cross_checks_are_exact() {
    let mut partial_identity = run_request_payload();
    partial_identity["conversation_identity"] = json!({"subagent_kind": "task", "parent_conversation_id": null, "parent_tool_call_id": null});
    assert_eq!(
        validate_envelope(&partial_identity, Direction::RustToNode).unwrap_err(),
        Error::FrameDecode
    );

    let mut bad_workspace = run_request_payload();
    bad_workspace["workspace_override"] =
        json!({"repo_root": "/r", "worktree_path": "/w", "branch": "b", "base_commit": "c"});
    assert_eq!(
        validate_envelope(&bad_workspace, Direction::RustToNode).unwrap_err(),
        Error::FrameDecode
    );

    let mut official = run_request_payload();
    official["model_selection"] = json!({"kind": "official", "model": "m"});
    assert_eq!(
        validate_envelope(&official, Direction::RustToNode).unwrap_err(),
        Error::Protocol("local-loop frames require a local model selection")
    );

    let bridge_error = json!({"code": "protocol-error", "message": "x", "retry": "never"});
    let mut completed_with_error =
        turn_end_payload("completed", "completed", drained(), bridge_error.clone());
    assert_eq!(
        validate_envelope(&completed_with_error, Direction::NodeToRust).unwrap_err(),
        Error::FrameDecode
    );
    let cancelled_without_error = turn_end_payload("cancelled", "user", drained(), Value::Null);
    assert_eq!(
        validate_envelope(&cancelled_without_error, Direction::NodeToRust).unwrap_err(),
        Error::FrameDecode
    );
    let bad_reason = turn_end_payload("completed", "user", drained(), Value::Null);
    assert_eq!(
        validate_envelope(&bad_reason, Direction::NodeToRust).unwrap_err(),
        Error::FrameDecode
    );
    let bad_drain = turn_end_payload(
        "completed",
        "completed",
        json!({"status": "timeout", "pending_exec_ids": []}),
        Value::Null,
    );
    assert_eq!(
        validate_envelope(&bad_drain, Direction::NodeToRust).unwrap_err(),
        Error::FrameDecode
    );
    completed_with_error = turn_end_payload("completed", "completed", drained(), Value::Null);
    assert!(validate_envelope(&completed_with_error, Direction::NodeToRust).is_ok());
    let completed_timeout = turn_end_payload(
        "completed",
        "completed",
        json!({"status": "timeout", "pending_exec_ids": [4]}),
        Value::Null,
    );
    assert!(validate_envelope(&completed_timeout, Direction::NodeToRust).is_ok());

    let admission = |status: &str, error: Value| {
        let mut map = common("turn_admission");
        map.insert("response_to".into(), json!(1));
        map.insert("request_id".into(), json!("r"));
        map.insert("session_id".into(), json!("s"));
        map.insert("turn_id".into(), json!("t"));
        map.insert("status".into(), json!(status));
        map.insert("error".into(), error);
        Value::Object(map)
    };
    assert!(validate_envelope(&admission("accepted", Value::Null), Direction::NodeToRust).is_ok());
    assert!(validate_envelope(
        &admission("rejected", bridge_error.clone()),
        Direction::NodeToRust
    )
    .is_ok());
    assert_eq!(
        validate_envelope(&admission("accepted", bridge_error), Direction::NodeToRust).unwrap_err(),
        Error::FrameDecode
    );

    let mut tool_result = common("agent_tool_result");
    tool_result.insert("response_to".into(), json!(1));
    tool_result.insert("tool".into(), json!("web_search"));
    tool_result.insert("data_base64".into(), Value::Null);
    tool_result.insert("error".into(), Value::Null);
    assert_eq!(
        validate_envelope(&Value::Object(tool_result), Direction::RustToNode).unwrap_err(),
        Error::FrameDecode
    );

    let ack = |status: &str, turns: Value, error: Value| {
        let mut map = common("shutdown_ack");
        map.insert("response_to".into(), json!(1));
        map.insert("status".into(), json!(status));
        map.insert("turns".into(), turns);
        map.insert("error".into(), error);
        Value::Object(map)
    };
    let bridge_error = json!({"code": "protocol-error", "message": "x", "retry": "never"});
    assert!(
        validate_envelope(&ack("clean", json!([]), Value::Null), Direction::NodeToRust).is_ok()
    );
    let settled = json!([{
        "request_id": "r", "turn_id": "t", "settlement": "settled", "drain_status": "drained"
    }]);
    assert!(validate_envelope(
        &ack("clean", settled.clone(), Value::Null),
        Direction::NodeToRust
    )
    .is_ok());
    assert_eq!(
        validate_envelope(&ack("clean", json!([{
            "request_id": "r", "turn_id": "t", "settlement": "unsettled", "drain_status": "not_applicable"
        }]), Value::Null), Direction::NodeToRust).unwrap_err(),
        Error::FrameDecode
    );
    assert_eq!(
        validate_envelope(&ack("open", json!([]), Value::Null), Direction::NodeToRust).unwrap_err(),
        Error::FrameDecode
    );
    let unsettled = json!([{
        "request_id": "r", "turn_id": "t", "settlement": "unsettled", "drain_status": "not_applicable"
    }]);
    assert!(validate_envelope(
        &ack("failed", unsettled, bridge_error),
        Direction::NodeToRust
    )
    .is_ok());
}

#[test]
fn sha_event_id_and_error_shapes_are_exact() {
    for event_id in [
        json!("0"),
        json!("01"),
        json!("1x"),
        json!("9007199254740992"),
    ] {
        let mut value = common("server_message");
        value.insert("request_id".into(), json!("r"));
        value.insert("session_id".into(), json!("s"));
        value.insert("turn_id".into(), json!("t"));
        value.insert("event_id".into(), event_id);
        value.insert("data_base64".into(), json!(""));
        assert_eq!(
            validate_envelope(&Value::Object(value), Direction::NodeToRust).unwrap_err(),
            Error::FrameDecode
        );
    }

    let mut error = error_payload();
    assert!(validate_envelope(&error, Direction::NodeToRust).is_ok());
    error["error"] = json!({"code": "protocol-error", "message": "x", "retry": "never"});
    assert_eq!(
        validate_envelope(&error, Direction::NodeToRust).unwrap_err(),
        Error::FrameDecode
    );
    let mut invalid_retry = error_payload();
    invalid_retry["retry"] = json!("retry");
    assert_eq!(
        validate_envelope(&invalid_retry, Direction::NodeToRust).unwrap_err(),
        Error::FrameDecode
    );
}

#[test]
fn error_frames_round_trip_the_top_level_error_body() {
    let frame = OutboundFrame::new(FrameType::Error, "l").value("code", json!("protocol-error"));
    assert_eq!(frame.encode().unwrap_err(), Error::FrameDecode);
    let frame = OutboundFrame::new(FrameType::Error, "l")
        .string("code", "protocol-error")
        .string("message", "bad")
        .string("retry", "never")
        .value("request_id", json!("r"));
    let decoded = decode_frame(&frame.encode().unwrap(), Direction::NodeToRust).unwrap();
    let error = decoded.bridge_error().unwrap();
    assert_eq!(error.code, "protocol-error");
    assert_eq!(error.retry, Retry::Never);
}

#[test]
fn handshake_accepts_hello_ready_once_and_rejects_out_of_order_frames() {
    let mut handshake = Handshake::default();
    assert_eq!(
        handshake.accept(FrameType::RunRequest).unwrap_err(),
        Error::Protocol("frame before handshake completed")
    );
    handshake.accept(FrameType::HelloReady).unwrap();
    assert!(handshake.running());
    assert_eq!(
        handshake.accept(FrameType::HelloReady).unwrap_err(),
        Error::Protocol("duplicate handshake")
    );
    assert_eq!(
        handshake.accept(FrameType::Hello).unwrap_err(),
        Error::Protocol("duplicate handshake")
    );
    handshake.accept(FrameType::RunRequest).unwrap();
}

#[test]
fn hello_and_hello_ready_round_trip_their_exact_fields() {
    let hello = Hello {
        client_version: "3.27.22".into(),
        target: "darwin-arm64".into(),
        storage_dir: "/tmp/storage".into(),
        data_dir: "/tmp/data".into(),
        model_catalog_version: "models-1".into(),
        node_version: "26.14.0".into(),
        runtime_sha256: SHA.into(),
        manifest_sha256: SHA.into(),
    };
    let frame = decode_frame(
        &hello
            .clone()
            .write(OutboundFrame::new(FrameType::Hello, "l"))
            .encode()
            .unwrap(),
        Direction::RustToNode,
    )
    .unwrap();
    assert_eq!(frame.string("model_catalog_version"), Some("models-1"));

    let ready = decode_frame(
        &OutboundFrame::from_node(FrameType::HelloReady, "l")
            .string("client_version", "3.27.22")
            .string("target", "darwin-arm64")
            .string("manifest_sha256", SHA)
            .encode()
            .unwrap(),
        Direction::NodeToRust,
    )
    .unwrap();
    assert_eq!(
        HelloReady::from_frame(&ready).unwrap(),
        HelloReady {
            client_version: "3.27.22".into(),
            target: "darwin-arm64".into(),
            manifest_sha256: SHA.into(),
        }
    );
}

#[test]
fn response_tracker_is_per_direction_with_a_hard_capacity() {
    let map = ResponseMap::default();
    let rust = map.allocate(Direction::RustToNode).unwrap();
    let node = map.allocate(Direction::NodeToRust).unwrap();
    assert_eq!((rust, node), (1, 1));
    assert_eq!(
        map.complete(Direction::NodeToRust, rust),
        Completion::Complete
    );
    assert_eq!(
        map.complete(Direction::RustToNode, node),
        Completion::Complete
    );
    assert_eq!(map.complete(Direction::RustToNode, rust), Completion::Stale);
    assert_eq!(map.complete(Direction::RustToNode, 2), Completion::Unknown);
}

#[test]
fn response_map_full_and_exhaustion_are_explicit() {
    let mut tracker = ResponseTracker::default();
    for _ in 0..RESPONSE_MAP_MAX {
        tracker.allocate().unwrap();
    }
    assert_eq!(tracker.allocate().unwrap_err(), Error::ResponseMapFull);
    let mut exhausted = ResponseTracker {
        high_water: u32::MAX,
        live: BTreeSet::new(),
    };
    assert_eq!(
        exhausted.allocate().unwrap_err(),
        Error::Protocol("correlation ids exhausted")
    );
}

#[tokio::test]
async fn write_budget_times_out_on_frames_and_bytes_and_recovers_on_release() {
    let frames = WriteBudget::new(1, 1024, Duration::from_millis(40));
    let first = frames.admit(512).await.unwrap();
    assert_eq!(
        frames.admit(1).await.unwrap_err(),
        Error::BackpressureTimeout
    );
    drop(first);
    let _second = frames.admit(1).await.unwrap();

    let bytes = WriteBudget::new(4, 1024, Duration::from_millis(40));
    let first = bytes.admit(700).await.unwrap();
    assert_eq!(
        bytes.admit(700).await.unwrap_err(),
        Error::BackpressureTimeout
    );
    drop(first);
    let _second = bytes.admit(700).await.unwrap();

    let oversized = WriteBudget::new(4, MAX_WIRE_BYTES, Duration::from_millis(40));
    assert_eq!(
        oversized.admit(MAX_WIRE_BYTES + 1).await.unwrap_err(),
        Error::FrameTooLarge
    );
}

#[tokio::test]
async fn inbound_budget_blocks_the_reader_until_the_consumer_releases() {
    let budget = InboundBudget::new(2, 1024);
    let permit = budget.admit(700).await.unwrap();
    let waiting = budget.admit(700);
    assert!(tokio::time::timeout(Duration::from_millis(40), waiting)
        .await
        .is_err());
    drop(permit);
    let _permit = budget.admit(700).await.unwrap();
}

#[test]
fn utf8_byte_limits_reject_wide_characters() {
    let mut cancel = common("run_cancel");
    cancel.insert("correlation_id".into(), json!(1));
    cancel.insert("request_id".into(), json!("r"));
    cancel.insert("turn_id".into(), json!("t"));
    cancel.insert(
        "reason".into(),
        json!({"code": "user", "message": "模".repeat(1400)}),
    );
    assert_eq!(
        validate_envelope(&Value::Object(cancel.clone()), Direction::RustToNode).unwrap_err(),
        Error::FrameDecode
    );
    cancel.insert(
        "reason".into(),
        json!({"code": "model-switch", "message": "switch"}),
    );
    assert_eq!(
        validate_envelope(&Value::Object(cancel), Direction::RustToNode).unwrap_err(),
        Error::FrameDecode
    );

    let mut run = run_request_payload();
    run["request_id"] = json!("请".repeat(400));
    assert_eq!(
        validate_envelope(&run, Direction::RustToNode).unwrap_err(),
        Error::FrameDecode
    );
    run["request_id"] = json!("请".repeat(170));
    assert!(validate_envelope(&run, Direction::RustToNode).is_ok());
}

#[test]
fn response_to_is_only_valid_where_the_frame_declares_it() {
    let mut hello = hello_payload();
    hello["response_to"] = json!(1);
    assert_eq!(
        validate_envelope(&hello, Direction::RustToNode).unwrap_err(),
        Error::FrameDecode
    );

    let mut error = error_payload();
    error["turn_id"] = json!("turn-1");
    assert!(validate_envelope(&error, Direction::NodeToRust).is_ok());

    let mut blob = common("checkpoint_blob");
    blob.insert("hash".into(), json!(SHA));
    blob.insert("data_base64".into(), json!(""));
    assert_eq!(
        validate_envelope(&Value::Object(blob.clone()), Direction::RustToNode).unwrap_err(),
        Error::FrameDecode
    );
    blob.insert("correlation_id".into(), json!(1));
    assert!(validate_envelope(&Value::Object(blob.clone()), Direction::RustToNode).is_ok());
    blob.remove("correlation_id");
    blob.insert("response_to".into(), json!(1));
    assert!(validate_envelope(&Value::Object(blob.clone()), Direction::RustToNode).is_ok());
    blob.insert("correlation_id".into(), json!(1));
    assert_eq!(
        validate_envelope(&Value::Object(blob), Direction::RustToNode).unwrap_err(),
        Error::FrameDecode
    );
}

fn switch_delivery() -> Value {
    json!({"request_id": "r", "turn_id": "t", "event_id": "1", "checkpoint_update_base64": ""})
}

#[test]
fn every_frame_family_has_a_positive_round_trip() {
    let cases = vec![
        OutboundFrame::new(FrameType::Hello, "l")
            .string("client_version", "3.27.22")
            .string("target", "darwin-arm64")
            .string("storage_dir", "/s")
            .string("data_dir", "/d")
            .string("model_catalog_version", "m")
            .string("node_version", "26.14.0")
            .string("runtime_sha256", SHA)
            .string("manifest_sha256", SHA),
        OutboundFrame::from_node(FrameType::HelloReady, "l")
            .string("client_version", "3.27.22")
            .string("target", "darwin-arm64")
            .string("manifest_sha256", SHA),
        OutboundFrame::new(FrameType::RunRequest, "l")
            .value("correlation_id", json!(1))
            .string("request_id", "r")
            .string("session_id", "s")
            .string("turn_id", "t")
            .value(
                "model_selection",
                json!({"kind": "local", "id": "m", "parameters": {}}),
            )
            .string("model_config_fingerprint", SHA)
            .value(
                "conversation_identity",
                json!({"subagent_kind": null, "parent_conversation_id": null, "parent_tool_call_id": null}),
            )
            .value("workspace_override", Value::Null)
            .value("switch_revision", Value::Null)
            .value("generate_image_enabled", json!(false))
            .binary(Vec::new()),
        OutboundFrame::new(FrameType::ClientMessage, "l")
            .string("request_id", "r")
            .string("session_id", "s")
            .string("turn_id", "t")
            .binary(b"x".to_vec()),
        OutboundFrame::new(FrameType::RunCancel, "l")
            .value("correlation_id", json!(1))
            .string("request_id", "r")
            .string("turn_id", "t")
            .value("reason", json!({"code": "user", "message": "cancel"})),
        OutboundFrame::from_node(FrameType::ServerMessage, "l")
            .string("request_id", "r")
            .string("session_id", "s")
            .string("turn_id", "t")
            .string("event_id", "1")
            .binary(b"x".to_vec()),
        OutboundFrame::from_node(FrameType::TurnAdmission, "l")
            .value("response_to", json!(1))
            .string("request_id", "r")
            .string("session_id", "s")
            .string("turn_id", "t")
            .string("status", "accepted")
            .value("error", Value::Null),
        OutboundFrame::from_node(FrameType::TurnCancelAck, "l")
            .value("response_to", json!(1))
            .string("request_id", "r")
            .string("turn_id", "t")
            .string("status", "accepted"),
        OutboundFrame::from_node(FrameType::TurnEnd, "l")
            .string("request_id", "r")
            .string("session_id", "s")
            .string("turn_id", "t")
            .string("event_id", "1")
            .string("outcome", "completed")
            .string("reason", "completed")
            .value("drain", drained())
            .value("usage", Value::Null)
            .value("error", Value::Null),
        OutboundFrame::new(FrameType::CheckpointBarrier, "l")
            .value("correlation_id", json!(1))
            .string("request_id", "r")
            .string("session_id", "s")
            .string("turn_id", "t")
            .string("switch_id", "sw")
            .value("switch_revision", json!(1))
            .string("mode", "export_latest")
            .value("expected_cancellation", Value::Null)
            .binary(Vec::new()),
        OutboundFrame::from_node(FrameType::CheckpointResult, "l")
            .value("response_to", json!(1))
            .string("request_id", "r")
            .string("switch_id", "sw")
            .value("switch_revision", json!(1))
            .string("mode", "export_latest")
            .string("session_id", "s")
            .value("last_event_id", json!("1"))
            .value("error", Value::Null),
        OutboundFrame::new(FrameType::CheckpointBlob, "l")
            .value("correlation_id", json!(1))
            .string("hash", SHA)
            .binary(b"x".to_vec()),
        OutboundFrame::new(FrameType::FinishModelSwitch, "l")
            .value("correlation_id", json!(1))
            .string("switch_id", "sw")
            .value("switch_revision", json!(1))
            .string("request_id", "r")
            .string("turn_id", "t")
            .value("reason", json!({"code": "model-switch", "message": "switch"})),
        OutboundFrame::from_node(FrameType::SwitchModelResult, "l")
            .value("response_to", json!(1))
            .string("switch_id", "sw")
            .value("session_id", Value::Null)
            .string("status", "equal")
            .value("last_event_id", Value::Null)
            .value("delivery", switch_delivery())
            .value("error", Value::Null),
        OutboundFrame::from_node(FrameType::ExecEvent, "l")
            .string("request_id", "r")
            .string("session_id", "s")
            .string("turn_id", "t")
            .string("event_id", "1")
            .string("direction", "to_client")
            .binary(b"x".to_vec()),
        OutboundFrame::from_node(FrameType::InferenceRunRequest, "l")
            .value("correlation_id", json!(1))
            .string("inference_run_id", "run")
            .string("session_id", "s")
            .string("request_id", "r")
            .binary(b"x".to_vec())
            .value(
                "model_selection",
                json!({"kind": "local", "id": "m", "parameters": {}}),
            )
            .string("model_config_fingerprint", SHA),
        OutboundFrame::new(FrameType::InferenceRunReady, "l")
            .value("response_to", json!(1))
            .string("inference_run_id", "run")
            .binary(b"x".to_vec()),
        OutboundFrame::from_node(FrameType::InferenceInvoke, "l")
            .value("correlation_id", json!(1))
            .string("inference_run_id", "run")
            .string("wire_invocation_id", "inv")
            .binary(b"x".to_vec()),
        OutboundFrame::new(FrameType::InferenceStream, "l")
            .value("response_to", json!(1))
            .string("inference_run_id", "run")
            .string("wire_invocation_id", "inv")
            .binary(b"x".to_vec())
            .value("end", json!(true)),
        OutboundFrame::from_node(FrameType::InferenceCancel, "l")
            .value("correlation_id", json!(1))
            .string("inference_run_id", "run")
            .string("wire_invocation_id", "inv"),
        OutboundFrame::new(FrameType::InferenceCancelResult, "l")
            .value("response_to", json!(1))
            .string("inference_run_id", "run")
            .string("wire_invocation_id", "inv")
            .string("status", "cancelled"),
        OutboundFrame::from_node(FrameType::InferenceFinish, "l")
            .value("correlation_id", json!(1))
            .string("inference_run_id", "run")
            .binary(Vec::new()),
        OutboundFrame::new(FrameType::InferenceFinishResult, "l")
            .value("response_to", json!(1))
            .string("inference_run_id", "run")
            .string("status", "finished")
            .value("cancelled_invocation_ids", json!(["a", "b"])),
        OutboundFrame::from_node(FrameType::InferenceClientHeartbeat, "l")
            .string("inference_run_id", "run"),
        OutboundFrame::new(FrameType::InferenceHeartbeat, "l").string("inference_run_id", "run"),
        OutboundFrame::from_node(FrameType::AgentToolRequest, "l")
            .value("correlation_id", json!(1))
            .string("tool", "web_search")
            .binary(b"x".to_vec()),
        OutboundFrame::new(FrameType::AgentToolResult, "l")
            .value("response_to", json!(1))
            .string("tool", "web_search")
            .binary(b"x".to_vec())
            .value("error", Value::Null),
        OutboundFrame::new(FrameType::Shutdown, "l")
            .value("correlation_id", json!(1))
            .value("reason", json!({"code": "shutdown", "message": "bye"})),
        OutboundFrame::from_node(FrameType::ShutdownAck, "l")
            .value("response_to", json!(1))
            .string("status", "clean")
            .value("turns", json!([]))
            .value("error", Value::Null),
        OutboundFrame::new(FrameType::Error, "l")
            .string("code", "protocol-error")
            .string("message", "bad")
            .string("retry", "never")
            .string("turn_id", "t"),
    ];
    for frame in cases {
        let direction = frame.direction();
        let kind = frame.encode().unwrap();
        decode_frame(&kind, direction).unwrap_or_else(|error| {
            panic!("{error}: {frame:?}");
        });
    }
}

#[test]
fn switch_and_finish_results_enforce_sorted_unique_invocation_ids() {
    let frame = |ids: Value| {
        OutboundFrame::new(FrameType::InferenceFinishResult, "l")
            .value("response_to", json!(1))
            .string("inference_run_id", "run")
            .string("status", "finished")
            .value("cancelled_invocation_ids", ids)
    };
    assert!(frame(json!(["a", "b"])).encode().is_ok());
    assert_eq!(
        frame(json!(["b", "a"])).encode().unwrap_err(),
        Error::FrameDecode
    );
    assert_eq!(
        frame(json!(["a", "a"])).encode().unwrap_err(),
        Error::FrameDecode
    );
    let too_many = (0..257)
        .map(|index| format!("i{index}"))
        .collect::<Vec<_>>();
    assert_eq!(
        frame(json!(too_many)).encode().unwrap_err(),
        Error::FrameDecode
    );
}

#[test]
fn switch_requests_enforce_the_frozen_input_contract() {
    let switch = OutboundFrame::new(FrameType::FinishModelSwitch, "l")
        .value("correlation_id", json!(1))
        .string("switch_id", "sw")
        .value("switch_revision", json!(1))
        .string("request_id", "r")
        .string("turn_id", "t")
        .value("reason", json!({"code": "user", "message": "wrong"}));
    assert_eq!(switch.encode().unwrap_err(), Error::FrameDecode);
}

#[test]
fn checkpoint_barrier_and_result_require_the_frozen_mode_shape() {
    let bridge_error = json!({"code": "protocol-error", "message": "bad", "retry": "never"});
    let barrier = |mode: &str, with_context: bool| {
        let mut map = common("checkpoint_barrier");
        map.insert("correlation_id".into(), json!(1));
        map.insert("request_id".into(), json!("r"));
        map.insert("session_id".into(), json!("s"));
        map.insert("turn_id".into(), json!("t"));
        map.insert("switch_id".into(), json!("sw"));
        map.insert("switch_revision".into(), json!(1));
        map.insert("mode".into(), json!(mode));
        map.insert("expected_cancellation".into(), Value::Null);
        if with_context {
            map.insert("allow_create".into(), json!(true));
            map.insert("retry_context".into(), json!("switch"));
            map.insert("data_base64".into(), json!(""));
            map.insert(
                "model_selection".into(),
                json!({"kind": "local", "id": "m", "parameters": {}}),
            );
            map.insert("model_config_fingerprint".into(), json!(SHA));
            map.insert(
                "conversation_identity".into(),
                json!({"subagent_kind": null, "parent_conversation_id": null, "parent_tool_call_id": null}),
            );
            map.insert("workspace_override".into(), Value::Null);
            map.insert(
                "expected_cancellation".into(),
                json!({"switch_id": "sw", "request_id": "old", "turn_id": "old-turn", "reason": "model-switch"}),
            );
        }
        map
    };
    let validate = |map: &Map<String, Value>| {
        validate_envelope(&Value::Object(map.clone()), Direction::RustToNode)
    };

    assert!(validate(&barrier("export_latest", false)).is_ok());
    assert!(validate(&barrier("reconcile_client", true)).is_ok());

    let mut export_without_turn = barrier("export_latest", false);
    export_without_turn.insert("turn_id".into(), Value::Null);
    assert_eq!(
        validate(&export_without_turn).unwrap_err(),
        Error::FrameDecode
    );

    let mut export_with_cancel = barrier("export_latest", false);
    export_with_cancel.insert(
        "expected_cancellation".into(),
        json!({"switch_id": "sw", "request_id": "old", "turn_id": "old-turn", "reason": "model-switch"}),
    );
    assert_eq!(
        validate(&export_with_cancel).unwrap_err(),
        Error::FrameDecode
    );

    for key in ["request_id", "session_id", "expected_cancellation"] {
        let mut invalid = barrier("reconcile_client", true);
        invalid.insert(key.into(), Value::Null);
        assert_eq!(validate(&invalid).unwrap_err(), Error::FrameDecode, "{key}");
    }
    for key in [
        "allow_create",
        "data_base64",
        "model_selection",
        "model_config_fingerprint",
        "conversation_identity",
        "workspace_override",
    ] {
        let mut invalid = barrier("reconcile_client", true);
        invalid.remove(key);
        assert_eq!(validate(&invalid).unwrap_err(), Error::FrameDecode, "{key}");
    }
    let mut official = barrier("reconcile_client", true);
    official.insert(
        "model_selection".into(),
        json!({"kind": "official", "model": "m"}),
    );
    assert_eq!(
        validate(&official).unwrap_err(),
        Error::Protocol("reconcile_client requires a local model selection")
    );

    let result = |mode: &str, status: Option<&str>, error: Value| {
        let mut map = common("checkpoint_result");
        map.insert("response_to".into(), json!(1));
        map.insert("request_id".into(), json!("r"));
        map.insert("switch_id".into(), json!("sw"));
        map.insert("switch_revision".into(), json!(1));
        map.insert("mode".into(), json!(mode));
        map.insert("session_id".into(), json!("s"));
        map.insert("last_event_id".into(), json!("1"));
        map.insert("error".into(), error);
        if let Some(status) = status {
            map.insert("status".into(), json!(status));
        }
        map
    };

    assert!(validate(&result("export_latest", None, Value::Null)).is_ok());
    assert!(validate(&result("reconcile_client", None, Value::Null)).is_ok());
    assert_eq!(
        validate(&result("export_latest", Some("ready"), Value::Null)).unwrap_err(),
        Error::FrameDecode
    );
    let mut checkpoint_error = result("reconcile_client", None, bridge_error.clone());
    checkpoint_error.insert("session_id".into(), Value::Null);
    assert!(validate(&checkpoint_error).is_ok());
    let mut missing_session = result("reconcile_client", None, Value::Null);
    missing_session.insert("session_id".into(), Value::Null);
    assert_eq!(validate(&missing_session).unwrap_err(), Error::FrameDecode);
    let error_with_session = result("reconcile_client", None, bridge_error.clone());
    assert_eq!(
        validate(&error_with_session).unwrap_err(),
        Error::FrameDecode
    );
    let mut with_delivery = result("reconcile_client", None, Value::Null);
    with_delivery.insert("delivery".into(), switch_delivery());
    assert_eq!(validate(&with_delivery).unwrap_err(), Error::FrameDecode);

    let switch = |status: &str, error: Value, delivery: Value| {
        let mut map = common("switch_model_result");
        map.insert("response_to".into(), json!(1));
        map.insert("switch_id".into(), json!("sw"));
        map.insert("session_id".into(), json!("s"));
        map.insert("status".into(), json!(status));
        map.insert("last_event_id".into(), json!("1"));
        map.insert("delivery".into(), delivery);
        map.insert("error".into(), error);
        map
    };
    let validate_switch = |map: &Map<String, Value>| {
        validate_envelope(&Value::Object(map.clone()), Direction::NodeToRust)
    };
    assert!(validate_switch(&switch("equal", Value::Null, switch_delivery())).is_ok());
    assert!(validate_switch(&switch("error", bridge_error.clone(), Value::Null)).is_ok());
    assert_eq!(
        validate_switch(&switch("equal", bridge_error, Value::Null)).unwrap_err(),
        Error::FrameDecode
    );
    assert_eq!(
        validate_switch(&switch("error", Value::Null, Value::Null)).unwrap_err(),
        Error::FrameDecode
    );
}

#[test]
fn cross_side_protocol_v2_fixture_matches_rust_validation() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../support/cursor-local-loop/bridge/tests/fixtures/protocol-v2-frames.json"
    );
    let fixture: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let direction = |entry: &Value| match entry["direction"].as_str().unwrap() {
        "R2N" => Direction::RustToNode,
        "N2R" => Direction::NodeToRust,
        other => panic!("unsupported fixture direction {other}"),
    };
    let valid = fixture["valid"].as_array().unwrap();
    let types: BTreeSet<&str> = valid
        .iter()
        .map(|entry| entry["frame"]["type"].as_str().unwrap())
        .collect();
    assert_eq!(types.len(), 31);
    for entry in valid {
        let wire = raw_wire(entry["frame"].clone());
        decode_frame(&wire, direction(entry))
            .unwrap_or_else(|error| panic!("{}: {error}", entry["name"]));
    }
    for entry in fixture["invalid"].as_array().unwrap() {
        let wire = raw_wire(entry["frame"].clone());
        assert!(
            decode_frame(&wire, direction(entry)).is_err(),
            "{} decoded unexpectedly",
            entry["name"]
        );
    }
    let mut v1 = hello_payload();
    v1["protocol_version"] = json!(1);
    assert_eq!(
        decode_frame(&raw_wire(v1), Direction::RustToNode).unwrap_err(),
        Error::FrameDecode
    );
}
