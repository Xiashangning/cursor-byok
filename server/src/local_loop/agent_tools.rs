//! WebSearch/WebFetch/GenerateImage agent tools for the Node local runtime.
//!
//! The runtime sends the real 3.27 `RunWebSearchRequest`, `RunWebFetchRequest`,
//! and `RunGenerateImageRequest` protobuf bytes and expects their matching
//! response bytes. This module owns that small wire surface; image HTTP
//! execution lives in `image_generation`, and the runtime owns workspace writes.
//! WebFetch content stays complete for the runtime's own inline limit.

use std::{sync::Arc, time::Duration};

use futures_util::future::BoxFuture;
use prost::Message;

use crate::{
    search::{WebFetch, WebSearch},
    store::Store,
    Error, Result,
};

mod image_generation;

/// Tool names carried by the `agent_tool_request` frame.
const WEB_SEARCH: &str = "web_search";
const WEB_FETCH: &str = "web_fetch";
const GENERATE_IMAGE: &str = "generate_image";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WebTool {
    Search,
    Fetch,
    GenerateImage,
}

impl WebTool {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            WEB_SEARCH => Some(Self::Search),
            WEB_FETCH => Some(Self::Fetch),
            GENERATE_IMAGE => Some(Self::GenerateImage),
            _ => None,
        }
    }
}

/// One web tool request. Arguments and results stay protobuf bytes so the
/// bridge never invents a second JSON shape.
pub trait AgentTools: Send + Sync {
    fn run(&self, tool: WebTool, arguments: Vec<u8>) -> BoxFuture<'static, Result<Vec<u8>>>;

    fn image_generation_enabled(&self) -> BoxFuture<'_, bool> {
        Box::pin(async { false })
    }
}

/// The real web tools backed by the server search implementation.
#[derive(Clone)]
pub struct WebTools {
    search: WebSearch,
    fetch: WebFetch,
    store: Option<Store>,
}

impl WebTools {
    /// Production constructor: honors the configured network/proxy policy.
    pub fn managed(store: Store) -> Self {
        Self {
            search: WebSearch::managed(store.clone()),
            fetch: WebFetch::managed(store.clone()),
            store: Some(store),
        }
    }

    /// Deterministic constructor for tests and offline callers.
    pub fn built_in() -> Self {
        Self {
            search: WebSearch::built_in(),
            fetch: WebFetch::built_in(),
            store: None,
        }
    }

    /// Builds a tool service around explicit backends. Used by the
    /// deterministic local fixture in the end-to-end tests.
    pub fn with_backends(search: WebSearch, fetch: WebFetch) -> Self {
        Self {
            search,
            fetch,
            store: None,
        }
    }

    async fn search(&self, arguments: &[u8]) -> Result<Vec<u8>> {
        let request = RunWebSearchRequest::decode(arguments)
            .map_err(|error| Error::Protocol(format!("invalid WebSearch arguments: {error}")))?;
        if request.search_term.trim().is_empty() {
            return Err(Error::Protocol("WebSearch query is empty".into()));
        }
        let hits = self
            .search
            .search(&request.search_term)
            .await
            .map_err(crate::search::SearchError::into_backend_error)?;
        let response = RunWebSearchResponse {
            answer: None,
            documents: hits
                .into_iter()
                .map(|hit| WebSearchDocument {
                    url: hit.url,
                    title: hit.title,
                    text: hit.chunk,
                })
                .collect(),
        };
        Ok(response.encode_to_vec())
    }

    async fn generate_image(&self, arguments: &[u8]) -> Result<Vec<u8>> {
        let request = RunGenerateImageRequest::decode(arguments).map_err(|error| {
            Error::Protocol(format!("invalid GenerateImage arguments: {error}"))
        })?;
        let store = self
            .store
            .as_ref()
            .ok_or_else(|| Error::Protocol("image generation is not configured".into()))?;
        let response = image_generation::execute(store, request).await?;
        Ok(response.encode_to_vec())
    }

