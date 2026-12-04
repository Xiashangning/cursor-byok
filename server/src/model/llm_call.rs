//! Provider-invocation call records exposed by Control and persisted in SQLite.
use serde::{Deserialize, Serialize};

use super::ProviderType;

/// One real provider dispatch, persisted as a running row before the request is
/// sent. `provider_call_index` starts at 0 inside one canonical invocation.
#[derive(Clone, Debug)]
pub struct NewLlmCall {
    pub call_id: String,
    pub invocation_id: String,
    pub conversation_id: String,
    pub provider_call_index: i64,
    /// Absent for plugin providers that have no `model_configs` row.
    pub model_hash: Option<String>,
    pub provider_type: ProviderType,
    pub provider_url: String,
    pub request_type: ProviderType,
    pub request_url: String,
    pub model_id: String,
    pub display_name: String,
    pub reasoning_effort: Option<String>,
    pub context_window_tokens: Option<u64>,
    pub fast: bool,
    pub message_count: usize,
    pub tool_count: usize,
    pub detailed: bool,
}

/// Serialized row of `llm_calls`; the Calls list and detail share this shape.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct LlmCallSummary {
    pub call_id: String,
    pub invocation_id: String,
    pub conversation_id: String,
    pub provider_call_index: i64,
    pub model_hash: Option<String>,
    pub provider_type: String,
    pub provider_url: String,
    pub request_type: String,
    pub request_url: String,
    pub model_id: String,
    pub display_name: String,
    pub status: String,
    pub finish_reason: Option<String>,
    pub created_at_ms: i64,
    pub request_started_at_ms: Option<i64>,
    pub response_headers_at_ms: Option<i64>,
    pub first_event_at_ms: Option<i64>,
    pub first_text_at_ms: Option<i64>,
    pub first_valid_response_at_ms: Option<i64>,
    pub finished_at_ms: Option<i64>,
    pub ttfb_ms: Option<i64>,
    pub ttft_ms: Option<i64>,
    pub ttfr_ms: Option<i64>,
    pub duration_ms: Option<i64>,
    pub input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub total_tokens: Option<i64>,
    pub cache_read_tokens: Option<i64>,
    pub cache_write_tokens: Option<i64>,
    pub reasoning_tokens: Option<i64>,
    pub usage: Option<serde_json::Value>,
    pub message_count: i64,
    pub tool_count: i64,
    pub request_bytes: Option<i64>,
    pub response_bytes: i64,
    pub stream_event_count: i64,
    pub http_status: Option<i64>,
    pub error_kind: Option<String>,
    pub error_message: Option<String>,
    pub detailed: bool,
    pub reasoning_effort: Option<String>,
    pub context_window_tokens: Option<i64>,
    pub fast: bool,
}

/// Raw detailed request snapshot. Header values are already redacted by the
/// recorder before they reach this table.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct LlmCallRequest {
    pub headers: serde_json::Value,
    pub body: serde_json::Value,
    pub byte_count: i64,
}

/// One ordered response byte chunk of a detailed call.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct LlmCallResponseChunk {
    pub seq: i64,
    pub received_offset_ms: i64,
    pub data: String,
    pub byte_count: i64,
}
