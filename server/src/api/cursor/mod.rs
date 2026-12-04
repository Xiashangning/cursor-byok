//! Wires the Cursor-facing API routes.

pub mod bidi;
mod handlers;
pub mod proxy;
pub mod run_poll;
pub mod run_sse;
pub mod upstream;

pub use handlers::{router, router_with_proxy, with_access_token};

use crate::{
    cursor::transport::{TransportHandle, TransportRegistry},
    Error, Result,
};

/// Resolves the live Local transport for a Run stream.
pub(super) async fn require_local_route(
    registry: &TransportRegistry,
    request_id: &str,
) -> Result<std::sync::Arc<TransportHandle>> {
    registry
        .local(request_id)
        .await
        .ok_or_else(|| Error::RunNotFound(request_id.into()))
}
mod artifact;
