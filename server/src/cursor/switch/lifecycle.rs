//! Full model-switch lifecycle, independent of HTTP request decoding.

use std::{
    future::Future,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

use crate::{
    cursor::transport::TransportRegistry,
    store::{ConversationRoute, RouteKind},
    worktree::WorktreeManager,
    Error, Result,
};

use super::{
    should_pause_for_switch, CompletedSwitch, SourceTurn, SwitchCoordinator, SwitchPhase,
    SwitchTicket,
};

/// Source facts captured at admission plus the result of runtime-native drain.
pub struct SourceContext {
    pub recorded: Option<SourceTurn>,
    pub active: Option<SourceTurn>,
    pub completion: Option<CompletedSwitch>,
}

/// Coordinator capability available only during a running switch. Target
/// adapters replace the route before publication and record acceptance at the
/// real acceptance boundary: after Local commit/attach, or after Official
/// upstream acceptance and child handoff through `publish`.
pub struct SwitchAcceptance {
    coordinator: SwitchCoordinator,
    registry: TransportRegistry,
    conversation_id: String,
    accepted: Arc<AtomicBool>,
}

impl SwitchAcceptance {
    pub async fn replace_route(&self, route: &ConversationRoute) -> Result<()> {
        self.registry
            .store()
            .replace_conversation_route(route)
            .await
    }

    pub fn record_acceptance(&self, source: SourceTurn) {
        self.coordinator
            .record_source(&self.conversation_id, source);
        self.accepted.store(true, Ordering::Release);
    }

    pub async fn publish(self, route: ConversationRoute, source: SourceTurn) -> Result<()> {
        self.replace_route(&route).await?;
        self.record_acceptance(source);
        Ok(())
    }
}

impl SwitchCoordinator {
    /// Runs one admitted switch through source drain, target checkpoint
    /// preparation, target acceptance, durable publication, and completion.
    /// The dispatch closure consumes the typed prepared target and records
    /// acceptance with `SwitchAcceptance` at its real acceptance boundary; all
    /// lifecycle ordering and failure transitions live here.
    #[allow(clippy::too_many_arguments)]
    pub async fn execute<T, Dispatch, DispatchFuture>(
        &self,
        registry: &TransportRegistry,
        worktrees: &WorktreeManager,
        conversation_id: &str,
        child_present: bool,
        ticket: SwitchTicket,
        input: super::target::TargetInput,
        dispatch: Dispatch,
    ) -> Result<T>
    where
        Dispatch: FnOnce(super::target::PreparedTarget, SwitchAcceptance) -> DispatchFuture,
        DispatchFuture: Future<Output = Result<T>>,
    {
        let recorded = self.state(conversation_id).and_then(|state| state.source);
        let accepted = Arc::new(AtomicBool::new(false));
        struct ExecutionGuard {
            coordinator: SwitchCoordinator,
            conversation_id: String,
            accepted: Arc<AtomicBool>,
            armed: bool,
        }
        impl Drop for ExecutionGuard {
            fn drop(&mut self) {
                if !self.armed {
                    return;
                }
                if self.accepted.load(Ordering::Acquire) {
                    self.coordinator.finish(&self.conversation_id);
                } else {
                    self.coordinator.fail_retry(
                        &self.conversation_id,
                        "switch-retry-required: switch request was cancelled".into(),
                    );
                }
            }
        }
        let mut guard = ExecutionGuard {
            coordinator: self.clone(),
            conversation_id: conversation_id.to_owned(),
            accepted: Arc::clone(&accepted),
            armed: true,
        };
        let active = active_source(registry, recorded.as_ref()).await;
        let outcome = async {
            if should_pause_for_switch(child_present, active.is_some()) {
                if let Some(source) = active.as_ref() {
                    worktrees
                        .pause_for_model_switch(conversation_id, &source.request_id)
                        .await?;
                }
            }

            let mut completion = None;
            if let Some(source) = active.as_ref() {
                match source.route {
                    RouteKind::Local => {
                        self.set_phase(conversation_id, SwitchPhase::Draining);
                        let completed =
                            super::cancel_local_source(registry, source, &ticket).await?;
                        if completed.source_was_active {
                            completion = Some(completed);
                        }
                    }
                    RouteKind::Official => {
                        self.set_phase(conversation_id, SwitchPhase::Cancelling);
                        registry.cancel_official(&source.request_id).await;
                        if !registry
                            .wait_official_idle(
                                &source.request_id,
                                std::time::Duration::from_secs(30),
                            )
                            .await
                        {
                            return Err(Error::Protocol(
                                "switch-retry-required: old Official stream did not end".into(),
                            ));
                        }
                    }
                }
            }

            let prepared = super::target::prepare(
                registry,
                self,
                &SourceContext {
                    recorded,
                    active,
                    completion,
                },
                &ticket,
                input,
            )
            .await?;
            self.set_phase(conversation_id, SwitchPhase::Dispatching);
            let acceptance = SwitchAcceptance {
                coordinator: self.clone(),
                registry: registry.clone(),
                conversation_id: conversation_id.to_owned(),
                accepted: Arc::clone(&accepted),
            };
            let result = dispatch(prepared, acceptance).await;
            if accepted.load(Ordering::Acquire) {
                self.finish(conversation_id);
            } else if result.is_ok() {
                self.fail_retry(
                    conversation_id,
                    "switch-retry-required: target response was not accepted".into(),
                );
            }
            result
        }
        .await;

        if let Err(error) = &outcome {
            if !accepted.load(Ordering::Acquire) {
                self.fail_retry(conversation_id, error.to_string());
            }
        }
        guard.armed = false;
        outcome
    }
}

async fn active_source(
    registry: &TransportRegistry,
    source: Option<&SourceTurn>,
) -> Option<SourceTurn> {
    let source = source?;
    match source.route {
        RouteKind::Local => registry
            .local(&source.request_id)
            .await
            .filter(|handle| !handle.is_terminal())
            .map(|_| source.clone()),
        RouteKind::Official => registry
            .official_busy(&source.request_id)
            .await
            .then(|| source.clone()),
    }
}
