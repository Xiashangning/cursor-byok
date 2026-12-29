//! Framing and envelope contract for the Rust <-> Node bridge.
//!
//! Wire unit: four-byte big-endian length prefix plus one UTF-8 JSON object.
//! The exact frame schema matches `support/cursor-local-loop/bridge/protocol.cjs`;
//! The schema is shared with the Node codec. Binary payloads travel
//! only in `data_base64`, and the frame, envelope, and decoded binary each have
//! independent hard limits. The node stdout reader never resynchronizes after a
//! malformed frame.

use std::{collections::BTreeSet, time::Duration};

use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{Map, Value};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    sync::{OwnedSemaphorePermit, Semaphore},
};

pub const PROTOCOL_VERSION: u64 = 2;
pub const BINARY_MAX: usize = 64 * 1024 * 1024;
pub const BASE64_MAX: usize = 4 * BINARY_MAX.div_ceil(3);
pub const ENVELOPE_MAX: usize = 64 * 1024;
pub const MAX_FRAME_BYTES: usize = BASE64_MAX + ENVELOPE_MAX;
pub const MAX_WIRE_BYTES: usize = MAX_FRAME_BYTES + 4;
pub const MAX_EVENT_ID: u64 = 9_007_199_254_740_991;

pub const QUEUE_MAX_FRAMES: usize = 64;
pub const QUEUE_MAX_BYTES: usize = 96 * 1024 * 1024;
pub const RESPONSE_MAP_MAX: usize = 256;
pub const ADMISSION_TIMEOUT: Duration = Duration::from_secs(30);
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(30);
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
pub const SHUTDOWN_GRACE: Duration = Duration::from_secs(10);

