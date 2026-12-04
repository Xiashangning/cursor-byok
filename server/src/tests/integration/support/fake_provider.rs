//! A deterministic provider used by the application integration tests.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

use cursor_server::{
    model::{ModelInvocation, ModelRequest},
    provider::{ModelEvent, Provider, ProviderStream},
    Error,
};
use futures_util::stream;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct ProviderState {
    responses: VecDeque<Vec<ModelEvent>>,
    invocations: Vec<ModelInvocation>,
}

#[derive(Clone, Default)]
pub struct FakeProvider {
    state: Arc<Mutex<ProviderState>>,
}

impl FakeProvider {
    pub fn push(&self, events: Vec<ModelEvent>) {
        self.state.lock().unwrap().responses.push_back(events);
    }

    pub fn requests(&self) -> Vec<ModelRequest> {
        self.state
            .lock()
            .unwrap()
            .invocations
            .iter()
            .map(|invocation| invocation.request.clone())
            .collect()
    }
}

impl Provider for FakeProvider {
    fn stream(
        &self,
        invocation: ModelInvocation,
        _cancellation: CancellationToken,
    ) -> ProviderStream {
        let response = {
            let mut state = self.state.lock().unwrap();
            state.invocations.push(invocation.clone());
            state.responses.pop_front()
        };
        match response {
            Some(events) => Box::pin(stream::iter(events.into_iter().map(Ok))),
            None => Box::pin(stream::iter([Err(Error::Protocol(
                "unconfigured fake provider call".into(),
            ))])),
        }
    }
}
