//! Owns the Local Turn lifecycle: admission, cancellation, drain, shutdown,
//! recovery gate, and process-exit cleanup.
//!
//! `Bridge` keeps the transport/RPC facade and frame dispatcher demux; turn
//! slots, the lifecycle process slot, and lifecycle-wide ordering live here.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex as StdMutex,
    },
    time::Duration,
};

use parking_lot::Mutex as SyncMutex;
use serde_json::json;
use tokio::sync::{mpsc, oneshot, watch, Mutex, Notify, OnceCell};

#[cfg(any(test, feature = "test-support"))]
use super::supervisor::Exit;
use super::{
    inference::InferenceService,
    ipc::{self, BridgeError, Direction, Frame, FrameType, OutboundFrame, Retry},
    supervisor::{ExitReason, Lifecycle, LocalLoop, ReceivedFrame},
};
use crate::{model::ModelDirectory, Error as ServerError, Result as ServerResult};

mod state;
#[cfg(test)]
pub(crate) use state::evaluate_shutdown;
pub(crate) use state::{
    evaluate_shutdown_with_known, wait_for_recovery, AdmissionRejection, DrainStatus, RecoveryGate,
    RecoveryWait, ShutdownAck, ShutdownAckStatus, ShutdownEvaluation, ShutdownTurn,
    TurnCancelAckStatus, TurnCancellation, TurnIdentity, TurnOutcome, TurnRegistry, TurnRemoval,
    TurnRoute, TurnSettlement, TurnSlot, DEFAULT_RECOVERY_TIMEOUT, SHUTDOWN_DRAIN_TIMEOUT,
    SHUTDOWN_RECOVERY_TIMEOUT, TURN_QUEUE,
};

/// Input for one Local run request.
#[derive(Clone, Debug)]
pub struct StartTurn {
    pub request_id: String,
    pub session_id: String,
    pub turn_id: String,
    pub raw_request: Vec<u8>,
    pub model_selection: serde_json::Value,
    pub model_config_fingerprint: String,
    pub conversation_identity: serde_json::Value,
    pub workspace_override: serde_json::Value,
    pub switch_revision: Option<u32>,
}

#[cfg(test)]
pub(crate) type ClientSend = Arc<
    dyn Fn(Vec<u8>) -> futures_util::future::BoxFuture<'static, ServerResult<()>> + Send + Sync,
>;

pub struct LocalTurn {
    pub request_id: String,
    pub session_id: String,
    pub turn_id: String,
    pub(crate) model_directory: Arc<OnceCell<ModelDirectory>>,
    frames: Mutex<mpsc::Receiver<Frame>>,
    owner: TurnOwner,
    process: Option<Arc<Process>>,
    #[cfg(test)]
    test_client_send: Option<ClientSend>,
}

impl LocalTurn {
    pub async fn next(&self) -> Option<Frame> {
        self.frames.lock().await.recv().await
    }

    pub async fn send_client_message(&self, bytes: Vec<u8>) -> ServerResult<()> {
        #[cfg(test)]
        if let Some(send) = &self.test_client_send {
            return send(bytes).await;
        }
        self.owner
            .send_client_message(&self.request_id, &self.turn_id, bytes)
            .await
    }

    pub async fn cancel(&self, reason: &str) -> ServerResult<()> {
        self.owner
            .cancel_turn(&self.request_id, &self.turn_id, reason)
            .await
    }

    pub async fn wait_settled(&self) -> ServerResult<bool> {
        let process = match &self.process {
            Some(process) => Arc::clone(process),
            None => self.owner.current().await?,
        };
        Ok(process
            .wait_turn_settled(&self.request_id, &self.turn_id)
            .await)
    }

    pub async fn cancel_and_wait(&self, reason: &str, timeout: Duration) -> ServerResult<bool> {
        let deadline = tokio::time::Instant::now() + timeout;
        let work = async {
            self.cancel(reason).await?;
            loop {
                match self.next().await {
                    Some(frame) if frame.kind() == FrameType::TurnEnd => {
                        return self.wait_settled().await;
                    }
                    Some(_) => continue,
                    None => return Ok(false),
                }
            }
        };
        match tokio::time::timeout_at(deadline, work).await {
            Ok(result) => result,
            Err(_) => Err(ServerError::Protocol(
                "local-loop-turn-cancel-timeout".into(),
            )),
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test(
        owner: TurnOwner,
        request_id: &str,
        session_id: &str,
        turn_id: &str,
        send: ClientSend,
    ) -> (Self, mpsc::Sender<Frame>) {
        let (sender, receiver) = mpsc::channel(1);
        (
            Self {
                model_directory: Default::default(),
                request_id: request_id.into(),
                session_id: session_id.into(),
                turn_id: turn_id.into(),
                frames: Mutex::new(receiver),
                owner,
                process: None,
                test_client_send: Some(send),
            },
            sender,
        )
    }
}

struct AdmissionWaiter {
    identity: TurnIdentity,
    correlation: u32,
    sender: oneshot::Sender<Result<(), BridgeError>>,
    request_sent: Arc<AtomicBool>,
}

const BOUNDED_FIFO_LIMIT: usize = 512;

/// FIFO-bounded map: overwriting an existing key keeps its position and the
/// oldest key is evicted when a new key exceeds the limit.
struct BoundedFifo<V> {
    entries: HashMap<(String, String), V>,
    order: VecDeque<(String, String)>,
}

impl<V> Default for BoundedFifo<V> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }
}

impl<V> BoundedFifo<V> {
    fn insert(&mut self, key: (String, String), value: V) -> Option<V> {
        if let Some(existing) = self.entries.get_mut(&key) {
            return Some(std::mem::replace(existing, value));
        }
        self.entries.insert(key.clone(), value);
        self.order.push_back(key);
        while self.entries.len() > BOUNDED_FIFO_LIMIT {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            }
        }
        None
    }

    fn contains_key(&self, key: &(String, String)) -> bool {
        self.entries.contains_key(key)
    }

    fn get(&self, key: &(String, String)) -> Option<&V> {
        self.entries.get(key)
    }

    fn keys(&self) -> Vec<(String, String)> {
        self.entries.keys().cloned().collect()
    }

    fn remove(&mut self, key: &(String, String)) {
        if self.entries.remove(key).is_some() {
            self.order.retain(|entry| entry != key);
        }
    }

    fn entries(&self) -> &HashMap<(String, String), V> {
        &self.entries
    }
}

pub(crate) struct Process {
    lifecycle: Arc<Lifecycle>,
    turns: Mutex<TurnRegistry>,
    turns_changed: Notify,
    recovery: watch::Sender<bool>,
    admissions: Mutex<HashMap<u32, AdmissionWaiter>>,
    settlements: SyncMutex<BoundedFifo<TurnSettlement>>,
    authoritative_settlements: SyncMutex<BoundedFifo<()>>,
    settlements_changed: Notify,
    late_settlements: SyncMutex<BoundedFifo<String>>,
    shutdown_late: SyncMutex<HashSet<(String, String)>>,
    event_ids: SyncMutex<HashMap<String, u64>>,
    abandoned_cancels: SyncMutex<BoundedFifo<()>>,
    closing: AtomicBool,
}