const COMMON_REQUIRED: [&str; 3] = ["protocol_version", "type", "lifecycle_id"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    RustToNode,
    NodeToRust,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DirectionFilter {
    RustToNode,
    NodeToRust,
    Both,
}

impl DirectionFilter {
    fn accepts(self, direction: Direction) -> bool {
        match self {
            Self::Both => true,
            Self::RustToNode => direction == Direction::RustToNode,
            Self::NodeToRust => direction == Direction::NodeToRust,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum FieldKind {
    Id,
    Sha256,
    EventId,
    Correlation,
    SwitchRevision,
    Bytes,
    String { min: usize, max: usize },
    Enum(&'static [&'static str]),
    Object(fn(&Value) -> Result<(), Error>),
    NullableObject(fn(&Value) -> Result<(), Error>),
    Usage,
    Bool,
    StringList { max: usize },
    Array(fn(&Value) -> Result<(), Error>),
}

#[derive(Clone, Copy, Debug)]
struct FieldSpec {
    kind: FieldKind,
    nullable: bool,
}

const fn field(kind: FieldKind) -> FieldSpec {
    FieldSpec {
        kind,
        nullable: false,
    }
}

const fn nullable(kind: FieldKind) -> FieldSpec {
    FieldSpec {
        kind,
        nullable: true,
    }
}

const fn text(min: usize, max: usize) -> FieldSpec {
    field(FieldKind::String { min, max })
}

const fn object(validate: fn(&Value) -> Result<(), Error>) -> FieldSpec {
    field(FieldKind::Object(validate))
}

const fn nullable_object(validate: fn(&Value) -> Result<(), Error>) -> FieldSpec {
    nullable(FieldKind::NullableObject(validate))
}

macro_rules! fields {
    ($($name:literal => $spec:expr),* $(,)?) => {
        &[$(($name, $spec)),*]
    };
}

type Fields = &'static [(&'static str, FieldSpec)];

struct FrameSchema {
    direction: DirectionFilter,
    required: Fields,
    optional: Fields,
}

const TURN_ADMISSION_STATUSES: &[&str] = &["accepted", "rejected"];
const TURN_CANCEL_ACK_STATUSES: &[&str] = &["accepted", "already_settled", "stale"];
const TURN_OUTCOMES: &[&str] = &["completed", "cancelled", "error"];
const TURN_REASONS: &[&str] = &[
    "completed",
    "user",
    "client-disconnected",
    "model-switch",
    "shutdown",
    "superseded",
    "lifecycle-ended",
    "timeout",
    "provider-failure",
    "protocol-failure",
    "recovery-timeout",
    "internal-error",
];
const TURN_CANCELLED_REASONS: &[&str] = &[
    "user",
    "client-disconnected",
    "model-switch",
    "shutdown",
    "superseded",
    "lifecycle-ended",
    "timeout",
];
const TURN_ERROR_REASONS: &[&str] = &[
    "provider-failure",
    "protocol-failure",
    "recovery-timeout",
    "internal-error",
];
const TURN_DRAIN_STATUSES: &[&str] = &["drained", "timeout", "disconnected", "not_applicable"];
const SHUTDOWN_ACK_STATUSES: &[&str] = &["clean", "forced", "failed"];
const SHUTDOWN_SETTLEMENTS: &[&str] = &["settled", "unsettled"];
const SWITCH_RESULT_STATUSES: &[&str] = &["equal", "error"];
const CANCEL_CODES: &[&str] = &[
    "user",
    "model-switch",
    "shutdown",
    "lifecycle-ended",
    "timeout",
    "client-disconnected",
];
const MODES: &[&str] = &["export_latest", "reconcile_client"];
const EXEC_DIRECTIONS: &[&str] = &["to_client", "from_client"];
const RETRY_ACTIONS: &[&str] = &["never", "new-request", "explicit-model"];
const RETRY_CONTEXTS: &[&str] = &["run", "switch"];
const CANCEL_RESULT_STATUSES: &[&str] = &["cancelled", "already_cancelled"];
const FINISH_RESULT_STATUSES: &[&str] = &["finished", "aborted", "already_finished"];

const HELLO_REQUIRED: Fields = fields![
    "client_version" => text(1, 64),
    "target" => text(1, 64),
    "storage_dir" => text(1, 4096),
    "data_dir" => text(1, 4096),
    "model_catalog_version" => text(1, 128),
    "node_version" => text(1, 64),
    "runtime_sha256" => field(FieldKind::Sha256),
    "manifest_sha256" => field(FieldKind::Sha256),
];
const HELLO_READY_REQUIRED: Fields = fields![
    "client_version" => text(1, 64),
    "target" => text(1, 64),
    "manifest_sha256" => field(FieldKind::Sha256),
];
const RUN_REQUEST_REQUIRED: Fields = fields![
    "correlation_id" => field(FieldKind::Correlation),
    "request_id" => field(FieldKind::Id),
    "session_id" => field(FieldKind::Id),
    "turn_id" => field(FieldKind::Id),
    "data_base64" => field(FieldKind::Bytes),
    "model_selection" => object(validate_model_selection),
    "model_config_fingerprint" => field(FieldKind::Sha256),
    "conversation_identity" => object(validate_conversation_identity),
    "workspace_override" => nullable_object(validate_workspace_override),
    "switch_revision" => nullable(FieldKind::SwitchRevision),
    "generate_image_enabled" => field(FieldKind::Bool),
];
const CLIENT_MESSAGE_REQUIRED: Fields = fields![
    "request_id" => field(FieldKind::Id),
    "session_id" => field(FieldKind::Id),
    "turn_id" => field(FieldKind::Id),
    "data_base64" => field(FieldKind::Bytes),
];
const RUN_CANCEL_REQUIRED: Fields = fields![
    "correlation_id" => field(FieldKind::Correlation),
    "request_id" => field(FieldKind::Id),
    "turn_id" => field(FieldKind::Id),
    "reason" => object(validate_run_cancel_reason),
];
const TURN_ADMISSION_REQUIRED: Fields = fields![
    "response_to" => field(FieldKind::Correlation),
    "request_id" => field(FieldKind::Id),
    "session_id" => field(FieldKind::Id),
    "turn_id" => field(FieldKind::Id),
    "status" => field(FieldKind::Enum(TURN_ADMISSION_STATUSES)),
    "error" => nullable_object(validate_bridge_error),
];
const TURN_CANCEL_ACK_REQUIRED: Fields = fields![
    "response_to" => field(FieldKind::Correlation),
    "request_id" => field(FieldKind::Id),
    "turn_id" => field(FieldKind::Id),
    "status" => field(FieldKind::Enum(TURN_CANCEL_ACK_STATUSES)),
];
const SERVER_MESSAGE_REQUIRED: Fields = fields![
    "request_id" => field(FieldKind::Id),
    "session_id" => field(FieldKind::Id),
    "turn_id" => field(FieldKind::Id),
    "event_id" => field(FieldKind::EventId),
    "data_base64" => field(FieldKind::Bytes),
];
const TURN_END_REQUIRED: Fields = fields![
    "request_id" => field(FieldKind::Id),
    "session_id" => field(FieldKind::Id),
    "turn_id" => field(FieldKind::Id),
    "event_id" => field(FieldKind::EventId),
    "outcome" => field(FieldKind::Enum(TURN_OUTCOMES)),
    "reason" => field(FieldKind::Enum(TURN_REASONS)),
    "drain" => object(validate_turn_drain),
    "usage" => nullable(FieldKind::Usage),
    "error" => nullable_object(validate_bridge_error),
];
const CHECKPOINT_BARRIER_REQUIRED: Fields = fields![
    "correlation_id" => field(FieldKind::Correlation),
    "request_id" => nullable(FieldKind::Id),
    "session_id" => nullable(FieldKind::Id),
    "turn_id" => nullable(FieldKind::Id),
    "switch_id" => field(FieldKind::Id),
    "switch_revision" => field(FieldKind::SwitchRevision),
    "mode" => field(FieldKind::Enum(MODES)),
    "expected_cancellation" => nullable_object(validate_expected_cancellation),
];
const CHECKPOINT_RESULT_REQUIRED: Fields = fields![
    "response_to" => field(FieldKind::Correlation),
    "request_id" => nullable(FieldKind::Id),
    "switch_id" => field(FieldKind::Id),
    "switch_revision" => field(FieldKind::SwitchRevision),
    "mode" => field(FieldKind::Enum(MODES)),
    "session_id" => nullable(FieldKind::Id),
    "last_event_id" => nullable(FieldKind::EventId),
    "error" => nullable_object(validate_bridge_error),
];
const CHECKPOINT_BLOB_REQUIRED: Fields = fields![
    "hash" => field(FieldKind::Sha256),
    "data_base64" => field(FieldKind::Bytes),
];
const CHECKPOINT_BLOB_OPTIONAL: Fields = fields![
    "correlation_id" => field(FieldKind::Correlation),
    "response_to" => field(FieldKind::Correlation),
];
const EXEC_EVENT_REQUIRED: Fields = fields![
    "request_id" => field(FieldKind::Id),
    "session_id" => field(FieldKind::Id),
    "turn_id" => field(FieldKind::Id),
    "event_id" => field(FieldKind::EventId),
    "direction" => field(FieldKind::Enum(EXEC_DIRECTIONS)),
    "data_base64" => field(FieldKind::Bytes),
];
const INFERENCE_RUN_REQUEST_REQUIRED: Fields = fields![
    "correlation_id" => field(FieldKind::Correlation),
    "inference_run_id" => field(FieldKind::Id),
    "session_id" => field(FieldKind::Id),
    "request_id" => field(FieldKind::Id),
    "data_base64" => field(FieldKind::Bytes),
    "model_selection" => object(validate_model_selection),
    "model_config_fingerprint" => field(FieldKind::Sha256),
];
const INFERENCE_RUN_READY_REQUIRED: Fields = fields![
    "response_to" => field(FieldKind::Correlation),
    "inference_run_id" => field(FieldKind::Id),
    "data_base64" => field(FieldKind::Bytes),
];
const INFERENCE_RUN_READY_OPTIONAL: Fields = fields![
    "subagent_catalog_description" => text(0, 1_048_576),
];
const INFERENCE_INVOKE_REQUIRED: Fields = fields![
    "correlation_id" => field(FieldKind::Correlation),
    "inference_run_id" => field(FieldKind::Id),
    "wire_invocation_id" => field(FieldKind::Id),
    "data_base64" => field(FieldKind::Bytes),
];
const INFERENCE_STREAM_REQUIRED: Fields = fields![
    "response_to" => field(FieldKind::Correlation),
    "inference_run_id" => field(FieldKind::Id),
    "wire_invocation_id" => field(FieldKind::Id),
    "data_base64" => field(FieldKind::Bytes),
];
const INFERENCE_CANCEL_REQUIRED: Fields = fields![
    "correlation_id" => field(FieldKind::Correlation),
    "inference_run_id" => field(FieldKind::Id),
    "wire_invocation_id" => field(FieldKind::Id),
];
const INFERENCE_FINISH_REQUIRED: Fields = fields![
    "correlation_id" => field(FieldKind::Correlation),
    "inference_run_id" => field(FieldKind::Id),
    "data_base64" => field(FieldKind::Bytes),
];
const INFERENCE_HEARTBEAT_REQUIRED: Fields = fields![
    "inference_run_id" => field(FieldKind::Id),
];
const AGENT_TOOL_REQUEST_REQUIRED: Fields = fields![
    "correlation_id" => field(FieldKind::Correlation),
    "tool" => text(1, 64),
    "data_base64" => field(FieldKind::Bytes),
];
const AGENT_TOOL_CANCEL_REQUIRED: Fields = fields![
    "request_correlation_id" => field(FieldKind::Correlation),
];
const AGENT_TOOL_RESULT_REQUIRED: Fields = fields![
    "response_to" => field(FieldKind::Correlation),
    "tool" => text(1, 64),
    "data_base64" => nullable(FieldKind::Bytes),
    "error" => nullable_object(validate_bridge_error),
];
const SHUTDOWN_REQUIRED: Fields = fields![
    "correlation_id" => field(FieldKind::Correlation),
    "reason" => object(validate_cancel_reason),
];
const SHUTDOWN_ACK_REQUIRED: Fields = fields![
    "response_to" => field(FieldKind::Correlation),
    "status" => field(FieldKind::Enum(SHUTDOWN_ACK_STATUSES)),
    "turns" => field(FieldKind::Array(validate_shutdown_turns)),
    "error" => nullable_object(validate_bridge_error),
];
const ERROR_REQUIRED: Fields = fields![
    "code" => text(1, 64),
    "message" => text(0, 4096),
    "retry" => field(FieldKind::Enum(RETRY_ACTIONS)),
];
const ERROR_OPTIONAL: Fields = fields![
    "request_id" => field(FieldKind::Id),
    "turn_id" => field(FieldKind::Id),
    "correlation_id" => field(FieldKind::Correlation),
    "switch_id" => field(FieldKind::Id),
    "switch_revision" => field(FieldKind::SwitchRevision),
];
const CHECKPOINT_BARRIER_OPTIONAL: Fields = fields![
    "allow_create" => field(FieldKind::Bool),
    "retry_context" => field(FieldKind::Enum(RETRY_CONTEXTS)),
    "data_base64" => field(FieldKind::Bytes),
    "model_selection" => object(validate_model_selection),
    "model_config_fingerprint" => field(FieldKind::Sha256),
    "conversation_identity" => object(validate_conversation_identity),
    "workspace_override" => nullable_object(validate_workspace_override),
];
const CHECKPOINT_RESULT_OPTIONAL: Fields = fields![
    "data_base64" => field(FieldKind::Bytes),
];
const INFERENCE_STREAM_OPTIONAL: Fields = fields![
    "end" => field(FieldKind::Bool),
];
const FINISH_MODEL_SWITCH_REQUIRED: Fields = fields![
    "correlation_id" => field(FieldKind::Correlation),
    "switch_id" => field(FieldKind::Id),
    "switch_revision" => field(FieldKind::SwitchRevision),
    "request_id" => field(FieldKind::Id),
    "turn_id" => field(FieldKind::Id),
    "reason" => object(validate_cancel_reason),
];
const SWITCH_MODEL_RESULT_REQUIRED: Fields = fields![
    "response_to" => field(FieldKind::Correlation),
    "switch_id" => field(FieldKind::Id),
    "session_id" => nullable(FieldKind::Id),
    "status" => field(FieldKind::Enum(SWITCH_RESULT_STATUSES)),
    "last_event_id" => nullable(FieldKind::EventId),
    "delivery" => nullable_object(validate_switch_delivery),
    "error" => nullable_object(validate_bridge_error),
];
const SWITCH_MODEL_RESULT_OPTIONAL: Fields = fields![
    "data_base64" => field(FieldKind::Bytes),
];
const INFERENCE_CANCEL_RESULT_REQUIRED: Fields = fields![
    "response_to" => field(FieldKind::Correlation),
    "inference_run_id" => field(FieldKind::Id),
    "wire_invocation_id" => field(FieldKind::Id),
    "status" => field(FieldKind::Enum(CANCEL_RESULT_STATUSES)),
];
const INFERENCE_FINISH_RESULT_REQUIRED: Fields = fields![
    "response_to" => field(FieldKind::Correlation),
    "inference_run_id" => field(FieldKind::Id),
    "status" => field(FieldKind::Enum(FINISH_RESULT_STATUSES)),
    "cancelled_invocation_ids" => field(FieldKind::StringList { max: 256 }),
];
const NO_FIELDS: Fields = &[];

/// Every frame type in the frozen bridge contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameType {
    Hello,
    HelloReady,
    RunRequest,
    TurnAdmission,
    ClientMessage,
    RunCancel,
    TurnCancelAck,
    ServerMessage,
    TurnEnd,
    CheckpointBarrier,
    CheckpointResult,
    CheckpointBlob,
    FinishModelSwitch,
    SwitchModelResult,
    ExecEvent,
    InferenceRunRequest,
    InferenceRunReady,
    InferenceInvoke,
    InferenceStream,
    InferenceCancel,
    InferenceCancelResult,
    InferenceFinish,
    InferenceFinishResult,
    InferenceClientHeartbeat,
    InferenceHeartbeat,
    AgentToolRequest,
    AgentToolCancel,
    AgentToolResult,
    Shutdown,
    ShutdownAck,
    Error,
}

