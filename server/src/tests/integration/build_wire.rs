//! Wire contract: generated modules, descriptor sources, rewrite closure
//! and Connect length recomputation for the tracked 3.27.22 protocol.
use cursor_server::cursor::protocol::proto;
use prost::Message;
use prost_reflect::{DescriptorPool, DynamicMessage, Value};
use std::collections::BTreeSet;

const CLIENT_FIXTURE: &[u8] =
    include_bytes!("../fixtures/protocol/cursor-3.27.22-agent-client-message.bin");
const CURSOR_DESCRIPTOR: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/cursor/cursor_protocol_descriptors.bin"
));
const LOCALMOCK_DESCRIPTOR: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/localmock/cursor_protocol_descriptors.bin"
));
const INFERENCE_DESCRIPTOR: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/inference/cursor_protocol_descriptors.bin"
));

fn pool(bytes: &[u8]) -> DescriptorPool {
    DescriptorPool::decode(bytes).expect("decode descriptor set")
}

fn file_names(pool: &DescriptorPool) -> BTreeSet<String> {
    pool.files()
        .filter(|file| !file.name().starts_with("google/"))
        .map(|file| file.name().to_string())
        .collect()
}

#[test]
fn generated_modules_keep_same_named_packages_isolated() {
    assert_eq!(
        file_names(&pool(CURSOR_DESCRIPTOR)),
        BTreeSet::from([
            "agent_v1.proto".to_string(),
            "aiserver_v1.proto".to_string()
        ])
    );
    assert_eq!(
        file_names(&pool(LOCALMOCK_DESCRIPTOR)),
        BTreeSet::from([
            "localmock_agent.proto".to_string(),
            "localmock_aiserver.proto".to_string()
        ])
    );
    assert_eq!(
        file_names(&pool(INFERENCE_DESCRIPTOR)),
        BTreeSet::from([
            "agent_v1.proto".to_string(),
            "local_loop_inference.proto".to_string()
        ])
    );
}

#[test]
fn inference_run_ready_uses_the_agent_cursor_rule_type() {
    let pool = pool(INFERENCE_DESCRIPTOR);
    let ready = pool
        .get_message_by_name("aiserver.v1.RunInferenceRunReady")
        .expect("run-ready descriptor");
    let field = ready
        .get_field_by_name("non_file_rules")
        .expect("non-file rules field");
    assert_eq!(field.number(), 6);
    assert!(field.is_list());
    let prost_reflect::Kind::Message(rule) = field.kind() else {
        panic!("non_file_rules must be a message field")
    };
    assert_eq!(rule.full_name(), "agent.v1.CursorRule");
}

#[test]
fn localmock_fields_keep_agent_message_types() {
    let pool = pool(LOCALMOCK_DESCRIPTOR);
    for (message_name, field_name, expected_type) in [
        (
            "aiserver.v1.AiAttributionSuccess",
            "output_location",
            "agent.v1.OutputLocation",
        ),
        (
            "aiserver.v1.AskQuestionInteractionResponse",
            "result",
            "agent.v1.AskQuestionResult",
        ),
        (
            "aiserver.v1.ConnectScmArgs",
            "github",
            "agent.v1.ConnectScmGithub",
        ),
        (
            "aiserver.v1.CreatePlanRequestResponse",
            "result",
            "agent.v1.CreatePlanResult",
        ),
    ] {
        let message = pool.get_message_by_name(message_name).expect(message_name);
        let field = message.get_field_by_name(field_name).expect(field_name);
        let prost_reflect::Kind::Message(actual_type) = field.kind() else {
            panic!("{message_name}.{field_name} must be a message field")
        };
        assert_eq!(
            actual_type.full_name(),
            expected_type,
            "{message_name}.{field_name}"
        );
    }
}