impl Process {
    fn new(lifecycle: Arc<Lifecycle>, recovery: watch::Sender<bool>) -> Self {
        Self {
            lifecycle,
            turns: Mutex::new(TurnRegistry::default()),
            turns_changed: Notify::new(),
            recovery,
            admissions: Mutex::new(HashMap::new()),
            settlements: SyncMutex::new(BoundedFifo::default()),
            authoritative_settlements: SyncMutex::new(BoundedFifo::default()),
            settlements_changed: Notify::new(),
            late_settlements: SyncMutex::new(BoundedFifo::default()),
            shutdown_late: SyncMutex::new(HashSet::new()),
            event_ids: SyncMutex::new(HashMap::new()),
            abandoned_cancels: SyncMutex::new(BoundedFifo::default()),
            closing: AtomicBool::new(false),
        }
    }

    pub(crate) fn lifecycle(&self) -> &Arc<Lifecycle> {
        &self.lifecycle
    }

    async fn begin_close(&self) {
        let _turns = self.turns.lock().await;
        self.closing.store(true, Ordering::Release);
    }

    fn is_closing(&self) -> bool {
        self.closing.load(Ordering::Acquire)
    }

    pub(crate) fn record_event_id(&self, frame: &Frame) {
        if let (Some(session_id), Some(event_id)) = (
            frame.string("session_id"),
            frame
                .string("event_id")
                .and_then(|value| value.parse::<u64>().ok()),
        ) {
            let mut event_ids = self.event_ids.lock();
            if let Some(current) = event_ids.get_mut(session_id) {
                *current = (*current).max(event_id);
            } else {
                event_ids.insert(session_id.to_owned(), event_id);
            }
        }
    }

    fn accept_event_id(&self, frame: &Frame) -> bool {
        let (Some(session_id), Some(event_id)) = (
            frame.string("session_id"),
            frame
                .string("event_id")
                .and_then(|value| value.parse::<u64>().ok()),
        ) else {
            return true;
        };
        let mut event_ids = self.event_ids.lock();
        if let Some(current) = event_ids.get_mut(session_id) {
            if event_id <= *current {
                return false;
            }
            *current = event_id;
            return true;
        }
        event_ids.insert(session_id.to_owned(), event_id);
        event_id > 0
    }

    async fn send_cancel_frame(&self, request_id: &str, turn_id: &str, code: &str, message: &str) {
        if let Ok(correlation) = self.lifecycle.responses().allocate(Direction::RustToNode) {
            let cancel = OutboundFrame::new(FrameType::RunCancel, self.lifecycle.id())
                .value("correlation_id", json!(correlation))
                .string("request_id", request_id.to_owned())
                .string("turn_id", turn_id.to_owned())
                .value("reason", json!({"code": code, "message": message}));
            if self.lifecycle.send(cancel).await.is_err() {
                let _ = self
                    .lifecycle
                    .responses()
                    .complete(Direction::RustToNode, correlation);
            }
        }
    }

    pub(crate) async fn route_turn_frame(&self, frame: Frame) -> TurnRoute {
        let request_id = frame.string("request_id").unwrap_or_default().to_owned();
        let session_id = frame.string("session_id").unwrap_or_default().to_owned();
        let turn_id = frame.string("turn_id").map(str::to_owned);
        let terminal = is_terminal_kind(frame.kind());
        let late_terminal = terminal
            && turn_id
                .as_deref()
                .is_some_and(|turn_id| self.is_late_settlement(&request_id, turn_id, &session_id));
        if !self.accept_event_id(&frame) && !late_terminal {
            tracing::debug!(
                target: "cursor_server::local_loop",
                request_id,
                "dropping a frame with a non-monotonic event_id"
            );
            return TurnRoute::Unknown;
        }
        if !terminal {
            let identity = match turn_id.as_deref() {
                Some(turn_id) => self
                    .turns
                    .lock()
                    .await
                    .admitted_identity(&request_id, &session_id, turn_id)
                    .cloned(),
                None => None,
            };
            let routed = route_frame(
                &self.turns,
                &self.turns_changed,
                &request_id,
                turn_id.as_deref(),
                frame,
                false,
            )
            .await;
            if routed == TurnRoute::ReceiverClosed {
                if let Some(identity) = identity {
                    self.expect_late_settlement(&identity);
                    self.record_abandonment_failure(identity);
                }
            }
            if routed == TurnRoute::Unknown {
                tracing::debug!(
                    target: "cursor_server::local_loop",
                    request_id,
                    "dropping a frame for an unknown turn"
                );
            }
            return routed;
        }
        let settlement = parse_turn_end_settlement(&frame);
        let (identity, sender, removed) = {
            let mut turns = self.turns.lock().await;
            let identity = match turn_id.as_deref() {
                Some(turn_id) => turns
                    .admitted_identity(&request_id, &session_id, turn_id)
                    .cloned(),
                None => None,
            };
            let sender = turns.sender(&request_id, turn_id.as_deref(), Some(&session_id));
            if let (Some(identity), Some(_), Some(settlement)) = (&identity, &sender, &settlement) {
                self.mark_authoritative_settlement(&identity.request_id, &identity.turn_id);
                self.record_settlement(identity.clone(), settlement.clone());
            }
            let removed =
                sender.is_some() && turns.remove(&request_id, turn_id.as_deref()).removed();
            (identity, sender, removed)
        };
        if removed {
            self.turns_changed.notify_waiters();
        }
        let late_identity = if sender.is_none() {
            turn_id
                .as_deref()
                .and_then(|turn_id| self.take_late_settlement(&request_id, turn_id, &session_id))
        } else {
            None
        };
        let routed = match sender {
            Some(sender) => match sender.send(frame).await {
                Ok(()) => TurnRoute::Delivered,
                Err(_) => TurnRoute::ReceiverClosed,
            },
            None => TurnRoute::Unknown,
        };
        if let (Some(identity), Some(settlement)) = (late_identity, settlement) {
            self.mark_authoritative_settlement(&identity.request_id, &identity.turn_id);
            self.record_late_settlement(identity, settlement);
        }
        if routed == TurnRoute::ReceiverClosed {
            if let Some(identity) = identity {
                self.record_abandonment_failure(identity);
            }
        }
        if routed == TurnRoute::Unknown {
            tracing::debug!(
                target: "cursor_server::local_loop",
                request_id,
                "dropping a frame for an unknown turn"
            );
        }
        routed
    }