impl FrameType {
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "hello" => Self::Hello,
            "hello_ready" => Self::HelloReady,
            "run_request" => Self::RunRequest,
            "turn_admission" => Self::TurnAdmission,
            "client_message" => Self::ClientMessage,
            "run_cancel" => Self::RunCancel,
            "turn_cancel_ack" => Self::TurnCancelAck,
            "server_message" => Self::ServerMessage,
            "turn_end" => Self::TurnEnd,
            "checkpoint_barrier" => Self::CheckpointBarrier,
            "checkpoint_result" => Self::CheckpointResult,
            "checkpoint_blob" => Self::CheckpointBlob,
            "finish_model_switch" => Self::FinishModelSwitch,
            "switch_model_result" => Self::SwitchModelResult,
            "exec_event" => Self::ExecEvent,
            "inference_run_request" => Self::InferenceRunRequest,
            "inference_run_ready" => Self::InferenceRunReady,
            "inference_invoke" => Self::InferenceInvoke,
            "inference_stream" => Self::InferenceStream,
            "inference_cancel" => Self::InferenceCancel,
            "inference_cancel_result" => Self::InferenceCancelResult,
            "inference_finish" => Self::InferenceFinish,
            "inference_finish_result" => Self::InferenceFinishResult,
            "inference_client_heartbeat" => Self::InferenceClientHeartbeat,
            "inference_heartbeat" => Self::InferenceHeartbeat,
            "agent_tool_request" => Self::AgentToolRequest,
            "agent_tool_cancel" => Self::AgentToolCancel,
            "agent_tool_result" => Self::AgentToolResult,
            "shutdown" => Self::Shutdown,
            "shutdown_ack" => Self::ShutdownAck,
            "error" => Self::Error,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hello => "hello",
            Self::HelloReady => "hello_ready",
            Self::RunRequest => "run_request",
            Self::TurnAdmission => "turn_admission",
            Self::ClientMessage => "client_message",
            Self::RunCancel => "run_cancel",
            Self::TurnCancelAck => "turn_cancel_ack",
            Self::ServerMessage => "server_message",
            Self::TurnEnd => "turn_end",
            Self::CheckpointBarrier => "checkpoint_barrier",
            Self::CheckpointResult => "checkpoint_result",
            Self::CheckpointBlob => "checkpoint_blob",
            Self::FinishModelSwitch => "finish_model_switch",
            Self::SwitchModelResult => "switch_model_result",
            Self::ExecEvent => "exec_event",
            Self::InferenceRunRequest => "inference_run_request",
            Self::InferenceRunReady => "inference_run_ready",
            Self::InferenceInvoke => "inference_invoke",
            Self::InferenceStream => "inference_stream",
            Self::InferenceCancel => "inference_cancel",
            Self::InferenceCancelResult => "inference_cancel_result",
            Self::InferenceFinish => "inference_finish",
            Self::InferenceFinishResult => "inference_finish_result",
            Self::InferenceClientHeartbeat => "inference_client_heartbeat",
            Self::InferenceHeartbeat => "inference_heartbeat",
            Self::AgentToolRequest => "agent_tool_request",
            Self::AgentToolCancel => "agent_tool_cancel",
            Self::AgentToolResult => "agent_tool_result",
            Self::Shutdown => "shutdown",
            Self::ShutdownAck => "shutdown_ack",
            Self::Error => "error",
        }
    }

    fn schema(self) -> FrameSchema {
        match self {
            Self::Hello => FrameSchema {
                direction: DirectionFilter::RustToNode,
                required: HELLO_REQUIRED,
                optional: NO_FIELDS,
            },
            Self::HelloReady => FrameSchema {
                direction: DirectionFilter::NodeToRust,
                required: HELLO_READY_REQUIRED,
                optional: NO_FIELDS,
            },
            Self::RunRequest => FrameSchema {
                direction: DirectionFilter::RustToNode,
                required: RUN_REQUEST_REQUIRED,
                optional: NO_FIELDS,
            },
            Self::TurnAdmission => FrameSchema {
                direction: DirectionFilter::NodeToRust,
                required: TURN_ADMISSION_REQUIRED,
                optional: NO_FIELDS,
            },
            Self::ClientMessage => FrameSchema {
                direction: DirectionFilter::RustToNode,
                required: CLIENT_MESSAGE_REQUIRED,
                optional: NO_FIELDS,
            },
            Self::RunCancel => FrameSchema {
                direction: DirectionFilter::RustToNode,
                required: RUN_CANCEL_REQUIRED,
                optional: NO_FIELDS,
            },
            Self::TurnCancelAck => FrameSchema {
                direction: DirectionFilter::NodeToRust,
                required: TURN_CANCEL_ACK_REQUIRED,
                optional: NO_FIELDS,
            },
            Self::ServerMessage => FrameSchema {
                direction: DirectionFilter::NodeToRust,
                required: SERVER_MESSAGE_REQUIRED,
                optional: NO_FIELDS,
            },
            Self::TurnEnd => FrameSchema {
                direction: DirectionFilter::NodeToRust,
                required: TURN_END_REQUIRED,
                optional: NO_FIELDS,
            },
            Self::CheckpointBarrier => FrameSchema {
                direction: DirectionFilter::Both,
                required: CHECKPOINT_BARRIER_REQUIRED,
                optional: CHECKPOINT_BARRIER_OPTIONAL,
            },
            Self::CheckpointResult => FrameSchema {
                direction: DirectionFilter::Both,
                required: CHECKPOINT_RESULT_REQUIRED,
                optional: CHECKPOINT_RESULT_OPTIONAL,
            },
            Self::CheckpointBlob => FrameSchema {
                direction: DirectionFilter::Both,
                required: CHECKPOINT_BLOB_REQUIRED,
                optional: CHECKPOINT_BLOB_OPTIONAL,
            },
            Self::FinishModelSwitch => FrameSchema {
                direction: DirectionFilter::RustToNode,
                required: FINISH_MODEL_SWITCH_REQUIRED,
                optional: NO_FIELDS,
            },
            Self::SwitchModelResult => FrameSchema {
                direction: DirectionFilter::NodeToRust,
                required: SWITCH_MODEL_RESULT_REQUIRED,
                optional: SWITCH_MODEL_RESULT_OPTIONAL,
            },
            Self::ExecEvent => FrameSchema {
                direction: DirectionFilter::NodeToRust,
                required: EXEC_EVENT_REQUIRED,
                optional: NO_FIELDS,
            },
            Self::InferenceRunRequest => FrameSchema {
                direction: DirectionFilter::NodeToRust,
                required: INFERENCE_RUN_REQUEST_REQUIRED,
                optional: NO_FIELDS,
            },
            Self::InferenceRunReady => FrameSchema {
                direction: DirectionFilter::RustToNode,
                required: INFERENCE_RUN_READY_REQUIRED,
                optional: INFERENCE_RUN_READY_OPTIONAL,
            },
            Self::InferenceInvoke => FrameSchema {
                direction: DirectionFilter::NodeToRust,
                required: INFERENCE_INVOKE_REQUIRED,
                optional: NO_FIELDS,
            },
            Self::InferenceStream => FrameSchema {
                direction: DirectionFilter::RustToNode,
                required: INFERENCE_STREAM_REQUIRED,
                optional: INFERENCE_STREAM_OPTIONAL,
            },
            Self::InferenceCancel => FrameSchema {
                direction: DirectionFilter::NodeToRust,
                required: INFERENCE_CANCEL_REQUIRED,
                optional: NO_FIELDS,
            },
            Self::InferenceCancelResult => FrameSchema {
                direction: DirectionFilter::RustToNode,
                required: INFERENCE_CANCEL_RESULT_REQUIRED,
                optional: NO_FIELDS,
            },
            Self::InferenceFinish => FrameSchema {
                direction: DirectionFilter::NodeToRust,
                required: INFERENCE_FINISH_REQUIRED,
                optional: NO_FIELDS,
            },
            Self::InferenceFinishResult => FrameSchema {
                direction: DirectionFilter::RustToNode,
                required: INFERENCE_FINISH_RESULT_REQUIRED,
                optional: NO_FIELDS,
            },
            Self::InferenceClientHeartbeat => FrameSchema {
                direction: DirectionFilter::NodeToRust,
                required: INFERENCE_HEARTBEAT_REQUIRED,
                optional: NO_FIELDS,
            },
            Self::InferenceHeartbeat => FrameSchema {
                direction: DirectionFilter::RustToNode,
                required: INFERENCE_HEARTBEAT_REQUIRED,
                optional: NO_FIELDS,
            },
            Self::AgentToolRequest => FrameSchema {
                direction: DirectionFilter::NodeToRust,
                required: AGENT_TOOL_REQUEST_REQUIRED,
                optional: NO_FIELDS,
            },
            Self::AgentToolCancel => FrameSchema {
                direction: DirectionFilter::NodeToRust,
                required: AGENT_TOOL_CANCEL_REQUIRED,
                optional: NO_FIELDS,
            },
            Self::AgentToolResult => FrameSchema {
                direction: DirectionFilter::RustToNode,
                required: AGENT_TOOL_RESULT_REQUIRED,
                optional: NO_FIELDS,
            },
            Self::Shutdown => FrameSchema {
                direction: DirectionFilter::RustToNode,
                required: SHUTDOWN_REQUIRED,
                optional: NO_FIELDS,
            },
            Self::ShutdownAck => FrameSchema {
                direction: DirectionFilter::NodeToRust,
                required: SHUTDOWN_ACK_REQUIRED,
                optional: NO_FIELDS,
            },
            Self::Error => FrameSchema {
                direction: DirectionFilter::Both,
                required: ERROR_REQUIRED,
                optional: ERROR_OPTIONAL,
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("frame-decode-error")]
    FrameDecode,
    #[error("frame-too-large")]
    FrameTooLarge,
    #[error("unknown-frame")]
    UnknownFrame,
    #[error("protocol-error: {0}")]
    Protocol(&'static str),
    #[error("unknown-response-id")]
    UnknownResponseId,
    #[error("response-map-full")]
    ResponseMapFull,
    #[error("ipc-eof")]
    Eof,
    #[error("ipc-eof (half frame)")]
    HalfFrame,
    #[error("ipc-backpressure-timeout")]
    BackpressureTimeout,
    #[error("stdout-protocol-error")]
    StdoutProtocol,
    #[error("shutdown-in-progress")]
    Shutdown,
    #[error("closed")]
    Closed,
    #[error("ipc-io-error: {0}")]
    Io(String),
}

impl Error {
    pub fn code(&self) -> &'static str {
        match self {
            Self::FrameDecode => "frame-decode-error",
            Self::FrameTooLarge => "frame-too-large",
            Self::UnknownFrame => "unknown-frame",
            Self::Protocol(_) => "protocol-error",
            Self::UnknownResponseId => "unknown-response-id",
            Self::ResponseMapFull => "response-map-full",
            Self::Eof | Self::HalfFrame => "ipc-eof",
            Self::BackpressureTimeout => "ipc-backpressure-timeout",
            Self::StdoutProtocol => "stdout-protocol-error",
            Self::Shutdown => "shutdown-in-progress",
            Self::Closed | Self::Io(_) => "local-loop-unavailable",
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Retry {
    Never,
    NewRequest,
    ExplicitModel,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BridgeError {
    pub code: String,
    pub message: String,
    pub retry: Retry,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub details: Vec<crate::cursor::protocol::connect::ConnectErrorDetail>,
}

/// A decoded frame. `fields` excludes `data_base64`; the bytes live in `binary`.
#[derive(Clone, Debug)]
pub struct Frame {
    kind: FrameType,
    fields: Map<String, Value>,
    binary: Option<Vec<u8>>,
    wire_bytes: usize,
}

impl Frame {
    pub fn kind(&self) -> FrameType {
        self.kind
    }

    pub fn lifecycle_id(&self) -> &str {
        self.fields
            .get("lifecycle_id")
            .and_then(Value::as_str)
            .expect("validated lifecycle_id")
    }

    pub fn field(&self, key: &str) -> Option<&Value> {
        self.fields.get(key)
    }

    pub fn string(&self, key: &str) -> Option<&str> {
        self.field(key).and_then(Value::as_str)
    }

    pub fn u64(&self, key: &str) -> Option<u64> {
        self.field(key).and_then(Value::as_u64)
    }

    pub fn binary(&self) -> Option<&[u8]> {
        self.binary.as_deref()
    }

    /// Bytes this frame occupied on the wire, including the length prefix.
    pub fn wire_bytes(&self) -> usize {
        self.wire_bytes
    }

    /// Reconstructs the decoded JSON payload, including `data_base64`.
    pub fn to_value(&self) -> Value {
        let mut object = self.fields.clone();
        if let Some(binary) = &self.binary {
            object.insert("data_base64".into(), Value::String(STANDARD.encode(binary)));
        }
        Value::Object(object)
    }

    /// Parses the bridge error carried by an `error` frame (top-level fields)
    /// or by the nullable `error` object on a result frame.
    pub fn bridge_error(&self) -> Option<BridgeError> {
        let value = if self.kind == FrameType::Error {
            let mut object = Map::new();
            for key in ["code", "message", "retry"] {
                object.insert(key.into(), self.fields.get(key)?.clone());
            }
            Value::Object(object)
        } else {
            self.fields.get("error")?.clone()
        };
        serde_json::from_value(value).ok()
    }
}

/// A frame built by Rust. Encoding validates the same envelope the decoder
/// enforces, so an invalid outbound frame never reaches the pipe.
#[derive(Clone, Debug)]
pub struct OutboundFrame {
    kind: FrameType,
    direction: Direction,
    lifecycle_id: String,
    fields: Map<String, Value>,
    binary: Option<Vec<u8>>,
}

impl OutboundFrame {
    pub fn new(kind: FrameType, lifecycle_id: impl Into<String>) -> Self {
        Self {
            kind,
            direction: Direction::RustToNode,
            lifecycle_id: lifecycle_id.into(),
            fields: Map::new(),
            binary: None,
        }
    }

    /// Builds a frame in the Node-to-Rust direction. Production Rust only
    /// sends `RustToNode`; protocol fixtures use this for the Node side.
    pub fn from_node(kind: FrameType, lifecycle_id: impl Into<String>) -> Self {
        Self {
            kind,
            direction: Direction::NodeToRust,
            lifecycle_id: lifecycle_id.into(),
            fields: Map::new(),
            binary: None,
        }
    }

    pub fn string(mut self, key: &'static str, value: impl Into<String>) -> Self {
        self.fields.insert(key.into(), Value::String(value.into()));
        self
    }

    pub fn value(mut self, key: &'static str, value: Value) -> Self {
        self.fields.insert(key.into(), value);
        self
    }

    pub fn binary(mut self, value: impl Into<Vec<u8>>) -> Self {
        self.binary = Some(value.into());
        self
    }

    pub fn lifecycle_id(&self) -> &str {
        &self.lifecycle_id
    }

    pub fn direction(&self) -> Direction {
        self.direction
    }

    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        if self.binary.is_some() && self.fields.contains_key("data_base64") {
            return Err(Error::FrameDecode);
        }
        if self
            .fields
            .get("data_base64")
            .is_some_and(|value| !value.is_null())
        {
            return Err(Error::FrameDecode);
        }
        let mut payload = self.fields.clone();
        payload.insert("protocol_version".into(), Value::from(PROTOCOL_VERSION));
        payload.insert("type".into(), Value::String(self.kind.as_str().into()));
        payload.insert(
            "lifecycle_id".into(),
            Value::String(self.lifecycle_id.clone()),
        );
        let mut encoded_binary = None;
        if let Some(binary) = &self.binary {
            if binary.len() > BINARY_MAX {
                return Err(Error::FrameTooLarge);
            }
            let text = STANDARD.encode(binary);
            payload.insert("data_base64".into(), Value::String(text.clone()));
            encoded_binary = Some(text);
        }
        validate_envelope(&Value::Object(payload.clone()), self.direction)?;
        encode_payload(&payload, encoded_binary.as_deref())
    }
}

fn validate_envelope(value: &Value, direction: Direction) -> Result<FrameType, Error> {
    let object = value.as_object().ok_or(Error::FrameDecode)?;
    match object.get("protocol_version") {
        Some(Value::Number(number)) if number.as_u64() == Some(PROTOCOL_VERSION) => {}
        _ => return Err(Error::FrameDecode),
    }
    let Some(Value::String(type_name)) = object.get("type") else {
        return Err(Error::FrameDecode);
    };
    let kind = FrameType::parse(type_name).ok_or(Error::UnknownFrame)?;
    let schema = kind.schema();
    if !schema.direction.accepts(direction) {
        return Err(Error::UnknownFrame);
    }
    let Some(lifecycle_id) = object.get("lifecycle_id") else {
        return Err(Error::FrameDecode);
    };
    validate_field(lifecycle_id, field(FieldKind::Id))?;

    let mut allowed: BTreeSet<&str> = BTreeSet::new();
    allowed.extend(COMMON_REQUIRED);
    allowed.extend(schema.required.iter().map(|(name, _)| *name));
    allowed.extend(schema.optional.iter().map(|(name, _)| *name));
    for key in object.keys() {
        if !allowed.contains(key.as_str()) {
            return Err(Error::FrameDecode);
        }
    }
    for (name, spec) in schema.required {
        let Some(value) = object.get(*name) else {
            return Err(Error::FrameDecode);
        };
        validate_field(value, *spec)?;
    }
    for (name, spec) in schema.optional {
        if let Some(value) = object.get(*name) {
            validate_field(value, *spec)?;
        }
    }
    match kind {
        FrameType::RunRequest | FrameType::InferenceRunRequest => {
            let selection = object
                .get("model_selection")
                .and_then(Value::as_object)
                .ok_or(Error::FrameDecode)?;
            if selection.get("kind").and_then(Value::as_str) != Some("local") {
                return Err(Error::Protocol(
                    "local-loop frames require a local model selection",
                ));
            }
        }
        FrameType::AgentToolResult => {
            let data = object.get("data_base64").cloned().unwrap_or(Value::Null);
            let error = object.get("error").cloned().unwrap_or(Value::Null);
            if data.is_null() == error.is_null() {
                return Err(Error::FrameDecode);
            }
        }
        FrameType::TurnAdmission => {
            let status = object
                .get("status")
                .and_then(Value::as_str)
                .ok_or(Error::FrameDecode)?;
            let error_null = object.get("error").is_some_and(Value::is_null);
            if (status == "accepted") != error_null {
                return Err(Error::FrameDecode);
            }
        }
        FrameType::TurnEnd => {
            let outcome = object
                .get("outcome")
                .and_then(Value::as_str)
                .ok_or(Error::FrameDecode)?;
            let reason = object
                .get("reason")
                .and_then(Value::as_str)
                .ok_or(Error::FrameDecode)?;
            let error_null = object.get("error").is_some_and(Value::is_null);
            let valid = match outcome {
                "completed" => reason == "completed" && error_null,
                "cancelled" => TURN_CANCELLED_REASONS.contains(&reason) && !error_null,
                "error" => TURN_ERROR_REASONS.contains(&reason) && !error_null,
                _ => false,
            };
            if !valid {
                return Err(Error::FrameDecode);
            }
        }
        FrameType::ShutdownAck => {
            let status = object
                .get("status")
                .and_then(Value::as_str)
                .ok_or(Error::FrameDecode)?;
            let error_null = object.get("error").is_some_and(Value::is_null);
            let turns = object
                .get("turns")
                .and_then(Value::as_array)
                .ok_or(Error::FrameDecode)?;
            let mut all_settled = true;
            let mut all_drained = true;
            for turn in turns {
                let settlement = turn
                    .get("settlement")
                    .and_then(Value::as_str)
                    .ok_or(Error::FrameDecode)?;
                let drain = turn
                    .get("drain_status")
                    .and_then(Value::as_str)
                    .ok_or(Error::FrameDecode)?;
                if settlement != "settled" {
                    all_settled = false;
                }
                if !matches!(drain, "drained" | "not_applicable") {
                    all_drained = false;
                }
            }
            let valid = match status {
                "clean" => error_null && all_settled && all_drained,
                "forced" => !error_null && all_settled,
                "failed" => !error_null,
                _ => false,
            };
            if !valid {
                return Err(Error::FrameDecode);
            }
        }
        FrameType::CheckpointBarrier => {
            let mode = object
                .get("mode")
                .and_then(Value::as_str)
                .ok_or(Error::FrameDecode)?;
            let present = |key: &str| object.get(key).is_some_and(|value| !value.is_null());
            if mode == "export_latest" {
                if !present("request_id") || !present("session_id") || !present("turn_id") {
                    return Err(Error::FrameDecode);
                }
                if present("expected_cancellation") {
                    return Err(Error::FrameDecode);
                }
            } else {
                if !present("request_id")
                    || !present("session_id")
                    || !present("expected_cancellation")
                {
                    return Err(Error::FrameDecode);
                }
                for key in [
                    "allow_create",
                    "data_base64",
                    "model_selection",
                    "model_config_fingerprint",
                    "conversation_identity",
                    "workspace_override",
                ] {
                    if !object.contains_key(key) {
                        return Err(Error::FrameDecode);
                    }
                }
                let selection = object
                    .get("model_selection")
                    .and_then(Value::as_object)
                    .ok_or(Error::FrameDecode)?;
                if selection.get("kind").and_then(Value::as_str) != Some("local") {
                    return Err(Error::Protocol(
                        "reconcile_client requires a local model selection",
                    ));
                }
            }
        }
        FrameType::CheckpointResult => {
            object
                .get("mode")
                .and_then(Value::as_str)
                .ok_or(Error::FrameDecode)?;
            let has_error = object.get("error").is_some_and(|value| !value.is_null());
            let no_session = object.get("session_id").is_none_or(Value::is_null);
            if has_error != no_session {
                return Err(Error::FrameDecode);
            }
        }
        FrameType::SwitchModelResult => {
            let status = object
                .get("status")
                .and_then(Value::as_str)
                .ok_or(Error::FrameDecode)?;
            let error_null = object.get("error").is_none_or(Value::is_null);
            if (status == "error") != !error_null {
                return Err(Error::FrameDecode);
            }
        }
        FrameType::CheckpointBlob => {
            let correlation = object
                .get("correlation_id")
                .is_some_and(|value| !value.is_null());
            let response = object
                .get("response_to")
                .is_some_and(|value| !value.is_null());
            if correlation == response {
                return Err(Error::FrameDecode);
            }
        }
        FrameType::FinishModelSwitch => {
            let code = object
                .get("reason")
                .and_then(Value::as_object)
                .and_then(|reason| reason.get("code"))
                .and_then(Value::as_str);
            if code != Some("model-switch") {
                return Err(Error::FrameDecode);
            }
        }
        _ => {}
    }
    Ok(kind)
}

fn validate_field(value: &Value, spec: FieldSpec) -> Result<(), Error> {
    if value.is_null() {
        return if spec.nullable {
            Ok(())
        } else {
            Err(Error::FrameDecode)
        };
    }
    match spec.kind {
        FieldKind::Id => text_value(value, 1, 512),
        FieldKind::Sha256 => {
            let Some(text) = value.as_str() else {
                return Err(Error::FrameDecode);
            };
            if text.len() != 64
                || !text
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
            {
                return Err(Error::FrameDecode);
            }
            Ok(())
        }
        FieldKind::EventId => {
            let Some(text) = value.as_str() else {
                return Err(Error::FrameDecode);
            };
            let bytes = text.as_bytes();
            if bytes.is_empty() || bytes[0] == b'0' || !bytes.iter().all(u8::is_ascii_digit) {
                return Err(Error::FrameDecode);
            }
            let number: u64 = text.parse().map_err(|_| Error::FrameDecode)?;
            if number == 0 || number > MAX_EVENT_ID {
                return Err(Error::FrameDecode);
            }
            Ok(())
        }
        FieldKind::Correlation | FieldKind::SwitchRevision => {
            let Some(number) = value.as_u64() else {
                return Err(Error::FrameDecode);
            };
            if number == 0 || number > u64::from(u32::MAX) {
                return Err(Error::FrameDecode);
            }
            Ok(())
        }
        FieldKind::Bytes => {
            let Some(text) = value.as_str() else {
                return Err(Error::FrameDecode);
            };
            if text.len() > BASE64_MAX || !canonical_base64(text) {
                return Err(Error::FrameDecode);
            }
            let bytes = STANDARD.decode(text).map_err(|_| Error::FrameDecode)?;
            if bytes.len() > BINARY_MAX {
                return Err(Error::FrameTooLarge);
            }
            Ok(())
        }
        FieldKind::String { min, max } => text_value(value, min, max),
        FieldKind::Enum(allowed) => {
            let Some(text) = value.as_str() else {
                return Err(Error::FrameDecode);
            };
            if allowed.contains(&text) {
                Ok(())
            } else {
                Err(Error::FrameDecode)
            }
        }
        FieldKind::Object(validate) | FieldKind::NullableObject(validate) => {
            if !value.is_object() {
                return Err(Error::FrameDecode);
            }
            validate(value)
        }
        FieldKind::Usage => {
            let Some(object) = value.as_object() else {
                return Err(Error::FrameDecode);
            };
            for entry in object.values() {
                let Some(number) = entry.as_u64() else {
                    return Err(Error::FrameDecode);
                };
                if number > MAX_EVENT_ID {
                    return Err(Error::FrameDecode);
                }
            }
            Ok(())
        }
        FieldKind::Bool => {
            if value.is_boolean() {
                Ok(())
            } else {
                Err(Error::FrameDecode)
            }
        }
        FieldKind::Array(validate) => {
            if !value.is_array() {
                return Err(Error::FrameDecode);
            }
            validate(value)
        }
        FieldKind::StringList { max } => {
            let Some(values) = value.as_array() else {
                return Err(Error::FrameDecode);
            };
            if values.len() > max {
                return Err(Error::FrameDecode);
            }
            let mut previous: Option<&str> = None;
            for entry in values {
                let Some(text) = entry.as_str() else {
                    return Err(Error::FrameDecode);
                };
                if text.is_empty() || text.len() > 512 || text.contains('\0') {
                    return Err(Error::FrameDecode);
                }
                if previous.is_some_and(|prior| prior >= text) {
                    return Err(Error::FrameDecode);
                }
                previous = Some(text);
            }
            Ok(())
        }
    }
}

fn text_value(value: &Value, min: usize, max: usize) -> Result<(), Error> {
    let Some(text) = value.as_str() else {
        return Err(Error::FrameDecode);
    };
    let length = text.len();
    if length < min || length > max || text.contains('\0') {
        return Err(Error::FrameDecode);
    }
    Ok(())
}

fn canonical_base64(text: &str) -> bool {
    if !text.len().is_multiple_of(4)
        || !text.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || byte == b'+' || byte == b'/' || byte == b'='
        })
    {
        return false;
    }
    let Ok(bytes) = STANDARD.decode(text) else {
        return false;
    };
    STANDARD.encode(bytes) == text
}

fn exact_object<'a>(
    value: &'a Value,
    required: &[&str],
    optional: &[&str],
) -> Result<&'a Map<String, Value>, Error> {
    let object = value.as_object().ok_or(Error::FrameDecode)?;
    for key in required {
        if !object.contains_key(*key) {
            return Err(Error::FrameDecode);
        }
    }
    for key in object.keys() {
        if !required.contains(&key.as_str()) && !optional.contains(&key.as_str()) {
            return Err(Error::FrameDecode);
        }
    }
    Ok(object)
}

