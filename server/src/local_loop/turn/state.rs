//! Pure turn registry and lifecycle state for the Local Turn owner.
//!
//! These types hold no supervisor, inference, or bridge RPC state; the owner
//! composes them with the concrete lifecycle and frame dispatcher.

use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

use tokio::sync::{mpsc, watch, Notify, OnceCell};

use crate::{local_loop::ipc::Frame, model::ModelDirectory};

pub(crate) const TURN_QUEUE: usize = 64;
pub(crate) const SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const SHUTDOWN_RECOVERY_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const DEFAULT_RECOVERY_TIMEOUT: Duration = Duration::from_secs(60);

/// Immutable identity of one admitted Local turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TurnIdentity {
    pub(crate) request_id: String,
    pub(crate) session_id: String,
    pub(crate) turn_id: String,
}

impl TurnIdentity {
    pub(crate) fn new(
        request_id: impl Into<String>,
        session_id: impl Into<String>,
        turn_id: impl Into<String>,
    ) -> Self {
        Self {
            request_id: request_id.into(),
            session_id: session_id.into(),
            turn_id: turn_id.into(),
        }
    }

    fn matches(&self, request_id: &str, turn_id: Option<&str>) -> bool {
        self.request_id == request_id && turn_id.is_none_or(|turn_id| self.turn_id == turn_id)
    }
}

/// Single-delivery cancellation gate shared by a turn handle and its slot.
#[derive(Default, Debug)]
pub(crate) struct TurnCancellation {
    requested: AtomicBool,
}

impl TurnCancellation {
    /// Returns `true` only for the first cancellation request.
    pub(crate) fn request(&self) -> bool {
        !self.requested.swap(true, Ordering::AcqRel)
    }

    pub(crate) fn is_requested(&self) -> bool {
        self.requested.load(Ordering::Acquire)
    }

    pub(crate) fn release(&self) {
        self.requested.store(false, Ordering::Release);
    }
}

/// One live turn slot in a process registry.
pub(crate) struct TurnSlot {
    identity: TurnIdentity,
    sender: mpsc::Sender<Frame>,
    model_directory: Arc<OnceCell<ModelDirectory>>,
    cancellation: Arc<TurnCancellation>,
    admitted: bool,
    live: bool,
    cancel_correlation: Option<u32>,
    cancel_ack: Option<TurnCancelAckStatus>,
}

impl TurnSlot {
    pub(crate) fn new(
        identity: TurnIdentity,
        sender: mpsc::Sender<Frame>,
        model_directory: Arc<OnceCell<ModelDirectory>>,
        cancellation: Arc<TurnCancellation>,
    ) -> Self {
        Self {
            identity,
            sender,
            model_directory,
            cancellation,
            admitted: false,
            live: false,
            cancel_correlation: None,
            cancel_ack: None,
        }
    }

    pub(crate) fn mark_admitted(&mut self) {
        self.admitted = true;
    }

    pub(crate) fn mark_live(&mut self) -> bool {
        if !self.admitted || self.live {
            return false;
        }
        self.live = true;
        true
    }

    pub(crate) fn claim_cancellation(&self) -> bool {
        self.cancellation.request()
    }

    pub(crate) fn release_cancellation(&self) {
        self.cancellation.release();
    }

    pub(crate) fn set_cancel_correlation(&mut self, correlation: u32) {
        self.cancel_correlation = Some(correlation);
    }

    pub(crate) fn clear_cancel_correlation(&mut self) {
        self.cancel_correlation = None;
    }

    pub(crate) fn apply_cancel_ack(
        &mut self,
        correlation: u32,
        request_id: &str,
        turn_id: &str,
        status: TurnCancelAckStatus,
    ) -> bool {
        if self.cancel_correlation != Some(correlation)
            || self.identity.request_id != request_id
            || self.identity.turn_id != turn_id
        {
            return false;
        }
        self.cancel_ack = Some(status);
        true
    }