    pub(crate) async fn route_admission(&self, frame: &Frame) -> bool {
        let Some(correlation) = frame
            .u64("response_to")
            .and_then(|value| u32::try_from(value).ok())
        else {
            return false;
        };
        let mut admissions = self.admissions.lock().await;
        let Some(waiter) = admissions.remove(&correlation) else {
            drop(admissions);
            if frame.string("status") == Some("accepted") {
                let request_id = frame.string("request_id").unwrap_or_default();
                let session_id = frame.string("session_id").unwrap_or_default();
                let turn_id = frame.string("turn_id").unwrap_or_default();
                let known = self
                    .turns
                    .lock()
                    .await
                    .admitted_identity(request_id, session_id, turn_id)
                    .is_some();
                if !known {
                    let identity = TurnIdentity::new(request_id, session_id, turn_id);
                    self.expect_late_settlement(&identity);
                    self.record_abandonment_failure(identity);
                    if self.claim_cancel(request_id, turn_id) {
                        let code = if self.is_closing() {
                            "shutdown"
                        } else {
                            "lifecycle-ended"
                        };
                        self.send_cancel_frame(
                            request_id,
                            turn_id,
                            code,
                            "admission is no longer active",
                        )
                        .await;
                    }
                }
            }
            if frame.string("status") != Some("accepted") {
                let request_id = frame.string("request_id").unwrap_or_default();
                let session_id = frame.string("session_id").unwrap_or_default();
                let turn_id = frame.string("turn_id").unwrap_or_default();
                if let Some(identity) = self.take_late_settlement(request_id, turn_id, session_id) {
                    self.record_late_settlement(
                        identity,
                        TurnSettlement {
                            outcome: TurnOutcome::Cancelled,
                            drain: DrainStatus::NotApplicable,
                        },
                    );
                }
            }
            tracing::debug!(
                target: "cursor_server::local_loop",
                response_to = correlation,
                "dropping a turn_admission for an unknown correlation"
            );
            return false;
        };
        let request_id = frame.string("request_id").unwrap_or_default();
        let session_id = frame.string("session_id").unwrap_or_default();
        let turn_id = frame.string("turn_id").unwrap_or_default();
        if waiter.identity.request_id != request_id
            || waiter.identity.session_id != session_id
            || waiter.identity.turn_id != turn_id
        {
            drop(admissions);
            self.record_abandoned(waiter.identity.clone());
            if frame.string("status") == Some("accepted") {
                let accepted_identity = TurnIdentity::new(request_id, session_id, turn_id);
                self.expect_late_settlement(&accepted_identity);
                self.record_abandonment_failure(accepted_identity);
                if self.claim_cancel(request_id, turn_id) {
                    let code = if self.is_closing() {
                        "shutdown"
                    } else {
                        "lifecycle-ended"
                    };
                    self.send_cancel_frame(
                        request_id,
                        turn_id,
                        code,
                        "turn admission identity mismatch",
                    )
                    .await;
                }
            }
            let _ = remove_turn(
                &self.turns,
                &self.turns_changed,
                &waiter.identity.request_id,
                Some(&waiter.identity.turn_id),
            )
            .await;
            let _ = waiter.sender.send(Err(BridgeError {
                code: "protocol-error".into(),
                message: "turn_admission identity does not match the request".into(),
                retry: Retry::Never,
                details: Vec::new(),
            }));
            return false;
        }
        if frame.string("status") == Some("accepted") {
            let mut turns = self.turns.lock().await;
            if self.is_closing() {
                drop(turns);
                self.expect_shutdown_late_settlement(&waiter.identity);
                self.record_abandonment_failure(waiter.identity.clone());
                let cancel = self.claim_cancel(request_id, turn_id);
                drop(admissions);
                if cancel {
                    self.send_cancel_frame(request_id, turn_id, "shutdown", "shutdown in progress")
                        .await;
                }
                let _ =
                    remove_turn(&self.turns, &self.turns_changed, request_id, Some(turn_id)).await;
                let _ = waiter.sender.send(Err(BridgeError {
                    code: "shutdown-in-progress".into(),
                    message: "shutdown in progress".into(),
                    retry: Retry::Never,
                    details: Vec::new(),
                }));
                return false;
            }
            let admitted = turns.mark_admitted(request_id, turn_id);
            drop(turns);
            if admitted {
                drop(admissions);
                if waiter.sender.send(Ok(())).is_ok() {
                    return true;
                }
                self.expect_late_settlement(&waiter.identity);
                self.record_abandonment_failure(waiter.identity.clone());
                if self.claim_cancel(request_id, turn_id) {
                    let code = if self.is_closing() {
                        "shutdown"
                    } else {
                        "lifecycle-ended"
                    };
                    self.send_cancel_frame(
                        request_id,
                        turn_id,
                        code,
                        "turn admission caller was dropped",
                    )
                    .await;
                }
                let _ =
                    remove_turn(&self.turns, &self.turns_changed, request_id, Some(turn_id)).await;
                return false;
            }
            let gone_identity = TurnIdentity::new(request_id, session_id, turn_id);
            self.expect_late_settlement(&gone_identity);
            self.record_abandonment_failure(gone_identity);
            let cancel = self.claim_cancel(request_id, turn_id);
            drop(admissions);
            if cancel {
                let code = if self.is_closing() {
                    "shutdown"
                } else {
                    "lifecycle-ended"
                };
                self.send_cancel_frame(request_id, turn_id, code, "turn admission slot is gone")
                    .await;
            }
            let _ = waiter.sender.send(Err(BridgeError {
                code: "local-loop-unavailable".into(),
                message: "turn admission slot is gone".into(),
                retry: Retry::NewRequest,
                details: Vec::new(),
            }));
            return false;
        }
        let error = frame.bridge_error().unwrap_or(BridgeError {
            code: "protocol-error".into(),
            message: "turn admission rejected".into(),
            retry: Retry::Never,
            details: Vec::new(),
        });
        drop(admissions);
        if remove_turn(&self.turns, &self.turns_changed, request_id, Some(turn_id))
            .await
            .removed()
        {
            tracing::debug!(
                target: "cursor_server::local_loop",
                request_id,
                "removed reserved turn after admission rejection"
            );
        }
        self.record_abandoned(waiter.identity.clone());
        let _ = waiter.sender.send(Err(error));
        false
    }

    pub(crate) async fn route_cancel_ack(&self, frame: &Frame) -> bool {
        let Some(correlation) = frame
            .u64("response_to")
            .and_then(|value| u32::try_from(value).ok())
        else {
            return false;
        };
        let request_id = frame.string("request_id").unwrap_or_default();
        let turn_id = frame.string("turn_id").unwrap_or_default();
        let status = match frame.string("status") {
            Some("accepted") => TurnCancelAckStatus::Accepted,
            Some("already_settled") => TurnCancelAckStatus::AlreadySettled,
            Some("stale") => TurnCancelAckStatus::Stale,
            _ => return false,
        };
        let mut turns = self.turns.lock().await;
        let Some(slot) = turns.slot_mut(request_id, turn_id) else {
            return false;
        };
        slot.apply_cancel_ack(correlation, request_id, turn_id, status)
    }

    pub(crate) async fn route_error(&self, frame: &Frame) -> bool {
        let Some(correlation) = frame
            .u64("correlation_id")
            .and_then(|value| u32::try_from(value).ok())
        else {
            return false;
        };
        let Some(waiter) = self.admissions.lock().await.remove(&correlation) else {
            return false;
        };
        let error = frame.bridge_error().unwrap_or(BridgeError {
            code: "protocol-error".into(),
            message: "turn admission failed".into(),
            retry: Retry::Never,
            details: Vec::new(),
        });
        self.record_abandoned(waiter.identity.clone());
        remove_turn(
            &self.turns,
            &self.turns_changed,
            &waiter.identity.request_id,
            Some(&waiter.identity.turn_id),
        )
        .await;
        let _ = waiter.sender.send(Err(error));
        true
    }