fn validate_turn_drain(value: &Value) -> Result<(), Error> {
    let object = exact_object(value, &["status", "pending_exec_ids"], &[])?;
    let status = object
        .get("status")
        .and_then(Value::as_str)
        .ok_or(Error::FrameDecode)?;
    validate_field(
        object.get("status").expect("required"),
        field(FieldKind::Enum(TURN_DRAIN_STATUSES)),
    )?;
    let ids = object
        .get("pending_exec_ids")
        .and_then(Value::as_array)
        .ok_or(Error::FrameDecode)?;
    if ids.len() > 256 {
        return Err(Error::FrameDecode);
    }
    let mut seen = BTreeSet::new();
    for id in ids {
        let Some(number) = id.as_u64() else {
            return Err(Error::FrameDecode);
        };
        if number > MAX_EVENT_ID || !seen.insert(number) {
            return Err(Error::FrameDecode);
        }
    }
    match status {
        "drained" | "not_applicable" => {
            if !seen.is_empty() {
                return Err(Error::FrameDecode);
            }
        }
        "timeout" | "disconnected" => {
            if seen.is_empty() {
                return Err(Error::FrameDecode);
            }
        }
        _ => return Err(Error::FrameDecode),
    }
    Ok(())
}

fn validate_shutdown_turns(value: &Value) -> Result<(), Error> {
    let turns = value.as_array().ok_or(Error::FrameDecode)?;
    if turns.len() > 256 {
        return Err(Error::FrameDecode);
    }
    let mut seen = BTreeSet::new();
    for turn in turns {
        let object = exact_object(
            turn,
            &["request_id", "turn_id", "settlement", "drain_status"],
            &[],
        )?;
        let request_id = object
            .get("request_id")
            .and_then(Value::as_str)
            .ok_or(Error::FrameDecode)?;
        let turn_id = object
            .get("turn_id")
            .and_then(Value::as_str)
            .ok_or(Error::FrameDecode)?;
        validate_field(
            object.get("request_id").expect("required"),
            field(FieldKind::Id),
        )?;
        validate_field(
            object.get("turn_id").expect("required"),
            field(FieldKind::Id),
        )?;
        validate_field(
            object.get("settlement").expect("required"),
            field(FieldKind::Enum(SHUTDOWN_SETTLEMENTS)),
        )?;
        validate_field(
            object.get("drain_status").expect("required"),
            field(FieldKind::Enum(TURN_DRAIN_STATUSES)),
        )?;
        if !seen.insert((request_id.to_owned(), turn_id.to_owned())) {
            return Err(Error::FrameDecode);
        }
    }
    Ok(())
}

