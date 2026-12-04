//! In-memory model-switch coordination for one Rust process.
//!
//! No switch marker is persisted: after a crash/restart the durable
//! `conversation_routes` projection is the only continuation state. The
//! coordinator owns switch ids, revisions, the old source identity, and the
//! retry gate; it never stores a second history.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

pub mod checkpoint;
mod lifecycle;
pub use lifecycle::{SourceContext, SwitchAcceptance};

use crate::{
    cursor::transport::{TransportHandle, TransportRegistry},
    local_loop::FrameType,
    model::ModelSelection,
    store::RouteKind,
    Error, Result,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwitchPhase {
    Cancelling,
    Draining,
    Barrier,
    Dispatching,
    RetryRequired,
}

#[derive(Clone, Debug)]
pub struct Blob {
    pub hash: String,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug)]
pub struct Checkpoint {
    pub history: Vec<u8>,
    pub blobs: Vec<Blob>,
    pub last_event_id: Option<String>,
}

#[derive(Clone, Debug)]
pub struct SourceTurn {
    pub request_id: String,
    pub turn_id: String,
    pub route: RouteKind,
}

#[derive(Clone, Debug)]
pub struct SwitchTicket {
    pub switch_id: String,
    pub revision: u32,
}

#[derive(Clone, Debug)]
pub struct SwitchState {
    pub ticket: SwitchTicket,
    pub target: ModelSelection,
    pub source: Option<SourceTurn>,
    pub phase: SwitchPhase,
    pub error: Option<String>,
}

#[derive(Clone)]
pub struct BlobRoute {
    pub handle: Arc<TransportHandle>,
}

pub struct BlobRouteGuard {
    _gate: tokio::sync::OwnedMutexGuard<()>,
    route: Arc<parking_lot::Mutex<Option<BlobRoute>>>,
}

impl Drop for BlobRouteGuard {
    fn drop(&mut self) {
        self.route.lock().take();
    }
}

/// Held from the routing decision until the target dispatch is accepted. A
/// model switch either sees the claim and returns `switch-conflict`, or the
/// claim sees the switch state and returns `switch-conflict`; both checks and
/// their registration happen under one coordinator lock.
pub struct DispatchClaim {
    tables: Arc<parking_lot::Mutex<Tables>>,
    conversation_id: String,
}

impl Drop for DispatchClaim {
    fn drop(&mut self) {
        self.tables.lock().dispatching.remove(&self.conversation_id);
    }
}

impl std::fmt::Debug for DispatchClaim {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DispatchClaim")
            .field("conversation_id", &self.conversation_id)
            .finish()
    }
}

#[derive(Default)]
struct Tables {
    states: HashMap<String, SwitchState>,
    sources: HashMap<String, SourceTurn>,
    /// Conversations with an accepted routing decision whose target has not
    /// been registered as the active source yet.
    dispatching: HashSet<String>,
}

#[derive(Clone, Default)]
pub struct SwitchCoordinator {
    tables: Arc<parking_lot::Mutex<Tables>>,
    /// A prepare/barrier may ask the client for missing blobs. The route is
    /// process-global and serialized; it is bound to one request/switch while
    /// the guard lives, so concurrent barriers cannot cross-route blobs.
    blob_gate: Arc<tokio::sync::Mutex<()>>,
    blob_route: Arc<parking_lot::Mutex<Option<BlobRoute>>>,
}