    fn next_event_id(&self, session_id: &str) -> String {
        let mut event_ids = self.event_ids.lock();
        if let Some(next) = event_ids.get_mut(session_id) {
            *next += 1;
            return next.to_string();
        }
        event_ids.insert(session_id.to_owned(), 1);
        "1".into()
    }

    fn record_settlement(&self, identity: TurnIdentity, settlement: TurnSettlement) {
        let key = (identity.request_id, identity.turn_id);
        self.settlements.lock().insert(key, settlement);
        self.settlements_changed.notify_waiters();
    }

    fn record_settlement_once(&self, identity: TurnIdentity, settlement: TurnSettlement) -> bool {
        let key = (identity.request_id.clone(), identity.turn_id.clone());
        let inserted = {
            let mut settlements = self.settlements.lock();
            if settlements.contains_key(&key) {
                false
            } else {
                settlements.insert(key, settlement);
                true
            }
        };
        if inserted {
            self.settlements_changed.notify_waiters();
        }
        inserted
    }

    fn mark_authoritative_settlement(&self, request_id: &str, turn_id: &str) {
        self.authoritative_settlements
            .lock()
            .insert((request_id.to_owned(), turn_id.to_owned()), ());
    }

    fn is_authoritative_settlement(&self, request_id: &str, turn_id: &str) -> bool {
        self.authoritative_settlements
            .lock()
            .contains_key(&(request_id.to_owned(), turn_id.to_owned()))
    }

    fn record_late_settlement(&self, identity: TurnIdentity, settlement: TurnSettlement) {
        self.record_settlement(identity, settlement);
    }

    fn expect_late_settlement(&self, identity: &TurnIdentity) {
        let key = (identity.request_id.clone(), identity.turn_id.clone());
        self.late_settlements
            .lock()
            .insert(key, identity.session_id.clone());
    }

    fn take_late_settlement(
        &self,
        request_id: &str,
        turn_id: &str,
        session_id: &str,
    ) -> Option<TurnIdentity> {
        let key = (request_id.to_owned(), turn_id.to_owned());
        let mut late = self.late_settlements.lock();
        if late
            .get(&key)
            .is_some_and(|expected| expected == session_id)
        {
            late.remove(&key);
            Some(TurnIdentity::new(request_id, session_id, turn_id))
        } else {
            None
        }
    }

    fn late_settlement_keys(&self) -> Vec<(String, String)> {
        self.late_settlements.lock().keys()
    }

    fn expect_shutdown_late_settlement(&self, identity: &TurnIdentity) {
        self.expect_late_settlement(identity);
        self.shutdown_late
            .lock()
            .insert((identity.request_id.clone(), identity.turn_id.clone()));
    }

    fn shutdown_late_keys(&self) -> Vec<(String, String)> {
        self.shutdown_late.lock().iter().cloned().collect()
    }

    fn is_late_settlement(&self, request_id: &str, turn_id: &str, session_id: &str) -> bool {
        self.late_settlements
            .lock()
            .get(&(request_id.to_owned(), turn_id.to_owned()))
            .is_some_and(|expected| expected == session_id)
    }

    fn settlements_snapshot(&self) -> HashMap<(String, String), TurnSettlement> {
        self.settlements.lock().entries().clone()
    }

    fn record_abandonment_failure(&self, identity: TurnIdentity) {
        self.record_settlement_once(
            identity,
            TurnSettlement {
                outcome: TurnOutcome::Error,
                drain: DrainStatus::Timeout,
            },
        );
    }

    fn record_abandoned(&self, identity: TurnIdentity) -> bool {
        self.record_settlement_once(
            identity,
            TurnSettlement {
                outcome: TurnOutcome::Cancelled,
                drain: DrainStatus::NotApplicable,
            },
        )
    }

    fn claim_cancel(&self, request_id: &str, turn_id: &str) -> bool {
        self.abandoned_cancels
            .lock()
            .insert((request_id.to_owned(), turn_id.to_owned()), ())
            .is_none()
    }

    fn has_settlement(&self, request_id: &str, turn_id: &str) -> bool {
        self.settlements
            .lock()
            .contains_key(&(request_id.to_owned(), turn_id.to_owned()))
    }

    async fn fail_admissions(&self, error: BridgeError) {
        let waiters: Vec<AdmissionWaiter> = self
            .admissions
            .lock()
            .await
            .drain()
            .map(|(_, w)| w)
            .collect();
        let mut cancellations = Vec::new();
        for waiter in &waiters {
            if waiter.request_sent.load(Ordering::Acquire) {
                self.expect_shutdown_late_settlement(&waiter.identity);
                self.record_abandonment_failure(waiter.identity.clone());
            } else {
                self.record_abandoned(waiter.identity.clone());
            }
            if waiter.request_sent.load(Ordering::Acquire)
                && self.claim_cancel(&waiter.identity.request_id, &waiter.identity.turn_id)
            {
                cancellations.push(waiter.identity.clone());
            }
            remove_turn(
                &self.turns,
                &self.turns_changed,
                &waiter.identity.request_id,
                Some(&waiter.identity.turn_id),
            )
            .await;
        }
        for identity in cancellations {
            if self.lifecycle().is_running() {
                self.send_cancel_frame(
                    &identity.request_id,
                    &identity.turn_id,
                    "shutdown",
                    "turn admission closed",
                )
                .await;
            }
        }
        for waiter in waiters {
            let _ = self
                .lifecycle()
                .responses()
                .complete(Direction::RustToNode, waiter.correlation);
            let _ = waiter.sender.send(Err(error.clone()));
        }
    }

    async fn shutdown_identities(&self) -> Vec<TurnIdentity> {
        self.turns.lock().await.active_identities()
    }

    async fn synthesize_shutdown_timeout(&self) -> usize {
        let drained = {
            let mut turns = self.turns.lock().await;
            let identities = turns.active_identities();
            let mut drained = Vec::new();
            for identity in identities {
                if self.has_settlement(&identity.request_id, &identity.turn_id) {
                    continue;
                }
                let sender = turns.sender(
                    &identity.request_id,
                    Some(&identity.turn_id),
                    Some(&identity.session_id),
                );
                if turns
                    .remove(&identity.request_id, Some(&identity.turn_id))
                    .removed()
                {
                    if let Some(sender) = sender {
                        drained.push((identity, sender));
                    }
                }
            }
            turns.clear();
            drained
        };
        self.turns_changed.notify_waiters();
        let lifecycle_id = self.lifecycle.id().to_owned();
        let mut synthesized = 0;
        for (identity, sender) in drained {
            let event_id = self.next_event_id(&identity.session_id);
            self.record_settlement(
                identity.clone(),
                TurnSettlement {
                    outcome: TurnOutcome::Error,
                    drain: DrainStatus::NotApplicable,
                },
            );
            if let Some(frame) = synthesized_turn_end(
                &lifecycle_id,
                &identity,
                &event_id,
                "protocol-failure",
                "local-loop-shutdown-timeout",
            ) {
                let _ = tokio::time::timeout(Duration::from_millis(100), sender.send(frame)).await;
                synthesized += 1;
            }
        }
        synthesized
    }