fn validate_cancel_reason(value: &Value) -> Result<(), Error> {
    let object = exact_object(value, &["code", "message"], &[])?;
    let code = object
        .get("code")
        .and_then(Value::as_str)
        .ok_or(Error::FrameDecode)?;
    if !CANCEL_CODES.contains(&code) {
        return Err(Error::FrameDecode);
    }
    validate_field(object.get("message").expect("required"), text(0, 4096))
}

fn validate_run_cancel_reason(value: &Value) -> Result<(), Error> {
    validate_cancel_reason(value)?;
    if value.get("code").and_then(Value::as_str) == Some("model-switch") {
        return Err(Error::FrameDecode);
    }
    Ok(())
}

fn validate_bridge_error(value: &Value) -> Result<(), Error> {
    let object = exact_object(value, &["code", "message", "retry"], &["details"])?;
    if let Some(details) = object.get("details") {
        for detail in details.as_array().ok_or(Error::FrameDecode)? {
            let detail = exact_object(detail, &["type", "value"], &[])?;
            validate_field(&detail["type"], text(1, 1024))?;
            validate_field(&detail["value"], text(0, 49152))?;
            let value = detail["value"].as_str().ok_or(Error::FrameDecode)?;
            let bytes = STANDARD.decode(value).map_err(|_| Error::FrameDecode)?;
            if STANDARD.encode(bytes) != value {
                return Err(Error::FrameDecode);
            }
        }
    }
    validate_field(object.get("code").expect("required"), text(1, 64))?;
    validate_field(object.get("message").expect("required"), text(0, 4096))?;
    validate_field(
        object.get("retry").expect("required"),
        field(FieldKind::Enum(RETRY_ACTIONS)),
    )
}