#[test]
fn rewrite_closure_round_trips_every_client_field() {
    let message = pb()
        .get_message_by_name("agent.v1.AgentClientMessage")
        .unwrap();
    let value = DynamicMessage::decode(message, CLIENT_FIXTURE).expect("decode fixture");
    let run = value
        .get_field_by_name("run_request")
        .expect("run_request")
        .as_message()
        .cloned()
        .expect("run_request message");

    for field in [
        "model_details",
        "requested_model",
        "mcp_tools",
        "mcp_file_system_options",
        "skill_options",
        "pre_fetched_blobs",
        "client_llm_gateway_credential",
        "voice_call_notes",
    ] {
        assert!(
            run.has_field_by_name(field),
            "fixture lost non-route field {field}"
        );
    }

    let typed = proto::agent::v1::AgentClientMessage::decode(CLIENT_FIXTURE).expect("typed decode");
    let round_trip = DynamicMessage::decode(
        pb().get_message_by_name("agent.v1.AgentClientMessage")
            .unwrap(),
        typed.encode_to_vec().as_slice(),
    )
    .expect("decode typed round-trip");
    assert_eq!(
        round_trip, value,
        "generated closure must keep every 3.27 fixture field after decode/encode"
    );
}

#[test]
fn rewrite_changes_only_the_model_and_matches_full_schema_reference() {
    let rewritten = rewrite_model(CLIENT_FIXTURE, "gpt-5.3-codex");

    let descriptor = pb()
        .get_message_by_name("agent.v1.AgentClientMessage")
        .unwrap();
    let descriptor2 = descriptor.clone();
    let mut dynamic = DynamicMessage::decode(descriptor, CLIENT_FIXTURE).unwrap();
    let mut run = dynamic
        .get_field_by_name("run_request")
        .unwrap()
        .as_message()
        .cloned()
        .unwrap();
    for field in ["model_details", "requested_model"] {
        let mut nested = run
            .get_field_by_name(field)
            .unwrap()
            .as_message()
            .cloned()
            .unwrap();
        nested.set_field_by_name("model_id", Value::String("gpt-5.3-codex".into()));
        run.set_field_by_name(field, Value::Message(nested));
    }
    dynamic.set_field_by_name("run_request", Value::Message(run));

    let actual =
        DynamicMessage::decode(descriptor2, rewritten.as_slice()).expect("decode rewritten");
    assert_eq!(
        actual, dynamic,
        "typed rewrite must equal a full-schema dynamic rewrite"
    );
    assert_ne!(rewritten, CLIENT_FIXTURE);
}

#[test]
fn connect_content_length_tracks_the_rewritten_payload() {
    let original = connect_body(CLIENT_FIXTURE);
    let rewritten_payload = rewrite_model(CLIENT_FIXTURE, "gpt-5.3-codex");
    let rewritten = connect_body(&rewritten_payload);

    assert_eq!(original.content_length, CLIENT_FIXTURE.len() as u32);
    assert_eq!(rewritten.content_length, rewritten_payload.len() as u32);
    assert_eq!(rewritten.content_length, rewritten.body.len() as u32 - 5);
    assert_ne!(original.content_length, rewritten.content_length);
    assert_eq!(original.decode(), CLIENT_FIXTURE);
    assert_eq!(rewritten.decode(), rewritten_payload);
}

fn pb() -> &'static DescriptorPool {
    static POOL: std::sync::OnceLock<DescriptorPool> = std::sync::OnceLock::new();
    POOL.get_or_init(|| pool(CURSOR_DESCRIPTOR))
}

fn rewrite_model(fixture: &[u8], model: &str) -> Vec<u8> {
    let mut message =
        proto::agent::v1::AgentClientMessage::decode(fixture).expect("typed fixture decode");
    let Some(proto::agent::v1::agent_client_message::Message::RunRequest(run)) =
        message.message.as_mut()
    else {
        panic!("fixture has no run_request");
    };
    run.model_details.as_mut().expect("model_details").model_id = model.into();
    run.requested_model
        .as_mut()
        .expect("requested_model")
        .model_id = model.into();
    message.encode_to_vec()
}

struct ConnectBody {
    content_length: u32,
    body: Vec<u8>,
}

impl ConnectBody {
    fn decode(&self) -> &[u8] {
        &self.body[5..]
    }
}

// Connect streaming frame: one flag byte plus a big-endian payload length.
// An Official rewrite must update both the frame length and Content-Length.
fn connect_body(payload: &[u8]) -> ConnectBody {
    let content_length = payload.len() as u32;
    let mut body = Vec::with_capacity(payload.len() + 5);
    body.push(0);
    body.extend_from_slice(&content_length.to_be_bytes());
    body.extend_from_slice(payload);
    ConnectBody {
        content_length,
        body,
    }
}