    pub(crate) async fn model_directory(
        &self,
        request_id: &str,
        session_id: &str,
    ) -> Option<Arc<OnceCell<ModelDirectory>>> {
        self.turns
            .lock()
            .await
            .model_directory(request_id, session_id)
    }

    fn recovery_receiver(&self) -> watch::Receiver<bool> {
        self.recovery.subscribe()
    }

    fn publish_recovery(&self) {
        self.recovery.send_replace(true);
    }

    async fn wait_drained(&self) {
        loop {
            let changed = self.turns_changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if self.turns.lock().await.is_empty() {
                break;
            }
            changed.await;
        }
    }

    async fn wait_turn_settled(&self, request_id: &str, turn_id: &str) -> bool {
        loop {
            let changed = self.settlements_changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if self.has_settlement(request_id, turn_id) {
                break;
            }
            changed.await;
        }
        self.is_authoritative_settlement(request_id, turn_id)
    }
}

#[derive(Clone)]
pub(crate) struct TurnOwner {
    inner: Arc<OwnerState>,
}

struct OwnerState {
    local_loop: LocalLoop,
    model_catalog_version: String,
    inference: Arc<InferenceService>,
    process: Mutex<Option<Arc<Process>>>,
    shutting_down: AtomicBool,
    shutdown_gate: Mutex<()>,
    recovery_gate: RecoveryGate,
    recovery_timeout: StdMutex<Duration>,
}

impl TurnOwner {
    pub(crate) fn new(
        local_loop: LocalLoop,
        model_catalog_version: String,
        inference: Arc<InferenceService>,
    ) -> Self {
        Self {
            inner: Arc::new(OwnerState {
                local_loop,
                model_catalog_version,
                inference,
                process: Mutex::new(None),
                shutting_down: AtomicBool::new(false),
                shutdown_gate: Mutex::new(()),
                recovery_gate: RecoveryGate::default(),
                recovery_timeout: StdMutex::new(DEFAULT_RECOVERY_TIMEOUT),
            }),
        }
    }

    fn recovery_timeout(&self) -> Duration {
        *self
            .inner
            .recovery_timeout
            .lock()
            .expect("turn recovery timeout")
    }