fn validate_model_selection(value: &Value) -> Result<(), Error> {
    let object = value.as_object().ok_or(Error::FrameDecode)?;
    match object.get("kind").and_then(Value::as_str) {
        Some("local") => validate_field(object.get("id").ok_or(Error::FrameDecode)?, text(1, 512))?,
        Some("official") => {
            validate_field(object.get("model").ok_or(Error::FrameDecode)?, text(1, 512))?
        }
        _ => return Err(Error::FrameDecode),
    }
    if let Some(parameters) = object.get("parameters") {
        if !parameters.is_object() {
            return Err(Error::FrameDecode);
        }
    }
    Ok(())
}

fn validate_conversation_identity(value: &Value) -> Result<(), Error> {
    let object = exact_object(
        value,
        &[
            "subagent_kind",
            "parent_conversation_id",
            "parent_tool_call_id",
        ],
        &["root_conversation_id"],
    )?;
    let mut filled = 0;
    for key in [
        "subagent_kind",
        "parent_conversation_id",
        "parent_tool_call_id",
    ] {
        let entry = object.get(key).expect("required");
        if !entry.is_null() {
            validate_field(entry, text(1, 512))?;
            filled += 1;
        }
    }
    if filled != 0 && filled != 3 {
        return Err(Error::FrameDecode);
    }
    if let Some(root) = object
        .get("root_conversation_id")
        .filter(|value| !value.is_null())
    {
        if filled == 0 {
            return Err(Error::FrameDecode);
        }
        validate_field(root, text(1, 512))?;
    }
    Ok(())
}