    #[cfg(test)]
    pub(crate) fn cancel_ack(&self) -> Option<TurnCancelAckStatus> {
        self.cancel_ack
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TurnCancelAckStatus {
    Accepted,
    AlreadySettled,
    Stale,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TurnOutcome {
    Completed,
    Cancelled,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DrainStatus {
    Drained,
    Timeout,
    Disconnected,
    NotApplicable,
}

impl DrainStatus {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "drained" => Self::Drained,
            "timeout" => Self::Timeout,
            "disconnected" => Self::Disconnected,
            "not_applicable" => Self::NotApplicable,
            _ => return None,
        })
    }

    pub(crate) fn is_drained(self) -> bool {
        matches!(self, Self::Drained | Self::NotApplicable)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TurnSettlement {
    pub outcome: TurnOutcome,
    pub drain: DrainStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShutdownAckStatus {
    Clean,
    Forced,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ShutdownTurn {
    pub request_id: String,
    pub turn_id: String,
    pub settled: bool,
    pub drain_status: DrainStatus,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ShutdownAck {
    pub status: ShutdownAckStatus,
    pub turns: Vec<ShutdownTurn>,
    pub error_message: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ShutdownEvaluation {
    Clean,
    Forced(String),
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AdmissionRejection {
    ShuttingDown,
    Duplicate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TurnRemoval {
    Removed,
    Missing,
}

impl TurnRemoval {
    pub(crate) fn removed(self) -> bool {
        matches!(self, Self::Removed)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TurnRoute {
    Delivered,
    ReceiverClosed,
    Unknown,
}

/// Per-process live turn registry keyed by request identity.
#[derive(Default)]
pub(crate) struct TurnRegistry {
    turns: HashMap<String, TurnSlot>,
}

impl TurnRegistry {
    pub(crate) fn admit(&mut self, slot: TurnSlot) -> Result<(), TurnSlot> {
        debug_assert!(
            !slot.cancellation.is_requested(),
            "a newly admitted turn starts uncancelled"
        );
        if self.turns.contains_key(&slot.identity.request_id) {
            return Err(slot);
        }
        let request_id = slot.identity.request_id.clone();
        self.turns.insert(request_id, slot);
        Ok(())
    }

    pub(crate) fn sender(
        &self,
        request_id: &str,
        turn_id: Option<&str>,
        session_id: Option<&str>,
    ) -> Option<mpsc::Sender<Frame>> {
        self.turns
            .get(request_id)
            .filter(|slot| {
                slot.admitted
                    && slot.identity.matches(request_id, turn_id)
                    && session_id.is_none_or(|session| slot.identity.session_id == session)
            })
            .map(|slot| slot.sender.clone())
    }

    pub(crate) fn mark_admitted(&mut self, request_id: &str, turn_id: &str) -> bool {
        match self
            .turns
            .get_mut(request_id)
            .filter(|slot| slot.identity.turn_id == turn_id)
        {
            Some(slot) => {
                slot.mark_admitted();
                true
            }
            None => false,
        }
    }

    pub(crate) fn mark_live(&mut self, request_id: &str, turn_id: &str) -> bool {
        self.turns
            .get_mut(request_id)
            .filter(|slot| slot.identity.turn_id == turn_id)
            .is_some_and(TurnSlot::mark_live)
    }

    pub(crate) fn is_live(&self, request_id: &str, turn_id: &str) -> bool {
        self.turns
            .get(request_id)
            .filter(|slot| slot.identity.turn_id == turn_id)
            .is_some_and(|slot| slot.admitted && slot.live)
    }

    pub(crate) fn slot_mut(&mut self, request_id: &str, turn_id: &str) -> Option<&mut TurnSlot> {
        self.turns
            .get_mut(request_id)
            .filter(|slot| slot.identity.turn_id == turn_id)
    }

    pub(crate) fn identity(&self, request_id: &str, turn_id: &str) -> Option<&TurnIdentity> {
        self.turns
            .get(request_id)
            .filter(|slot| slot.identity.turn_id == turn_id)
            .map(|slot| &slot.identity)
    }

    pub(crate) fn admitted_identity(
        &self,
        request_id: &str,
        session_id: &str,
        turn_id: &str,
    ) -> Option<&TurnIdentity> {
        self.turns
            .get(request_id)
            .filter(|slot| {
                slot.admitted
                    && slot.identity.turn_id == turn_id
                    && slot.identity.session_id == session_id
            })
            .map(|slot| &slot.identity)
    }

    pub(crate) fn session_id(&self, request_id: &str, turn_id: &str) -> Option<&str> {
        self.turns
            .get(request_id)
            .filter(|slot| slot.admitted && slot.identity.turn_id == turn_id)
            .map(|slot| slot.identity.session_id.as_str())
    }

    pub(crate) fn model_directory(
        &self,
        request_id: &str,
        session_id: &str,
    ) -> Option<Arc<OnceCell<ModelDirectory>>> {
        self.turns
            .get(request_id)
            .filter(|slot| slot.admitted && slot.identity.session_id == session_id)
            .map(|slot| Arc::clone(&slot.model_directory))
    }

    #[cfg(test)]
    pub(crate) fn cancellation(
        &self,
        request_id: &str,
        turn_id: &str,
    ) -> Option<Arc<TurnCancellation>> {
        self.turns
            .get(request_id)
            .filter(|slot| slot.identity.turn_id == turn_id)
            .map(|slot| Arc::clone(&slot.cancellation))
    }

    pub(crate) fn remove(&mut self, request_id: &str, turn_id: Option<&str>) -> TurnRemoval {
        if !self
            .turns
            .get(request_id)
            .is_some_and(|slot| slot.identity.matches(request_id, turn_id))
        {
            return TurnRemoval::Missing;
        }
        self.turns.remove(request_id);
        TurnRemoval::Removed
    }

    pub(crate) fn active_identities(&self) -> Vec<TurnIdentity> {
        self.turns
            .iter()
            .filter(|(_, slot)| slot.admitted)
            .map(|(_, slot)| slot.identity.clone())
            .collect()
    }

    pub(crate) fn take_admitted(&mut self) -> Vec<(TurnIdentity, mpsc::Sender<Frame>)> {
        let keys: Vec<String> = self
            .turns
            .iter()
            .filter(|(_, slot)| slot.admitted && slot.live)
            .map(|(key, _)| key.clone())
            .collect();
        keys.into_iter()
            .filter_map(|key| self.turns.remove(&key))
            .map(|slot| (slot.identity, slot.sender))
            .collect()
    }

    pub(crate) fn take_uncommitted(&mut self) -> Vec<TurnIdentity> {
        let keys: Vec<String> = self
            .turns
            .iter()
            .filter(|(_, slot)| slot.admitted && !slot.live)
            .map(|(key, _)| key.clone())
            .collect();
        keys.into_iter()
            .filter_map(|key| self.turns.remove(&key).map(|slot| slot.identity))
            .collect()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.turns.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.turns.len()
    }

    pub(crate) fn clear(&mut self) -> usize {
        let cleared = self.turns.len();
        self.turns.clear();
        cleared
    }
}

/// Test seam that holds the old lifecycle's recovery open. Production never
/// blocks it; the field exists so overlap tests can prove the gate.
#[derive(Default)]
pub(crate) struct RecoveryGate {
    blocked: AtomicBool,
    notify: Notify,
}

impl RecoveryGate {
    pub(crate) async fn wait(&self) {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if !self.blocked.load(Ordering::Acquire) {
                return;
            }
            notified.await;
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn block(&self) {
        self.blocked.store(true, Ordering::Release);
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn release(&self) {
        self.blocked.store(false, Ordering::Release);
        self.notify.notify_waiters();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RecoveryWait {
    Ready,
    TimedOut,
}

/// Waits for a prior lifecycle's recovery without starting work while it is
/// still blocked. The timeout is an explicit failure.
pub(crate) async fn wait_for_recovery(
    recovery: &mut watch::Receiver<bool>,
    timeout: Duration,
) -> RecoveryWait {
    if *recovery.borrow() {
        return RecoveryWait::Ready;
    }
    match tokio::time::timeout(timeout, recovery.changed()).await {
        Ok(Ok(())) => RecoveryWait::Ready,
        _ => RecoveryWait::TimedOut,
    }
}

#[cfg(test)]
pub(crate) fn evaluate_shutdown(
    snapshot: &[TurnIdentity],
    observed: &HashMap<(String, String), TurnSettlement>,
    ack: Option<&ShutdownAck>,
    lifecycle_error: Option<&str>,
) -> ShutdownEvaluation {
    evaluate_shutdown_with_known(snapshot, observed, ack, lifecycle_error, &[], &[])
}

pub(crate) fn evaluate_shutdown_with_known(
    snapshot: &[TurnIdentity],
    observed: &HashMap<(String, String), TurnSettlement>,
    ack: Option<&ShutdownAck>,
    lifecycle_error: Option<&str>,
    extra_known: &[(String, String)],
    shutdown_late: &[(String, String)],
) -> ShutdownEvaluation {
    if let Some(error) = lifecycle_error {
        return ShutdownEvaluation::Failed(error.to_owned());
    }
    let Some(ack) = ack else {
        return ShutdownEvaluation::Failed("local-loop shutdown acknowledgement missing".into());
    };
    let mut known: std::collections::HashSet<(String, String)> = snapshot
        .iter()
        .map(|identity| (identity.request_id.clone(), identity.turn_id.clone()))
        .collect();
    known.extend(extra_known.iter().cloned());
    known.extend(observed.keys().cloned());
    let mut failed = None;
    let mut non_drained = None;
    for turn in &ack.turns {
        let key = (turn.request_id.clone(), turn.turn_id.clone());
        if !known.contains(&key) {
            failed = Some(format!("shutdown_ack listed unknown turn {}", turn.turn_id));
            break;
        }
        if !turn.settled {
            failed = Some(format!(
                "turn {} did not settle during shutdown",
                turn.turn_id
            ));
            break;
        }
        if !turn.drain_status.is_drained() && non_drained.is_none() {
            non_drained = Some(format!(
                "turn {} did not drain during shutdown",
                turn.turn_id
            ));
        }
    }
    if failed.is_none() {
        for identity in snapshot {
            let key = (identity.request_id.clone(), identity.turn_id.clone());
            match observed.get(&key) {
                Some(settlement) => {
                    if !settlement.drain.is_drained() && non_drained.is_none() {
                        non_drained = Some(format!(
                            "turn {} did not drain during shutdown",
                            identity.turn_id
                        ));
                    }
                }
                None => {
                    failed = Some(format!(
                        "turn {} did not settle during shutdown",
                        identity.turn_id
                    ));
                    break;
                }
            }
        }
    }
    if failed.is_none() {
        for key in shutdown_late {
            if let Some(settlement) = observed.get(key) {
                if !settlement.drain.is_drained() && non_drained.is_none() {
                    non_drained = Some(format!("turn {} did not drain during shutdown", key.1));
                }
            }
        }
    }
    if let Some(message) = failed {
        return ShutdownEvaluation::Failed(message);
    }
    match ack.status {
        ShutdownAckStatus::Failed => {
            return ShutdownEvaluation::Failed(
                ack.error_message
                    .clone()
                    .unwrap_or_else(|| "local-loop shutdown failed".into()),
            );
        }
        ShutdownAckStatus::Forced => {
            return ShutdownEvaluation::Forced(
                ack.error_message
                    .clone()
                    .unwrap_or_else(|| "local-loop shutdown forced".into()),
            );
        }
        ShutdownAckStatus::Clean => {}
    }
    if let Some(message) = non_drained {
        return ShutdownEvaluation::Forced(message);
    }
    ShutdownEvaluation::Clean
}
