//! Defines the server-wide error type and error conversions.
use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("configuration error: {0}")]
    Config(String),
    #[error("model validation error: {0}")]
    ModelValidation(String),
    #[error("model not found: {0}")]
    ModelNotFound(String),
    #[error("model conflict: {0}")]
    ModelConflict(String),
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("provider error: {0}")]
    Provider(String),
    #[error("provider error: {message}")]
    ProviderStatus { status: StatusCode, message: String },
    #[error("provider refusal: {0}")]
    ProviderRefusal(String),
    #[error("request body too large: {0}")]
    RequestTooLarge(String),
    #[error("store error: {0}")]
    Store(String),
    #[error("Workspace Disconnected")]
    ExecStreamStartTimeout,
    #[error("run was cancelled")]
    Cancelled,
    #[error("run not found: {0}")]
    RunNotFound(String),
    #[error("timed out waiting for the initial BidiAppend model selection")]
    InitialAppendTimeout,
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
    #[error("database migration error: {0}")]
    Migration(#[from] sqlx::migrate::MigrateError),
    #[error(
        "database migration stage '{stage}' timed out after {timeout_seconds} seconds; close other Cursor BYOK processes and try again"
    )]
    MigrationTimeout { stage: String, timeout_seconds: u64 },
    #[error("http error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("protobuf decode error: {0}")]
    Decode(#[from] prost::DecodeError),
    #[error("protobuf encode error: {0}")]
    Encode(#[from] prost::EncodeError),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

impl Error {
    pub fn status(&self) -> StatusCode {
        match self {
            Self::Config(_)
            | Self::ModelValidation(_)
            | Self::Protocol(_)
            | Self::Decode(_)
            | Self::Json(_) => StatusCode::BAD_REQUEST,
            Self::RunNotFound(_) | Self::ModelNotFound(_) => StatusCode::NOT_FOUND,
            Self::ModelConflict(_) => StatusCode::CONFLICT,
            Self::InitialAppendTimeout => StatusCode::SERVICE_UNAVAILABLE,
            Self::RequestTooLarge(_) => StatusCode::PAYLOAD_TOO_LARGE,
            Self::Provider(_)
            | Self::ProviderStatus { .. }
            | Self::ProviderRefusal(_)
            | Self::Http(_) => StatusCode::BAD_GATEWAY,
            Self::ExecStreamStartTimeout => StatusCode::GATEWAY_TIMEOUT,
            Self::Cancelled => StatusCode::CONFLICT,
            Self::Store(_)
            | Self::Database(_)
            | Self::Migration(_)
            | Self::MigrationTimeout { .. }
            | Self::Encode(_)
            | Self::Io(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::ModelConflict(_) => "conflict",
            _ => connect_code(self.status()),
        }
    }
}

/// Connect error code for an HTTP status; shared with forwarded upstream bodies.
pub fn connect_code(status: StatusCode) -> &'static str {
    match status {
        StatusCode::BAD_REQUEST => "invalid_argument",
        StatusCode::NOT_FOUND => "not_found",
        StatusCode::CONFLICT => "aborted",
        StatusCode::GATEWAY_TIMEOUT => "deadline_exceeded",
        StatusCode::BAD_GATEWAY | StatusCode::SERVICE_UNAVAILABLE => "unavailable",
        StatusCode::PAYLOAD_TOO_LARGE => "resource_exhausted",
        _ => "internal",
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let status = self.status();
        // 所有回给 UI 的错误统一落日志,否则失败原因只出现在前端提示里。
        tracing::warn!(%status, error = %self, "request failed");
        (
            status,
            Json(serde_json::json!({
                "code": self.code(),
                "message": self.to_string(),
            })),
        )
            .into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_errors_have_distinct_statuses_and_codes() {
        let validation = Error::ModelValidation("bad".into());
        assert_eq!(validation.status(), StatusCode::BAD_REQUEST);
        assert_eq!(validation.code(), "invalid_argument");
        let missing = Error::ModelNotFound("model absent".into());
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
        assert_eq!(missing.code(), "not_found");
        let conflict = Error::ModelConflict("duplicate".into());
        assert_eq!(conflict.status(), StatusCode::CONFLICT);
        assert_eq!(conflict.code(), "conflict");
        assert_eq!(Error::Cancelled.code(), "aborted");
        assert_eq!(connect_code(StatusCode::CONFLICT), "aborted");
        assert_eq!(connect_code(StatusCode::BAD_REQUEST), "invalid_argument");
    }
}
