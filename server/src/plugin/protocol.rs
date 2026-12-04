//! Defines length-prefixed JSON messages exchanged with a plugin worker.
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HostMessage<'a> {
    Request {
        id: &'a str,
        method: &'a str,
        params: &'a serde_json::Value,
    },
    Cancel {
        id: &'a str,
    },
    HostResult {
        id: &'a str,
        result: &'a serde_json::Value,
    },
    HostError {
        id: &'a str,
        error: &'a str,
    },
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WorkerMessage {
    Result {
        id: String,
        #[serde(default)]
        result: serde_json::Value,
        #[serde(default)]
        error: Option<String>,
    },
    /// 流式请求(provider.invoke)在最终 Result 之前发出的模型事件。
    Event {
        id: String,
        event: serde_json::Value,
    },
    HostCall {
        id: String,
        #[serde(rename = "requestId")]
        request_id: String,
        method: String,
        #[serde(default)]
        params: serde_json::Value,
    },
}

#[cfg(test)]
#[path = "../tests/unit/plugin/protocol.rs"]
mod tests;