    async fn fetch(&self, arguments: &[u8]) -> Result<Vec<u8>> {
        let request = RunWebFetchRequest::decode(arguments)
            .map_err(|error| Error::Protocol(format!("invalid WebFetch arguments: {error}")))?;
        let response = match self.fetch.fetch(&request.url).await {
            Ok(page) => RunWebFetchResponse {
                result: Some(run_web_fetch_response::Result::Success(
                    RunWebFetchSuccess {
                        content: page.markdown,
                    },
                )),
            },
            Err(error) => RunWebFetchResponse {
                result: Some(run_web_fetch_response::Result::Error(RunWebFetchError {
                    error: error.to_string(),
                    is_timeout: error.timed_out(),
                })),
            },
        };
        Ok(response.encode_to_vec())
    }
}

impl AgentTools for WebTools {
    fn image_generation_enabled(&self) -> BoxFuture<'_, bool> {
        Box::pin(async {
            let Some(store) = self.store.as_ref() else {
                return false;
            };
            match store.image_generation_settings_secret().await {
                Ok(settings) => settings.enabled(),
                Err(error) => {
                    tracing::warn!(
                        target: "cursor_server::local_loop",
                        %error,
                        "image generation settings could not be read"
                    );
                    false
                }
            }
        })
    }

    fn run(&self, tool: WebTool, arguments: Vec<u8>) -> BoxFuture<'static, Result<Vec<u8>>> {
        let tools = self.clone();
        Box::pin(async move {
            match tool {
                WebTool::Search => tools.search(&arguments).await,
                WebTool::Fetch => tools.fetch(&arguments).await,
                WebTool::GenerateImage => tools.generate_image(&arguments).await,
            }
        })
    }
}

/// Production tools for the Local bridge.
pub fn managed(store: Store) -> Arc<dyn AgentTools> {
    Arc::new(WebTools::managed(store))
}

/// Deterministic tools for tests and offline construction.
pub fn built_in() -> Arc<dyn AgentTools> {
    Arc::new(WebTools::built_in())
}

pub(super) fn rpc_error(error: &Error) -> (&'static str, &'static str) {
    use axum::http::StatusCode;
    match error {
        Error::Cancelled => ("canceled", "never"),
        Error::Protocol(_) | Error::Decode(_) => ("invalid_argument", "never"),
        Error::ProviderRefusal(_) => ("permission_denied", "never"),
        Error::Http(error) if error.is_timeout() => ("deadline_exceeded", "new-request"),
        Error::ProviderStatus { status, .. } => match *status {
            StatusCode::UNAUTHORIZED => ("unauthenticated", "never"),
            StatusCode::FORBIDDEN => ("permission_denied", "never"),
            StatusCode::TOO_MANY_REQUESTS => ("resource_exhausted", "new-request"),
            StatusCode::BAD_REQUEST => ("invalid_argument", "never"),
            StatusCode::NOT_FOUND => ("not_found", "never"),
            _ => ("unavailable", "new-request"),
        },
        Error::Provider(_) | Error::Http(_) => ("unavailable", "new-request"),
        _ => ("internal", "never"),
    }
}

/// The bridge gives a tool call a bounded completion window even if a backend
/// hangs; search/fetch already carry their own HTTP deadlines.
pub const TOOL_DEADLINE: Duration = Duration::from_secs(60);

// Complete mirrors of the 3.27 aiserver `RunGenerateImage*` messages. These
// are the aiToolsClient execution wire, not the GenerateImage approval/UI
// messages in agent.v1. The runtime owns workspace writes after receiving
// image_data and mime_type.
#[derive(Clone, PartialEq, Message)]
struct GenerateImageReferenceImage {
    #[prost(string, tag = "1")]
    data: String,
    #[prost(string, tag = "2")]
    mime_type: String,
}