    pub(crate) async fn ensure_process<F>(&self, spawn: F) -> ServerResult<Arc<Process>>
    where
        F: Fn(Arc<Process>, mpsc::Receiver<ReceivedFrame>),
    {
        loop {
            let mut slot = self.inner.process.lock().await;
            if self.inner.shutting_down.load(Ordering::Acquire) {
                return Err(ServerError::Protocol("shutdown-in-progress".into()));
            }
            if let Some(process) = slot.as_ref() {
                if process.lifecycle().is_running() {
                    return Ok(Arc::clone(process));
                }
                let process = Arc::clone(process);
                let mut recovery = process.recovery_receiver();
                drop(slot);
                // The old lifecycle's Calls recovery must finish before a new
                // Node process starts new Calls, keeping recovery ordered at the
                // lifecycle boundary. A timeout is an explicit failure, never
                // permission to start while the old recovery is still running.
                if wait_for_recovery(&mut recovery, self.recovery_timeout()).await
                    == RecoveryWait::TimedOut
                {
                    return Err(ServerError::Protocol("local-loop-recovery-timeout".into()));
                }
                let mut slot = self.inner.process.lock().await;
                if slot
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &process))
                {
                    *slot = None;
                }
                continue;
            }
            let lifecycle = self
                .inner
                .local_loop
                .ensure_running(&self.inner.model_catalog_version)
                .await
                .map_err(|error| ServerError::Protocol(error.to_string()))?;
            let events = lifecycle.take_events().await;
            let (recovery, _) = watch::channel(false);
            let process = Arc::new(Process::new(Arc::clone(&lifecycle), recovery));
            if let Some(events) = events {
                spawn(Arc::clone(&process), events);
            } else {
                process.publish_recovery();
            }
            *slot = Some(Arc::clone(&process));
            return Ok(process);
        }
    }

    pub(crate) async fn start_turn_on(
        &self,
        process: Arc<Process>,
        request: StartTurn,
        generate_image_enabled: bool,
    ) -> ServerResult<LocalTurn> {
        let (sender, receiver) = mpsc::channel(TURN_QUEUE);
        let model_directory = Arc::new(OnceCell::new());
        let cancellation = Arc::new(TurnCancellation::default());
        let identity = TurnIdentity::new(
            request.request_id.clone(),
            request.session_id.clone(),
            request.turn_id.clone(),
        );
        let slot = TurnSlot::new(
            identity.clone(),
            sender,
            Arc::clone(&model_directory),
            Arc::clone(&cancellation),
        );
        admit_turn(&self.inner.shutting_down, &process.turns, slot)
            .await
            .map_err(|rejection| {
                ServerError::Protocol(
                    match rejection {
                        AdmissionRejection::ShuttingDown => "shutdown-in-progress",
                        AdmissionRejection::Duplicate => "request-id-in-use",
                    }
                    .into(),
                )
            })?;
        let correlation = match process
            .lifecycle()
            .responses()
            .allocate(Direction::RustToNode)
        {
            Ok(correlation) => correlation,
            Err(error) => {
                remove_turn(
                    &process.turns,
                    &process.turns_changed,
                    &request.request_id,
                    Some(&request.turn_id),
                )
                .await;
                return Err(ServerError::Protocol(error.to_string()));
            }
        };
        let (admission_sender, admission_receiver) = oneshot::channel();
        let request_sent = Arc::new(AtomicBool::new(false));
        process.admissions.lock().await.insert(
            correlation,
            AdmissionWaiter {
                identity: identity.clone(),
                correlation,
                sender: admission_sender,
                request_sent: Arc::clone(&request_sent),
            },
        );
        let frame = OutboundFrame::new(FrameType::RunRequest, process.lifecycle().id())
            .value("correlation_id", json!(correlation))
            .string("request_id", request.request_id.clone())
            .string("session_id", request.session_id.clone())
            .string("turn_id", request.turn_id.clone())
            .binary(request.raw_request)
            .value("model_selection", request.model_selection)
            .string("model_config_fingerprint", request.model_config_fingerprint)
            .value("conversation_identity", request.conversation_identity)
            .value("workspace_override", request.workspace_override)
            .value(
                "switch_revision",
                request
                    .switch_revision
                    .map(|revision| json!(revision))
                    .unwrap_or(serde_json::Value::Null),
            )
            .value("generate_image_enabled", json!(generate_image_enabled));
        if process.is_closing() || self.inner.shutting_down.load(Ordering::Acquire) {
            process.admissions.lock().await.remove(&correlation);
            let _ = process
                .lifecycle()
                .responses()
                .complete(Direction::RustToNode, correlation);
            remove_turn(
                &process.turns,
                &process.turns_changed,
                &request.request_id,
                Some(&request.turn_id),
            )
            .await;
            return Err(ServerError::Protocol("shutdown-in-progress".into()));
        }
        if let Err(error) = process.lifecycle().send(frame).await {
            process.admissions.lock().await.remove(&correlation);
            let _ = process
                .lifecycle()
                .responses()
                .complete(Direction::RustToNode, correlation);
            remove_turn(
                &process.turns,
                &process.turns_changed,
                &request.request_id,
                Some(&request.turn_id),
            )
            .await;
            return Err(ServerError::Protocol(error.to_string()));
        }
        request_sent.store(true, Ordering::Release);
        if process.is_closing() || self.inner.shutting_down.load(Ordering::Acquire) {
            process.admissions.lock().await.remove(&correlation);
            let _ = process
                .lifecycle()
                .responses()
                .complete(Direction::RustToNode, correlation);
            if process.claim_cancel(&request.request_id, &request.turn_id) {
                process
                    .send_cancel_frame(
                        &request.request_id,
                        &request.turn_id,
                        "shutdown",
                        "shutdown in progress",
                    )
                    .await;
            }
            process.expect_shutdown_late_settlement(&identity);
            process.record_abandonment_failure(identity);
            remove_turn(
                &process.turns,
                &process.turns_changed,
                &request.request_id,
                Some(&request.turn_id),
            )
            .await;
            return Err(ServerError::Protocol("shutdown-in-progress".into()));
        }
        let admission = tokio::time::timeout(ipc::ADMISSION_TIMEOUT, admission_receiver).await;
        match admission {
            Ok(Ok(Ok(()))) => Ok(LocalTurn {
                model_directory,
                request_id: request.request_id,
                session_id: request.session_id,
                turn_id: request.turn_id,
                frames: Mutex::new(receiver),
                owner: self.clone(),
                process: Some(Arc::clone(&process)),
                #[cfg(test)]
                test_client_send: None,
            }),
            Ok(Ok(Err(error))) => {
                let message = if error.message.is_empty() {
                    error.code
                } else {
                    format!("{}: {}", error.code, error.message)
                };
                Err(ServerError::Protocol(message))
            }
            Ok(Err(_)) => {
                let _ = process
                    .lifecycle()
                    .responses()
                    .complete(Direction::RustToNode, correlation);
                remove_turn(
                    &process.turns,
                    &process.turns_changed,
                    &request.request_id,
                    Some(&request.turn_id),
                )
                .await;
                Err(ServerError::Protocol(
                    "local-loop-unavailable: turn admission failed".into(),
                ))
            }
            Err(_) => {
                process.admissions.lock().await.remove(&correlation);
                let _ = process
                    .lifecycle()
                    .responses()
                    .complete(Direction::RustToNode, correlation);
                process.expect_shutdown_late_settlement(&identity);
                process.record_abandonment_failure(identity);
                remove_turn(
                    &process.turns,
                    &process.turns_changed,
                    &request.request_id,
                    Some(&request.turn_id),
                )
                .await;
                if process.claim_cancel(&request.request_id, &request.turn_id) {
                    process
                        .send_cancel_frame(
                            &request.request_id,
                            &request.turn_id,
                            "timeout",
                            "turn admission timed out",
                        )
                        .await;
                }
                Err(ServerError::Protocol(
                    "local-loop-unavailable: turn admission timed out".into(),
                ))
            }
        }
    }

    pub(crate) async fn commit_turn(&self, request_id: &str, turn_id: &str) -> ServerResult<()> {
        if self.inner.shutting_down.load(Ordering::Acquire) {
            return Err(ServerError::Protocol("shutdown-in-progress".into()));
        }
        let process = self.current().await?;
        let mut turns = process.turns.lock().await;
        if self.inner.shutting_down.load(Ordering::Acquire) {
            return Err(ServerError::Protocol("shutdown-in-progress".into()));
        }
        if process.is_closing() || !process.lifecycle().is_running() {
            return Err(ServerError::Protocol("local-loop-unavailable".into()));
        }
        if turns.is_live(request_id, turn_id) || process.has_settlement(request_id, turn_id) {
            return Ok(());
        }
        if turns.mark_live(request_id, turn_id) || process.has_settlement(request_id, turn_id) {
            Ok(())
        } else {
            Err(ServerError::Protocol(
                "local-loop-unavailable: turn is not admitted".into(),
            ))
        }
    }

    pub(crate) async fn assert_turn_open(
        &self,
        request_id: &str,
        turn_id: &str,
    ) -> ServerResult<()> {
        if self.inner.shutting_down.load(Ordering::Acquire) {
            return Err(ServerError::Protocol("shutdown-in-progress".into()));
        }
        let process = self.current().await?;
        let turns = process.turns.lock().await;
        if self.inner.shutting_down.load(Ordering::Acquire) {
            return Err(ServerError::Protocol("shutdown-in-progress".into()));
        }
        if process.is_closing() || !process.lifecycle().is_running() {
            return Err(ServerError::Protocol("local-loop-unavailable".into()));
        }
        if process.has_settlement(request_id, turn_id) {
            return Ok(());
        }
        if turns.is_live(request_id, turn_id) {
            Ok(())
        } else {
            Err(ServerError::Protocol(
                "local-loop-unavailable: turn is not admitted".into(),
            ))
        }
    }

    pub(crate) async fn abandon_turn(&self, request_id: &str, turn_id: &str) {
        if let Ok(process) = self.current().await {
            if process.has_settlement(request_id, turn_id) {
                return;
            }
            let (identity, live) = {
                let turns = process.turns.lock().await;
                (
                    turns.identity(request_id, turn_id).cloned(),
                    turns.is_live(request_id, turn_id),
                )
            };
            if let Some(identity) = identity {
                process.expect_late_settlement(&identity);
                if live {
                    process.record_abandonment_failure(identity);
                } else {
                    process.record_abandoned(identity);
                }
            }
            remove_turn(
                &process.turns,
                &process.turns_changed,
                request_id,
                Some(turn_id),
            )
            .await;
        }
    }

    pub(crate) async fn current(&self) -> ServerResult<Arc<Process>> {
        self.inner
            .process
            .lock()
            .await
            .clone()
            .ok_or_else(|| ServerError::Protocol("local-loop-unavailable".into()))
    }

    async fn send_client_message(
        &self,
        request_id: &str,
        turn_id: &str,
        bytes: Vec<u8>,
    ) -> ServerResult<()> {
        let process = self.current().await?;
        let session_id = {
            let turns = process.turns.lock().await;
            turns.session_id(request_id, turn_id).map(str::to_owned)
        };
        let Some(session_id) = session_id else {
            return Err(ServerError::Protocol("stale-request".into()));
        };
        let frame = OutboundFrame::new(FrameType::ClientMessage, process.lifecycle().id())
            .string("request_id", request_id)
            .string("session_id", session_id)
            .string("turn_id", turn_id)
            .binary(bytes);
        process
            .lifecycle()
            .send(frame)
            .await
            .map_err(|error| ServerError::Protocol(error.to_string()))
    }

    pub(crate) async fn cancel_turn(
        &self,
        request_id: &str,
        turn_id: &str,
        reason: &str,
    ) -> ServerResult<()> {
        let process = self.current().await?;
        let claimed = {
            let mut turns = process.turns.lock().await;
            match turns.slot_mut(request_id, turn_id) {
                Some(slot) => slot.claim_cancellation(),
                None => return Ok(()),
            }
        };
        if !claimed {
            return Ok(());
        }
        self.send_cancel_claimed(&process, request_id, turn_id, reason)
            .await
    }

    async fn send_cancel_claimed(
        &self,
        process: &Arc<Process>,
        request_id: &str,
        turn_id: &str,
        reason: &str,
    ) -> ServerResult<()> {
        let release = async {
            let mut turns = process.turns.lock().await;
            if let Some(slot) = turns.slot_mut(request_id, turn_id) {
                slot.release_cancellation();
                slot.clear_cancel_correlation();
            }
        };
        let code = cancellation_code(reason);
        if code == "model-switch" {
            release.await;
            return Err(ServerError::Protocol(
                "model switch must use finish_model_switch".into(),
            ));
        }
        let correlation = match process
            .lifecycle()
            .responses()
            .allocate(Direction::RustToNode)
        {
            Ok(correlation) => correlation,
            Err(error) => {
                release.await;
                return Err(ServerError::Protocol(error.to_string()));
            }
        };
        {
            let mut turns = process.turns.lock().await;
            if let Some(slot) = turns.slot_mut(request_id, turn_id) {
                slot.set_cancel_correlation(correlation);
            }
        }
        let frame = OutboundFrame::new(FrameType::RunCancel, process.lifecycle().id())
            .value("correlation_id", json!(correlation))
            .string("request_id", request_id)
            .string("turn_id", turn_id)
            .value("reason", json!({"code": code, "message": reason}));
        if let Err(error) = process.lifecycle().send(frame).await {
            let _ = process
                .lifecycle()
                .responses()
                .complete(Direction::RustToNode, correlation);
            release.await;
            return Err(ServerError::Protocol(error.to_string()));
        }
        Ok(())
    }

    pub(crate) async fn shutdown(&self) -> ServerResult<()> {
        let _shutdown = self.inner.shutdown_gate.lock().await;
        self.inner.shutting_down.store(true, Ordering::Release);
        let process = self.inner.process.lock().await.clone();
        let Some(process) = process else {
            self.inner.inference.close_all().await;
            return Ok(());
        };
        process.begin_close().await;
        process.shutdown_late.lock().clear();
        let admission_error = BridgeError {
            code: "shutdown-in-progress".into(),
            message: "shutdown in progress".into(),
            retry: Retry::Never,
            details: Vec::new(),
        };
        if !process.lifecycle().is_running() {
            if tokio::time::timeout(SHUTDOWN_RECOVERY_TIMEOUT, process.lifecycle().wait_exit())
                .await
                .is_err()
            {
                return Err(ServerError::Protocol(
                    "shutdown failed: local-loop exit wait timed out".into(),
                ));
            }
            process.fail_admissions(admission_error).await;
            let mut recovery = process.recovery_receiver();
            if wait_for_recovery(&mut recovery, SHUTDOWN_RECOVERY_TIMEOUT).await
                == RecoveryWait::TimedOut
            {
                return Err(ServerError::Protocol(
                    "shutdown failed: local-loop recovery timeout".into(),
                ));
            }
            self.inner.process.lock().await.take();
            self.inner.inference.close_all().await;
            return Ok(());
        }
        let snapshot = process.shutdown_identities().await;
        let drain = tokio::time::timeout(SHUTDOWN_DRAIN_TIMEOUT, async {
            process.fail_admissions(admission_error).await;
            for identity in &snapshot {
                let _ = self
                    .cancel_turn(&identity.request_id, &identity.turn_id, "shutdown")
                    .await;
            }
            process.wait_drained().await;
        })
        .await;
        if drain.is_err() {
            process.synthesize_shutdown_timeout().await;
        }
        if process.lifecycle().is_running() {
            self.inner.inference.close_all().await;
        }
        let mut recovery = process.recovery_receiver();
        let lifecycle_result = process.lifecycle().shutdown("shutdown").await;
        let mut lifecycle_error = lifecycle_result
            .as_ref()
            .err()
            .map(|error| error.to_string());
        if lifecycle_error.is_none() {
            if let Ok(exit) = &lifecycle_result {
                if exit.reason != ExitReason::Shutdown {
                    lifecycle_error = Some(format!(
                        "local-loop did not exit cleanly: {}",
                        exit.failure.as_deref().unwrap_or("forced termination")
                    ));
                }
            }
        }
        let recovery_ok = wait_for_recovery(&mut recovery, SHUTDOWN_RECOVERY_TIMEOUT).await
            == RecoveryWait::Ready;
        if !recovery_ok && lifecycle_error.is_none() {
            lifecycle_error = Some("local-loop recovery timeout".into());
        }
        let ack = process.lifecycle().take_shutdown_ack();
        if recovery_ok {
            self.inner.process.lock().await.take();
        }
        let observed = process.settlements_snapshot();
        let parsed_ack = ack.as_ref().and_then(parse_shutdown_ack);
        if lifecycle_error.is_none() && parsed_ack.is_none() && lifecycle_result.is_ok() {
            lifecycle_error = Some("local-loop shutdown acknowledgement missing".into());
        }
        let late_known = process.late_settlement_keys();
        let shutdown_late = process.shutdown_late_keys();
        let evaluation = evaluate_shutdown_with_known(
            &snapshot,
            &observed,
            parsed_ack.as_ref(),
            lifecycle_error.as_deref(),
            &late_known,
            &shutdown_late,
        );
        match evaluation {
            ShutdownEvaluation::Clean => {
                if drain.is_err() {
                    Err(ServerError::Protocol(
                        "client tool drain timed out during shutdown".into(),
                    ))
                } else {
                    Ok(())
                }
            }
            ShutdownEvaluation::Forced(message) => {
                Err(ServerError::Protocol(format!("shutdown forced: {message}")))
            }
            ShutdownEvaluation::Failed(message) => {
                Err(ServerError::Protocol(format!("shutdown failed: {message}")))
            }
        }
    }

    pub(crate) async fn finish_lifecycle<F>(&self, process: &Arc<Process>, clear_rpc: F)
    where
        F: FnOnce(),
    {
        let exit = process.lifecycle().wait_exit().await;
        process.begin_close().await;
        process
            .fail_admissions(BridgeError {
                code: "local-loop-unavailable".into(),
                message: "local loop exited before turn admission".into(),
                retry: Retry::NewRequest,
                details: Vec::new(),
            })
            .await;
        let lifecycle_id = process.lifecycle().id().to_owned();
        let (drained, uncommitted) = {
            let mut turns = process.turns.lock().await;
            let drained = turns.take_admitted();
            let uncommitted = turns.take_uncommitted();
            turns.clear();
            (drained, uncommitted)
        };
        process.turns_changed.notify_waiters();
        for identity in uncommitted {
            process.record_abandoned(identity);
        }
        let synthesized: Vec<(mpsc::Sender<Frame>, Frame)> = drained
            .into_iter()
            .filter_map(|(identity, sender)| {
                let event_id = process.next_event_id(&identity.session_id);
                let frame = synthesized_turn_end(
                    &lifecycle_id,
                    &identity,
                    &event_id,
                    "protocol-failure",
                    "local-loop-unavailable",
                )?;
                process.record_settlement(
                    identity,
                    TurnSettlement {
                        outcome: TurnOutcome::Error,
                        drain: DrainStatus::NotApplicable,
                    },
                );
                Some((sender, frame))
            })
            .collect();
        clear_rpc();
        self.inner.recovery_gate.wait().await;
        if exit.reason != ExitReason::Shutdown {
            self.inner
                .inference
                .recover_interrupted(&lifecycle_id)
                .await;
        }
        self.inner.inference.close_lifecycle(&lifecycle_id).await;
        for (sender, frame) in synthesized {
            let _ = tokio::time::timeout(Duration::from_millis(100), sender.send(frame)).await;
        }
        process.publish_recovery();
    }

    /// Test seam: hold the old lifecycle's recovery before it marks calls
    /// interrupted, so a new turn can prove it waits for the gate.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn block_recovery_for_test(&self) {
        self.inner.recovery_gate.block();
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn release_recovery_for_test(&self) {
        self.inner.recovery_gate.release();
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn set_recovery_timeout_for_test(&self, timeout: Duration) {
        *self
            .inner
            .recovery_timeout
            .lock()
            .expect("turn recovery timeout") = timeout;
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) async fn pid(&self) -> Option<u32> {
        self.current()
            .await
            .ok()
            .map(|process| process.lifecycle().pid())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) async fn wait_exit(&self) -> ServerResult<Exit> {
        Ok(self.current().await?.lifecycle().wait_exit().await)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) async fn close_input(&self) -> ServerResult<()> {
        self.current().await?.lifecycle().close_input().await;
        Ok(())
    }
}

