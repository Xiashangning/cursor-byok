//! Classifies official Connect errors using verified structured signals.
//! 判定条件(`code=not_found` + `aiserver.v1.ErrorDetails.error=ERROR_BAD_MODEL_NAME`)
#[cfg(test)]
use base64::engine::general_purpose::STANDARD as Base64Standard;
use base64::engine::{
    general_purpose::{GeneralPurpose, GeneralPurposeConfig},
    DecodePaddingMode,
};
use base64::Engine;
use prost::Message;

use crate::cursor::protocol::proto::aiserver::v1 as ai;

#[cfg(test)]
pub(crate) fn captured_model_not_found_payload() -> Vec<u8> {
    let details = ai::ErrorDetails {
        error: ai::error_details::Error::BadModelName as i32,
        details: Some(ai::CustomErrorDetails {
            title: CAPTURED_TITLE.into(),
            detail: CAPTURED_DETAIL.into(),
            is_retryable: Some(false),
            show_request_id: Some(false),
            ..Default::default()
        }),
        is_expected: Some(true),
    };
    serde_json::json!({
        "error": {
            "code": CAPTURED_CODE,
            "message": CAPTURED_MESSAGE,
            "details": [{
                "type": "aiserver.v1.ErrorDetails",
                "value": Base64Standard.encode(details.encode_to_vec()),
            }],
        }
    })
    .to_string()
    .into_bytes()
}

/// 捕获载荷中的结构化取值;测试直接断言这些常量。
#[cfg(test)]
pub(crate) const CAPTURED_CODE: &str = "not_found";
#[cfg(test)]
pub(crate) const CAPTURED_MESSAGE: &str = "Error";
#[cfg(test)]
pub(crate) const CAPTURED_TITLE: &str = "AI Model Not Found";
#[cfg(test)]
pub(crate) const CAPTURED_DETAIL: &str =
    "Unknown model ID: cursor-byok-nonexistent-model-20261006-005e91c3d3b6";

/// 从 Connect 终止帧 JSON 中提取的结构化错误。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpstreamError {
    /// Connect 错误码(`unauthenticated` / `not_found` / ...)。
    pub code: Option<String>,
    pub message: String,
    /// `details` 中每个 `aiserver.v1.ErrorDetails` 的解码结果与原始类型名。
    pub details: Vec<ErrorDetailsEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ErrorDetailsEntry {
    /// details[].type。
    pub type_name: String,
    /// 解码后的 `aiserver.v1.ErrorDetails`(仅类型匹配时存在)。
    pub decoded: Option<DecodedErrorDetails>,
}

/// `aiserver.v1.ErrorDetails` 的可比较投影。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedErrorDetails {
    pub error: i32,
    pub title: Option<String>,
    pub detail: Option<String>,
    pub is_retryable: Option<bool>,
    pub is_expected: Option<bool>,
}

/// 解析 Connect 终止帧 JSON 并提取结构化错误;非 JSON 或无 error 返回 None。
pub fn extract_end_stream(payload: &[u8]) -> Option<UpstreamError> {
    #[derive(serde::Deserialize)]
    struct WireEndStream {
        #[serde(default)]
        error: Option<WireError>,
    }
    #[derive(serde::Deserialize)]
    struct WireError {
        #[serde(default)]
        code: Option<String>,
        #[serde(default)]
        message: Option<String>,
        #[serde(default)]
        details: Vec<WireDetail>,
    }
    #[derive(serde::Deserialize)]
    struct WireDetail {
        #[serde(default, rename = "type")]
        type_name: Option<String>,
        #[serde(default)]
        value: Option<String>,
    }

    let parsed: WireEndStream = serde_json::from_slice(payload).ok()?;
    let error = parsed.error?;
    let mut details = Vec::new();
    for detail in &error.details {
        let type_name = detail.type_name.clone().unwrap_or_default();
        let decoded = if type_name == "aiserver.v1.ErrorDetails" {
            detail.value.as_deref().and_then(|value| {
                GeneralPurpose::new(
                    &base64::alphabet::STANDARD,
                    GeneralPurposeConfig::new()
                        .with_decode_padding_mode(DecodePaddingMode::Indifferent),
                )
                .decode(value)
                .ok()
                .and_then(|bytes| ai::ErrorDetails::decode(bytes.as_slice()).ok())
                .map(|details| DecodedErrorDetails {
                    error: details.error,
                    title: details.details.as_ref().map(|custom| custom.title.clone()),
                    detail: details.details.as_ref().map(|custom| custom.detail.clone()),
                    is_retryable: details.details.as_ref().and_then(|c| c.is_retryable),
                    is_expected: details.is_expected,
                })
            })
        } else {
            None
        };
        details.push(ErrorDetailsEntry { type_name, decoded });
    }
    Some(UpstreamError {
        code: error.code,
        message: error.message.unwrap_or_default(),
        details,
    })
}

/// HTTP Connect errors use the error object directly, unlike streaming trailers.
pub fn extract_http(payload: &[u8]) -> Option<UpstreamError> {
    if let Some(error) = extract_end_stream(payload) {
        return Some(error);
    }
    let value: serde_json::Value = serde_json::from_slice(payload).ok()?;
    value.get("code")?.as_str()?;
    extract_end_stream(&serde_json::to_vec(&serde_json::json!({"error": value})).ok()?)
}

/// 使用真实账号实测的 Connect code + protobuf 枚举组合分类。
/// 文本仅供诊断，不用宽泛子串匹配覆盖鉴权、额度或其他错误。
pub fn is_model_not_found(error: &UpstreamError) -> bool {
    error.code.as_deref() == Some("not_found")
        && error.details.iter().any(|entry| {
            entry.decoded.as_ref().is_some_and(|decoded| {
                decoded.error == ai::error_details::Error::BadModelName as i32
            })
        })
}

pub fn model_not_found_task_error(model: &str) -> String {
    format!(
        "{model} 模型未找到 / Model {model} not found。\
请调整 model 参数,改用可用模型 ID 后重新发起 Task。\
Ask the parent agent to retry with an available model ID."
    )
}

#[cfg(test)]
#[path = "../../tests/unit/cursor/services/official_error.rs"]
mod tests;
