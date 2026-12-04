//! Encodes and decodes Connect protocol frames.
use axum::{
    body::Body,
    http::{header, HeaderValue, Response},
};
use bytes::{BufMut, Bytes, BytesMut};
use prost::Message;
use serde::Serialize;

use crate::{Error, Result};

pub const END_STREAM_FLAG: u8 = 0x02;

/// Connect `Timeout-Milliseconds` request header. A positive integer of at most
/// ten digits; absent means the caller's default budget.
pub fn parse_timeout_ms(headers: &axum::http::HeaderMap) -> Result<Option<u64>> {
    headers
        .get("connect-timeout-ms")
        .map(|value| {
            let raw = value
                .to_str()
                .map_err(|_| Error::Protocol("invalid connect-timeout-ms".into()))?;
            if raw.is_empty() || raw.len() > 10 || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(Error::Protocol(
                    "connect-timeout-ms must be a positive integer of at most 10 digits".into(),
                ));
            }
            let millis = raw
                .parse::<u64>()
                .map_err(|_| Error::Protocol("invalid connect-timeout-ms".into()))?;
            if millis == 0 {
                return Err(Error::Protocol(
                    "connect-timeout-ms must be positive".into(),
                ));
            }
            Ok(millis)
        })
        .transpose()
}

/// Whether a single Connect envelope closes its stream. Emitted frames are
/// always one envelope, so checking the flag byte avoids decoding the body.
pub fn is_end_stream(frame: &[u8]) -> bool {
    frame
        .first()
        .is_some_and(|flags| flags & END_STREAM_FLAG != 0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectCode {
    Canceled,
    Unknown,
    InvalidArgument,
    DeadlineExceeded,
    NotFound,
    AlreadyExists,
    PermissionDenied,
    ResourceExhausted,
    FailedPrecondition,
    Aborted,
    OutOfRange,
    Unimplemented,
    Unavailable,
    Internal,
    DataLoss,
    Unauthenticated,
}

impl ConnectCode {
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "canceled" => Self::Canceled,
            "unknown" => Self::Unknown,
            "invalid_argument" => Self::InvalidArgument,
            "deadline_exceeded" => Self::DeadlineExceeded,
            "not_found" => Self::NotFound,
            "already_exists" => Self::AlreadyExists,
            "permission_denied" => Self::PermissionDenied,
            "resource_exhausted" => Self::ResourceExhausted,
            "failed_precondition" => Self::FailedPrecondition,
            "aborted" => Self::Aborted,
            "out_of_range" => Self::OutOfRange,
            "unimplemented" => Self::Unimplemented,
            "internal" => Self::Internal,
            "unavailable" => Self::Unavailable,
            "data_loss" => Self::DataLoss,
            "unauthenticated" => Self::Unauthenticated,
            _ => return None,
        })
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Canceled => "canceled",
            Self::Unknown => "unknown",
            Self::InvalidArgument => "invalid_argument",
            Self::DeadlineExceeded => "deadline_exceeded",
            Self::NotFound => "not_found",
            Self::AlreadyExists => "already_exists",
            Self::PermissionDenied => "permission_denied",
            Self::ResourceExhausted => "resource_exhausted",
            Self::FailedPrecondition => "failed_precondition",
            Self::Aborted => "aborted",
            Self::OutOfRange => "out_of_range",
            Self::Unimplemented => "unimplemented",
            Self::Unavailable => "unavailable",
            Self::Internal => "internal",
            Self::DataLoss => "data_loss",
            Self::Unauthenticated => "unauthenticated",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectErrorDetail {
    #[serde(rename = "type")]
    pub type_name: String,
    pub value: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectStreamError {
    pub code: ConnectCode,
    pub message: String,
    pub details: Vec<ConnectErrorDetail>,
}

#[derive(Serialize)]
struct EndStreamResponse<'a> {
    error: WireError<'a>,
}

#[derive(Serialize)]
struct WireError<'a> {
    code: &'static str,
    #[serde(skip_serializing_if = "str::is_empty")]
    message: &'a str,
    #[serde(skip_serializing_if = "details_are_empty")]
    details: &'a [ConnectErrorDetail],
}

fn details_are_empty(details: &&[ConnectErrorDetail]) -> bool {
    details.is_empty()
}

pub fn encode_message<M: Message>(message: &M) -> Result<Bytes> {
    let len = message.encoded_len();
    let mut output = BytesMut::with_capacity(5 + len);
    output.put_u8(0);
    output.put_u32(len as u32);
    message.encode(&mut output)?;
    Ok(output.freeze())
}

pub fn encode_end_stream() -> Bytes {
    encode_end_stream_payload(b"{}")
}

pub fn encode_error_end_stream(error: &ConnectStreamError) -> Result<Bytes> {
    let payload = serde_json::to_vec(&EndStreamResponse {
        error: WireError {
            code: error.code.as_str(),
            message: &error.message,
            details: &error.details,
        },
    })?;
    Ok(encode_end_stream_payload(&payload))
}

pub(crate) fn encode_end_stream_payload(payload: &[u8]) -> Bytes {
    let mut output = BytesMut::with_capacity(5 + payload.len());
    output.put_u8(END_STREAM_FLAG);
    output.put_u32(payload.len() as u32);
    output.extend_from_slice(payload);
    output.freeze()
}

/// Unary Connect response: a raw protobuf body with an application/proto content type.
pub fn proto_response<M: Message>(message: &M) -> Response<Body> {
    proto_bytes(message.encode_to_vec())
}

pub fn proto_bytes(body: Vec<u8>) -> Response<Body> {
    let mut response = Response::new(Body::from(body));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/proto"),
    );
    response
}

/// 单帧 unary 体的判定,decode_unary 与转发方共用同一口径:
/// 首字节非 END_STREAM 标志且声明长度恰好等于剩余字节数。
pub fn is_framed_unary(body: &[u8]) -> bool {
    body.len() >= 5
        && body[0] & END_STREAM_FLAG == 0
        && u32::from_be_bytes([body[1], body[2], body[3], body[4]]) as usize == body.len() - 5
}

pub fn decode_unary<M: Message + Default>(body: &[u8]) -> Result<M> {
    if is_framed_unary(body) {
        return Ok(M::decode(&body[5..])?);
    }
    Ok(M::decode(body)?)
}

/// Incremental Connect envelopes: HTTP chunks may split or combine frames.
#[derive(Default)]
pub struct FrameDecoder {
    pending: BytesMut,
}

impl FrameDecoder {
    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<(u8, Bytes)>> {
        self.pending.extend_from_slice(chunk);
        let mut frames = Vec::new();
        while self.pending.len() >= 5 {
            let length = u32::from_be_bytes(self.pending[1..5].try_into().unwrap()) as usize;
            if length > 64 * 1024 * 1024 {
                self.pending.clear();
                return Err(Error::Protocol("Connect frame exceeds 64 MiB".into()));
            }
            if self.pending.len() < length + 5 {
                break;
            }
            let frame = self.pending.split_to(length + 5).freeze();
            frames.push((frame[0], frame.slice(5..)));
        }
        Ok(frames)
    }

    pub fn finish(&self) -> Result<()> {
        if self.pending.is_empty() {
            Ok(())
        } else {
            Err(Error::Protocol("truncated Connect envelope".into()))
        }
    }
}

pub fn decode_frames(body: &[u8]) -> Result<Vec<(u8, Bytes)>> {
    let mut decoder = FrameDecoder::default();
    let frames = decoder.push(body)?;
    decoder.finish()?;
    Ok(frames)
}