pub(crate) fn is_terminal_kind(kind: FrameType) -> bool {
    kind == FrameType::TurnEnd
}

fn cancellation_code(reason: &str) -> &'static str {
    match reason {
        "user" => "user",
        "model-switch" => "model-switch",
        "shutdown" => "shutdown",
        "timeout" => "timeout",
        "client-disconnected" => "client-disconnected",
        _ => "lifecycle-ended",
    }
}

pub(crate) async fn admit_turn(
    shutting_down: &AtomicBool,
    turns: &Mutex<TurnRegistry>,
    slot: TurnSlot,
) -> Result<(), AdmissionRejection> {
    let mut turns = turns.lock().await;
    if shutting_down.load(Ordering::Acquire) {
        return Err(AdmissionRejection::ShuttingDown);
    }
    turns.admit(slot).map_err(|_| AdmissionRejection::Duplicate)
}

pub(crate) async fn route_frame(
    turns: &Mutex<TurnRegistry>,
    turns_changed: &Notify,
    request_id: &str,
    turn_id: Option<&str>,
    frame: Frame,
    terminal: bool,
) -> TurnRoute {
    let session_id = frame.string("session_id").map(str::to_owned);
    let sender = turns
        .lock()
        .await
        .sender(request_id, turn_id, session_id.as_deref());
    let outcome = match sender {
        Some(sender) => match sender.send(frame).await {
            Ok(()) => TurnRoute::Delivered,
            Err(_) => TurnRoute::ReceiverClosed,
        },
        None => TurnRoute::Unknown,
    };
    if (terminal && outcome != TurnRoute::Unknown) || outcome == TurnRoute::ReceiverClosed {
        remove_turn(turns, turns_changed, request_id, turn_id).await;
    }
    outcome
}

