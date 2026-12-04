//! A provider that must never be called by request-map registration probes.

use cursor_server::{
    model::ModelInvocation,
    provider::{Provider, ProviderStream},
    Error,
};
use futures_util::stream;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy, Default)]
pub struct NullProvider;

impl Provider for NullProvider {
    fn stream(
        &self,
        _invocation: ModelInvocation,
        _cancellation: CancellationToken,
    ) -> ProviderStream {
        Box::pin(stream::iter([Err(Error::Protocol(
            "request-map probe unexpectedly dispatched a provider call".into(),
        ))]))
    }
}