fn validate_workspace_override(value: &Value) -> Result<(), Error> {
    let object = exact_object(
        value,
        &[
            "repo_root",
            "worktree_path",
            "branch",
            "base_commit",
            "remote",
        ],
        &[],
    )?;
    for key in ["repo_root", "worktree_path", "branch", "base_commit"] {
        validate_field(object.get(key).expect("required"), text(1, 4096))?;
    }
    validate_field(
        object.get("remote").expect("required"),
        field(FieldKind::Bool),
    )
}

fn validate_switch_delivery(value: &Value) -> Result<(), Error> {
    let object = exact_object(
        value,
        &[
            "request_id",
            "turn_id",
            "event_id",
            "checkpoint_update_base64",
        ],
        &[],
    )?;
    validate_field(object.get("request_id").expect("required"), text(1, 512))?;
    validate_field(object.get("turn_id").expect("required"), text(1, 512))?;
    validate_field(
        object.get("event_id").expect("required"),
        field(FieldKind::EventId),
    )?;
    validate_field(
        object.get("checkpoint_update_base64").expect("required"),
        field(FieldKind::Bytes),
    )
}

fn validate_expected_cancellation(value: &Value) -> Result<(), Error> {
    let object = exact_object(
        value,
        &["switch_id", "request_id", "turn_id", "reason"],
        &[],
    )?;
    for key in ["switch_id", "request_id", "turn_id"] {
        validate_field(object.get(key).expect("required"), text(1, 512))?;
    }
    if object.get("reason").and_then(Value::as_str) != Some("model-switch") {
        return Err(Error::FrameDecode);
    }
    Ok(())
}

fn encode_payload(
    payload: &Map<String, Value>,
    encoded_binary: Option<&str>,
) -> Result<Vec<u8>, Error> {
    let body =
        serde_json::to_vec(&Value::Object(payload.clone())).map_err(|_| Error::FrameDecode)?;
    let binary_len = encoded_binary.map_or(0, str::len);
    if body.len() > MAX_FRAME_BYTES {
        return Err(Error::FrameTooLarge);
    }
    if body.len() - binary_len > ENVELOPE_MAX {
        return Err(Error::FrameTooLarge);
    }
    let mut wire = Vec::with_capacity(4 + body.len());
    wire.extend_from_slice(&(body.len() as u32).to_be_bytes());
    wire.extend_from_slice(&body);
    Ok(wire)
}

/// Decodes one complete wire unit. Trailing bytes are a framing error.
pub fn decode_frame(wire: &[u8], direction: Direction) -> Result<Frame, Error> {
    if wire.len() < 4 {
        return Err(Error::Eof);
    }
    let declared = u32::from_be_bytes([wire[0], wire[1], wire[2], wire[3]]) as usize;
    if declared > MAX_FRAME_BYTES {
        return Err(Error::FrameTooLarge);
    }
    if declared == 0 {
        return Err(Error::FrameDecode);
    }
    if wire.len() < declared + 4 {
        return Err(Error::Eof);
    }
    if wire.len() != declared + 4 {
        return Err(Error::FrameDecode);
    }
    decode_body(&wire[4..], direction, declared + 4)
}

fn decode_body(body: &[u8], direction: Direction, wire_bytes: usize) -> Result<Frame, Error> {
    if body.len() > MAX_FRAME_BYTES {
        return Err(Error::FrameTooLarge);
    }
    let value: Value = serde_json::from_slice(body).map_err(|_| Error::FrameDecode)?;
    let mut object = match value {
        Value::Object(object) => object,
        _ => return Err(Error::FrameDecode),
    };
    let kind = validate_envelope(&Value::Object(object.clone()), direction)?;
    let binary = match object.remove("data_base64") {
        Some(Value::String(text)) => {
            if text.len() > BASE64_MAX || body.len() - text.len() > ENVELOPE_MAX {
                return Err(Error::FrameTooLarge);
            }
            let bytes = STANDARD.decode(&text).map_err(|_| Error::FrameDecode)?;
            if bytes.len() > BINARY_MAX {
                return Err(Error::FrameTooLarge);
            }
            if STANDARD.encode(&bytes) != text {
                return Err(Error::FrameDecode);
            }
            Some(bytes)
        }
        Some(Value::Null) => None,
        Some(_) => return Err(Error::FrameDecode),
        None => None,
    };
    if binary.is_none() && body.len() > ENVELOPE_MAX {
        return Err(Error::FrameTooLarge);
    }
    Ok(Frame {
        kind,
        fields: object,
        binary,
        wire_bytes,
    })
}

/// Streaming reader for one direction. A clean EOF at a frame boundary is
/// distinct from a half frame; both stop reading, only the latter is
/// `ipc-eof` protocol failure.
pub struct FrameReader<R> {
    inner: R,
}

impl<R: AsyncRead + Unpin> FrameReader<R> {
    pub fn new(inner: R) -> Self {
        Self { inner }
    }

    pub async fn read(&mut self, direction: Direction) -> Result<Frame, Error> {
        let mut prefix = [0u8; 4];
        let mut read = 0;
        while read < 4 {
            match self.inner.read(&mut prefix[read..]).await {
                Ok(0) if read == 0 => return Err(Error::Eof),
                Ok(0) => return Err(Error::HalfFrame),
                Ok(count) => read += count,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(Error::Io(error.to_string())),
            }
        }
        let declared = u32::from_be_bytes(prefix) as usize;
        if declared > MAX_FRAME_BYTES {
            return Err(Error::FrameTooLarge);
        }
        if declared == 0 {
            return Err(Error::FrameDecode);
        }
        let mut body = vec![0u8; declared];
        let mut read = 0;
        while read < declared {
            match self.inner.read(&mut body[read..]).await {
                Ok(0) => return Err(Error::HalfFrame),
                Ok(count) => read += count,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(Error::Io(error.to_string())),
            }
        }
        decode_body(&body, direction, declared + 4)
    }
}