pub(crate) async fn remove_turn(
    turns: &Mutex<TurnRegistry>,
    turns_changed: &Notify,
    request_id: &str,
    turn_id: Option<&str>,
) -> TurnRemoval {
    let removal = turns.lock().await.remove(request_id, turn_id);
    if removal.removed() {
        turns_changed.notify_waiters();
    }
    removal
}

#[cfg(test)]
pub(crate) async fn flush_exit_state<F, S>(
    turns: &Mutex<TurnRegistry>,
    turns_changed: &Notify,
    clear_rpc: F,
    synth: S,
) where
    F: FnOnce(),
    S: Fn(&TurnIdentity) -> Option<Frame>,
{
    let drained = {
        let mut turns = turns.lock().await;
        let drained = turns.take_admitted();
        turns.clear();
        drained
    };
    turns_changed.notify_waiters();
    for (identity, sender) in drained {
        if let Some(frame) = synth(&identity) {
            let _ = tokio::time::timeout(Duration::from_millis(100), sender.send(frame)).await;
        }
    }
    clear_rpc();
}

#[cfg(test)]
pub(crate) async fn finish_exit_state<F, S>(
    turns: &Mutex<TurnRegistry>,
    turns_changed: &Notify,
    recovery: &watch::Sender<bool>,
    clear_rpc: F,
    synth: S,
) where
    F: FnOnce(),
    S: Fn(&TurnIdentity) -> Option<Frame>,
{
    flush_exit_state(turns, turns_changed, clear_rpc, synth).await;
    recovery.send_replace(true);
}

fn parse_turn_end_settlement(frame: &Frame) -> Option<TurnSettlement> {
    let outcome = match frame.string("outcome")? {
        "completed" => TurnOutcome::Completed,
        "cancelled" => TurnOutcome::Cancelled,
        "error" => TurnOutcome::Error,
        _ => return None,
    };
    let drain = frame
        .field("drain")?
        .get("status")?
        .as_str()
        .and_then(DrainStatus::parse)?;
    Some(TurnSettlement { outcome, drain })
}

fn parse_shutdown_ack(frame: &Frame) -> Option<ShutdownAck> {
    let status = match frame.string("status")? {
        "clean" => ShutdownAckStatus::Clean,
        "forced" => ShutdownAckStatus::Forced,
        "failed" => ShutdownAckStatus::Failed,
        _ => return None,
    };
    let mut turns = Vec::new();
    for turn in frame.field("turns")?.as_array()? {
        let object = turn.as_object()?;
        let request_id = object.get("request_id")?.as_str()?.to_owned();
        let turn_id = object.get("turn_id")?.as_str()?.to_owned();
        let settled = object.get("settlement")?.as_str()? == "settled";
        let drain_status = object
            .get("drain_status")?
            .as_str()
            .and_then(DrainStatus::parse)?;
        turns.push(ShutdownTurn {
            request_id,
            turn_id,
            settled,
            drain_status,
        });
    }
    let error_message = frame
        .field("error")
        .filter(|value| !value.is_null())
        .and_then(|error| {
            error
                .get("message")
                .and_then(serde_json::Value::as_str)
                .or_else(|| error.get("code").and_then(serde_json::Value::as_str))
                .map(str::to_owned)
        });
    Some(ShutdownAck {
        status,
        turns,
        error_message,
    })
}

pub(crate) fn synthesized_turn_end(
    lifecycle_id: &str,
    identity: &TurnIdentity,
    event_id: &str,
    reason: &str,
    message: &str,
) -> Option<Frame> {
    let frame = OutboundFrame::from_node(FrameType::TurnEnd, lifecycle_id)
        .string("request_id", identity.request_id.clone())
        .string("session_id", identity.session_id.clone())
        .string("turn_id", identity.turn_id.clone())
        .string("event_id", event_id)
        .string("outcome", "error")
        .string("reason", reason)
        .value(
            "drain",
            json!({"status": "not_applicable", "pending_exec_ids": []}),
        )
        .value("usage", serde_json::Value::Null)
        .value(
            "error",
            json!({"code": "unavailable", "message": message, "retry": "new-request"}),
        );
    let wire = frame.encode().ok()?;
    ipc::decode_frame(&wire, Direction::NodeToRust).ok()
}