impl SwitchCoordinator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records the active source turn. An in-flight switch that was resumed
    /// without a live source (for example after a restart) adopts the same
    /// identity, so an explicit retry can validate the cancelled checkpoint.
    pub fn record_source(&self, conversation_id: &str, source: SourceTurn) {
        let mut tables = self.tables.lock();
        if let Some(state) = tables.states.get_mut(conversation_id) {
            if state.source.is_none() {
                state.source = Some(source.clone());
            }
        }
        tables.sources.insert(conversation_id.to_owned(), source);
    }

    pub fn state(&self, conversation_id: &str) -> Option<SwitchState> {
        self.tables.lock().states.get(conversation_id).cloned()
    }

    pub fn retry_required(&self, conversation_id: &str) -> bool {
        self.state(conversation_id)
            .is_some_and(|state| state.phase == SwitchPhase::RetryRequired)
    }

    /// Registers an ordinary (non-switch) dispatch. The check and the claim
    /// are one atomic ownership change: a switch that begins afterwards sees
    /// this claim instead of racing the ordinary turn to dispatch.
    pub fn claim_dispatch(&self, conversation_id: &str) -> Result<DispatchClaim> {
        let mut tables = self.tables.lock();
        if tables.states.contains_key(conversation_id) {
            return Err(Error::Protocol(
                "switch-conflict: the conversation is already switching models".into(),
            ));
        }
        if !tables.dispatching.insert(conversation_id.to_owned()) {
            return Err(Error::Protocol(
                "switch-conflict: the conversation already has a turn dispatching".into(),
            ));
        }
        Ok(DispatchClaim {
            tables: Arc::clone(&self.tables),
            conversation_id: conversation_id.to_owned(),
        })
    }

    /// Starts a new switch or resumes the same retry with an increased
    /// revision. A different concurrent switch, or an ordinary dispatch that
    /// already claimed the conversation, is an explicit conflict.
    pub fn begin(&self, conversation_id: &str, target: ModelSelection) -> Result<SwitchTicket> {
        let mut tables = self.tables.lock();
        if tables.dispatching.contains(conversation_id) {
            return Err(Error::Protocol(
                "switch-conflict: the conversation already has a turn dispatching".into(),
            ));
        }
        let source = tables.sources.get(conversation_id).cloned();
        if let Some(state) = tables.states.get_mut(conversation_id) {
            if state.phase != SwitchPhase::RetryRequired {
                return Err(Error::Protocol(
                    "switch-conflict: the conversation already has an active model switch".into(),
                ));
            }
            let revision = state
                .ticket
                .revision
                .checked_add(1)
                .ok_or_else(|| Error::Protocol("switch-revision-exhausted".into()))?;
            state.ticket.revision = revision;
            state.target = target;
            state.phase = SwitchPhase::Cancelling;
            state.error = None;
            if state.source.is_none() {
                state.source = source;
            }
            return Ok(state.ticket.clone());
        }
        let ticket = SwitchTicket {
            switch_id: uuid::Uuid::new_v4().to_string(),
            revision: 1,
        };
        tables.states.insert(
            conversation_id.to_owned(),
            SwitchState {
                ticket: ticket.clone(),
                target,
                source,
                phase: SwitchPhase::Cancelling,
                error: None,
            },
        );
        Ok(ticket)
    }

    pub fn set_phase(&self, conversation_id: &str, phase: SwitchPhase) {
        if let Some(state) = self.tables.lock().states.get_mut(conversation_id) {
            state.phase = phase;
        }
    }

    pub fn fail_retry(&self, conversation_id: &str, error: String) {
        if let Some(state) = self.tables.lock().states.get_mut(conversation_id) {
            state.phase = SwitchPhase::RetryRequired;
            state.error = Some(error);
        }
    }

    pub fn finish(&self, conversation_id: &str) {
        self.tables.lock().states.remove(conversation_id);
    }

    pub async fn open_blob_route(&self, route: BlobRoute) -> BlobRouteGuard {
        let gate = self.blob_gate.clone().lock_owned().await;
        *self.blob_route.lock() = Some(route);
        BlobRouteGuard {
            _gate: gate,
            route: self.blob_route.clone(),
        }
    }

    pub async fn blob_lock(&self) -> tokio::sync::OwnedMutexGuard<()> {
        self.blob_gate.clone().lock_owned().await
    }

    pub fn blob_handle(&self) -> Option<Arc<TransportHandle>> {
        self.blob_route
            .lock()
            .as_ref()
            .map(|route| Arc::clone(&route.handle))
    }
}

/// H5 boundary: a best-of-n child is paused by its own conversation id, and
/// only while an old source request is active. Parent identity is a worktree
/// concern, never this comparison.
fn should_pause_for_switch(child_present: bool, source_present: bool) -> bool {
    child_present && source_present
}

pub struct CompletedSwitch {
    pub checkpoint: Checkpoint,
    pub source_was_active: bool,
}

/// Cancels the active Local source through `finish_model_switch`, validates its
/// completion, and waits for the old route to reach a terminal state.
pub async fn cancel_local_source(
    registry: &TransportRegistry,
    source: &SourceTurn,
    ticket: &SwitchTicket,
) -> Result<CompletedSwitch> {
    let handle = registry
        .local(&source.request_id)
        .await
        .ok_or_else(|| Error::Protocol("stale-request: the old Local route is gone".into()))?;
    if handle.is_terminal() {
        return Ok(CompletedSwitch {
            checkpoint: Checkpoint {
                history: Vec::new(),
                blobs: Vec::new(),
                last_event_id: None,
            },
            source_was_active: false,
        });
    }
    handle.mark_switch_cancel();
    let reply = registry
        .bridge()
        .finish_model_switch(
            &source.request_id,
            &source.turn_id,
            &ticket.switch_id,
            ticket.revision,
        )
        .await?;
    if reply.frame.kind() == FrameType::Error {
        return Err(switch_frame_error(&reply.frame));
    }
    let result = parse_switch_result(&reply.frame)?;
    let blobs = validate_bridge_blobs(reply.blobs)?;
    tokio::time::timeout(std::time::Duration::from_secs(30), handle.wait_terminal())
        .await
        .map_err(|_| {
            Error::Protocol("switch-retry-required: the old Local turn did not end".into())
        })?;
    let history = result.history.ok_or_else(|| {
        Error::Protocol("switch-retry-required: switch completion has no history".into())
    })?;
    Ok(CompletedSwitch {
        checkpoint: Checkpoint {
            history,
            blobs,
            last_event_id: result.last_event_id,
        },
        source_was_active: true,
    })
}