/// Node stdout: malformed framing is pollution and ends the lifecycle. A
/// well-framed but unknown/unsupported frame keeps its protocol error code.
pub async fn read_node_frame<R: AsyncRead + Unpin>(
    reader: &mut FrameReader<R>,
) -> Result<Frame, Error> {
    reader
        .read(Direction::NodeToRust)
        .await
        .map_err(|error| match error {
            Error::FrameDecode | Error::FrameTooLarge => Error::StdoutProtocol,
            other => other,
        })
}

/// The Rust side has already sent `hello`; only `hello_ready` is accepted
/// until the lifecycle is running.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Handshake {
    state: HandshakeState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HandshakeState {
    AwaitingReady,
    Running,
}

impl Default for Handshake {
    fn default() -> Self {
        Self {
            state: HandshakeState::AwaitingReady,
        }
    }
}

impl Handshake {
    pub fn accept(&mut self, kind: FrameType) -> Result<(), Error> {
        match (self.state, kind) {
            (HandshakeState::AwaitingReady, FrameType::HelloReady) => {
                self.state = HandshakeState::Running;
                Ok(())
            }
            (HandshakeState::Running, FrameType::Hello | FrameType::HelloReady) => {
                Err(Error::Protocol("duplicate handshake"))
            }
            (HandshakeState::AwaitingReady, _) => {
                Err(Error::Protocol("frame before handshake completed"))
            }
            (HandshakeState::Running, _) => Ok(()),
        }
    }

    pub fn running(&self) -> bool {
        self.state == HandshakeState::Running
    }
}

/// Values Rust sends in `hello`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hello {
    pub client_version: String,
    pub target: String,
    pub storage_dir: String,
    pub data_dir: String,
    pub model_catalog_version: String,
    pub node_version: String,
    pub runtime_sha256: String,
    pub manifest_sha256: String,
}

impl Hello {
    pub fn write(self, frame: OutboundFrame) -> OutboundFrame {
        frame
            .string("client_version", self.client_version)
            .string("target", self.target)
            .string("storage_dir", self.storage_dir)
            .string("data_dir", self.data_dir)
            .string("model_catalog_version", self.model_catalog_version)
            .string("node_version", self.node_version)
            .string("runtime_sha256", self.runtime_sha256)
            .string("manifest_sha256", self.manifest_sha256)
    }
}

/// The three values Node echoes in `hello_ready`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HelloReady {
    pub client_version: String,
    pub target: String,
    pub manifest_sha256: String,
}

impl HelloReady {
    pub fn from_frame(frame: &Frame) -> Result<Self, Error> {
        Ok(Self {
            client_version: frame
                .string("client_version")
                .ok_or(Error::FrameDecode)?
                .to_owned(),
            target: frame.string("target").ok_or(Error::FrameDecode)?.to_owned(),
            manifest_sha256: frame
                .string("manifest_sha256")
                .ok_or(Error::FrameDecode)?
                .to_owned(),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Completion {
    Complete,
    Stale,
    Unknown,
}

#[derive(Debug, Default)]
pub struct ResponseTracker {
    high_water: u32,
    live: BTreeSet<u32>,
}

impl ResponseTracker {
    pub fn allocate(&mut self) -> Result<u32, Error> {
        if self.high_water == u32::MAX {
            return Err(Error::Protocol("correlation ids exhausted"));
        }
        if self.live.len() >= RESPONSE_MAP_MAX {
            return Err(Error::ResponseMapFull);
        }
        self.high_water += 1;
        self.live.insert(self.high_water);
        Ok(self.high_water)
    }

    pub fn complete(&mut self, response_to: u32) -> Completion {
        if self.live.remove(&response_to) {
            return Completion::Complete;
        }
        if response_to <= self.high_water {
            return Completion::Stale;
        }
        Completion::Unknown
    }
}

/// Per-direction response maps. A response completes the tracker of the
/// direction that allocated the correlation id.
#[derive(Debug, Default)]
pub struct ResponseMap {
    rust_to_node: parking_lot::Mutex<ResponseTracker>,
    node_to_rust: parking_lot::Mutex<ResponseTracker>,
}

impl ResponseMap {
    pub fn allocate(&self, direction: Direction) -> Result<u32, Error> {
        self.tracker(direction).lock().allocate()
    }

    pub fn complete(&self, direction: Direction, response_to: u32) -> Completion {
        self.tracker(direction).lock().complete(response_to)
    }

    fn tracker(&self, direction: Direction) -> &parking_lot::Mutex<ResponseTracker> {
        match direction {
            Direction::RustToNode => &self.rust_to_node,
            Direction::NodeToRust => &self.node_to_rust,
        }
    }
}

/// Frames and wire bytes admitted but not yet written to the child pipe.
#[derive(Clone)]
pub struct WriteBudget {
    frames: std::sync::Arc<Semaphore>,
    bytes: std::sync::Arc<Semaphore>,
    admission: Duration,
}

#[derive(Debug)]
pub struct WritePermit {
    _frame: OwnedSemaphorePermit,
    _bytes: OwnedSemaphorePermit,
}

impl WriteBudget {
    pub fn new(max_frames: usize, max_bytes: usize, admission: Duration) -> Self {
        Self {
            frames: std::sync::Arc::new(Semaphore::new(max_frames)),
            bytes: std::sync::Arc::new(Semaphore::new(max_bytes)),
            admission,
        }
    }

    pub fn standard() -> Self {
        Self::new(QUEUE_MAX_FRAMES, QUEUE_MAX_BYTES, ADMISSION_TIMEOUT)
    }

    pub async fn admit(&self, wire_bytes: usize) -> Result<WritePermit, Error> {
        if wire_bytes > MAX_WIRE_BYTES || wire_bytes > u32::MAX as usize {
            return Err(Error::FrameTooLarge);
        }
        let frames = self.frames.clone();
        let bytes = self.bytes.clone();
        let (frame, byte) = tokio::time::timeout(self.admission, async move {
            let frame = frames.acquire_owned().await.map_err(|_| Error::Closed)?;
            let byte = bytes
                .acquire_many_owned(wire_bytes as u32)
                .await
                .map_err(|_| Error::Closed)?;
            Ok::<_, Error>((frame, byte))
        })
        .await
        .map_err(|_| Error::BackpressureTimeout)??;
        Ok(WritePermit {
            _frame: frame,
            _bytes: byte,
        })
    }
}

/// Frames read from Node but not yet consumed by the bridge. The reader blocks
/// instead of buffering past the limit.
#[derive(Clone)]
pub struct InboundBudget {
    frames: std::sync::Arc<Semaphore>,
    bytes: std::sync::Arc<Semaphore>,
}

#[derive(Debug)]
pub struct InboundPermit {
    _frame: OwnedSemaphorePermit,
    _bytes: OwnedSemaphorePermit,
}

impl InboundBudget {
    pub fn new(max_frames: usize, max_bytes: usize) -> Self {
        Self {
            frames: std::sync::Arc::new(Semaphore::new(max_frames)),
            bytes: std::sync::Arc::new(Semaphore::new(max_bytes)),
        }
    }

    pub fn standard() -> Self {
        Self::new(QUEUE_MAX_FRAMES, QUEUE_MAX_BYTES)
    }

    pub async fn admit(&self, wire_bytes: usize) -> Result<InboundPermit, Error> {
        if wire_bytes > u32::MAX as usize {
            return Err(Error::FrameTooLarge);
        }
        let frame = self
            .frames
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| Error::Closed)?;
        let byte = self
            .bytes
            .clone()
            .acquire_many_owned(wire_bytes as u32)
            .await
            .map_err(|_| Error::Closed)?;
        Ok(InboundPermit {
            _frame: frame,
            _bytes: byte,
        })
    }
}

#[cfg(test)]
#[path = "../tests/unit/local_loop/ipc.rs"]
mod tests;