#[derive(Clone, PartialEq, Message)]
struct RunGenerateImageRequest {
    #[prost(string, tag = "1")]
    description: String,
    #[prost(message, repeated, tag = "2")]
    reference_images: Vec<GenerateImageReferenceImage>,
    #[prost(string, tag = "3")]
    model_id: String,
    #[prost(bool, tag = "4")]
    max_mode: bool,
    #[prost(string, optional, tag = "5")]
    aspect_ratio: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct RunGenerateImageSuccess {
    #[prost(string, tag = "1")]
    image_data: String,
    #[prost(string, tag = "2")]
    mime_type: String,
}

#[derive(Clone, PartialEq, Message)]
struct RunGenerateImageError {
    #[prost(string, tag = "1")]
    error: String,
    #[prost(bool, tag = "2")]
    model_restricted: bool,
    #[prost(int32, optional, tag = "3")]
    provider_status_code: Option<i32>,
    #[prost(bool, tag = "4")]
    content_safety_blocked: bool,
}

#[derive(Clone, PartialEq, Message)]
struct RunGenerateImageResponse {
    #[prost(oneof = "run_generate_image_response::Result", tags = "1, 2")]
    result: Option<run_generate_image_response::Result>,
}

mod run_generate_image_response {
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub enum Result {
        #[prost(message, tag = "1")]
        Success(super::RunGenerateImageSuccess),
        #[prost(message, tag = "2")]
        Error(super::RunGenerateImageError),
    }
}

// Complete mirrors of the 3.27 aiserver `RunWeb*` request fields. The extracted
// runtime does not export these classes, so the bridge owns this exact wire
// surface; field numbers must stay identical to the client protocol.
#[derive(Clone, PartialEq, Message)]
struct RunWebSearchRequest {
    #[prost(string, tag = "1")]
    search_term: String,
    #[prost(string, optional, tag = "2")]
    explanation: Option<String>,
    #[prost(string, tag = "3")]
    model_id: String,
    #[prost(string, optional, tag = "4")]
    snapshot_as_of: Option<String>,
    #[prost(string, optional, tag = "5")]
    call_signature: Option<String>,
    #[prost(string, optional, tag = "6")]
    turn_token: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct WebSearchDocument {
    #[prost(string, tag = "1")]
    url: String,
    #[prost(string, tag = "2")]
    title: String,
    #[prost(string, tag = "3")]
    text: String,
}

#[derive(Clone, PartialEq, Message)]
struct RunWebSearchResponse {
    #[prost(string, optional, tag = "1")]
    answer: Option<String>,
    #[prost(message, repeated, tag = "2")]
    documents: Vec<WebSearchDocument>,
}

#[derive(Clone, PartialEq, Message)]
struct RunWebFetchRequest {
    #[prost(string, tag = "1")]
    url: String,
    #[prost(string, optional, tag = "2")]
    snapshot_as_of: Option<String>,
    #[prost(string, optional, tag = "3")]
    call_signature: Option<String>,
    #[prost(string, optional, tag = "4")]
    turn_token: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct RunWebFetchSuccess {
    #[prost(string, tag = "1")]
    content: String,
}

#[derive(Clone, PartialEq, Message)]
struct RunWebFetchError {
    #[prost(string, tag = "1")]
    error: String,
    #[prost(bool, tag = "2")]
    is_timeout: bool,
}

#[derive(Clone, PartialEq, Message)]
struct RunWebFetchResponse {
    #[prost(oneof = "run_web_fetch_response::Result", tags = "1, 2")]
    result: Option<run_web_fetch_response::Result>,
}

mod run_web_fetch_response {
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub enum Result {
        #[prost(message, tag = "1")]
        Success(super::RunWebFetchSuccess),
        #[prost(message, tag = "2")]
        Error(super::RunWebFetchError),
    }
}

#[cfg(test)]
#[path = "../tests/unit/local_loop/agent_tools.rs"]
mod tests;