pub fn validate_bridge_blobs(
    blobs: Vec<crate::local_loop::bridge::SwitchBlob>,
) -> Result<Vec<Blob>> {
    use sha2::{Digest, Sha256};
    let mut out = Vec::with_capacity(blobs.len());
    let mut seen = HashSet::new();
    for blob in blobs {
        let bytes = hex::decode(&blob.hash)
            .map_err(|error| Error::Protocol(format!("checkpoint-blob-invalid: {error}")))?;
        if bytes.len() != 32 {
            return Err(Error::Protocol(
                "checkpoint-blob-invalid: blob hash must be 32 bytes".into(),
            ));
        }
        if !seen.insert(blob.hash.clone()) {
            return Err(Error::Protocol(
                "checkpoint-blob-invalid: duplicate blob hash".into(),
            ));
        }
        if Sha256::digest(&blob.bytes).as_slice() != bytes.as_slice() {
            return Err(Error::Protocol(
                "checkpoint-blob-invalid: blob bytes do not match the hash".into(),
            ));
        }
        out.push(Blob {
            hash: blob.hash,
            bytes: blob.bytes,
        });
    }
    Ok(out)
}

pub struct SwitchResult {
    pub status: String,
    pub session_id: Option<String>,
    pub last_event_id: Option<String>,
    pub history: Option<Vec<u8>>,
}

pub fn parse_switch_result(frame: &crate::local_loop::Frame) -> Result<SwitchResult> {
    if let Some(error) = frame.bridge_error() {
        return Err(result_error(error));
    }
    let status = frame
        .string("status")
        .ok_or_else(|| Error::Protocol("protocol-error: switch result has no status".into()))?;
    let history = frame.binary().map(Vec::from);
    Ok(SwitchResult {
        status: status.into(),
        session_id: frame.string("session_id").map(str::to_owned),
        last_event_id: frame.string("last_event_id").map(str::to_owned),
        history,
    })
}

pub struct BarrierResult {
    pub session_id: Option<String>,
    pub last_event_id: Option<String>,
    pub history: Option<Vec<u8>>,
}

pub fn parse_barrier_result(frame: &crate::local_loop::Frame) -> Result<BarrierResult> {
    if frame.kind() == FrameType::Error {
        return Err(switch_frame_error(frame));
    }
    if let Some(error) = frame.bridge_error() {
        return Err(result_error(error));
    }
    let history = frame.binary().map(Vec::from);
    Ok(BarrierResult {
        session_id: frame.string("session_id").map(str::to_owned),
        last_event_id: frame.string("last_event_id").map(str::to_owned),
        history,
    })
}

fn result_error(error: crate::local_loop::ipc::BridgeError) -> Error {
    if error.code == "stale-request" || error.code == "switch-conflict" {
        return Error::Protocol(format!("{}: {}", error.code, error.message));
    }
    if error.code == "exec-drain-timeout" {
        return Error::Protocol(format!("exec-drain-timeout: {}", error.message));
    }
    Error::Protocol(format!("switch-retry-required: {}", error.message))
}

fn switch_frame_error(frame: &crate::local_loop::Frame) -> Error {
    Error::Protocol(format!(
        "{}: {}",
        frame.string("code").unwrap_or("switch-retry-required"),
        frame
            .bridge_error()
            .map(|error| error.message)
            .or_else(|| frame.string("message").map(str::to_owned))
            .unwrap_or_else(|| "model switch failed".into())
    ))
}

/// A Local target reuses the session identity; the caller decides whether a
/// barrier opened it. This helper creates the pre-dispatch route used for
/// client KV GETs during an Official→Local barrier. The first append seqno is
/// consumed here, before any barrier GET can race it, so a fast client reply
/// is contiguous instead of waiting for a frame the inbox never sees.
pub async fn pre_dispatch_handle(
    registry: &TransportRegistry,
    request_id: &str,
    session_id: &str,
    turn_id: &str,
    initial_seqno: i64,
) -> Arc<TransportHandle> {
    let handle = TransportHandle::pending(request_id, session_id, turn_id);
    handle.inbox().mark_initial(initial_seqno);
    registry.insert_local(handle.clone()).await;
    handle
}

#[cfg(test)]
#[path = "../../tests/unit/cursor/switch.rs"]
mod tests;
