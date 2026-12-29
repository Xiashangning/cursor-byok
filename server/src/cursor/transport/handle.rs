//! One Local request's output hub, ordered input, and cancellation handle.

use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};

use bytes::Bytes;
use prost::Message;
use tokio::sync::{oneshot, OwnedMutexGuard};

use crate::{
    cursor::{
        protocol::{
            connect::{self, ConnectCode, ConnectStreamError},
            proto::agent::v1 as pb,
        },
        transport::{
            inbox::{OrderedInbox, ProcessInboxBudget},
            output::{OutputHub, OutputReceiver, PollReceiver, POLL_IDLE_TIMEOUT},
        },
    },
    local_loop::{Frame, FrameType, LocalTurn},
    worktree::{turn_end_drain_safe, WorktreeCleanupOutcome, WORKTREE_CLEANUP_BUDGET},
    Error, Result,
};

const CLIENT_BLOB_TIMEOUT: Duration = Duration::from_secs(30);
/// Late client KV replies are dropped instead of reaching the runtime. The
/// record is bounded: an id older than this many expired requests is treated
/// as unknown protocol state, never as unbounded retained memory.
const EXPIRED_BLOB_LIMIT: usize = 256;
/// Checkpoint KV GETs allocate from the high half of the uint32 id space. The
/// 3.27 runtime allocates its own KV ids from the low end on the same stream;
/// the disjoint range lets a missing/expired reply be attributed to this
/// request instead of being forwarded as a runtime message.
const CHECKPOINT_BLOB_ID_BASE: u32 = 0x8000_0000;
/// Server-initiated Git commands use a disjoint Exec id range. Their replies
/// are correlated here and never enter the Node runtime's Exec manager.
const HIDDEN_SHELL_ID_BASE: u32 = 0x4000_0000;

#[derive(Default)]
struct ExpiredIds {
    ids: std::collections::HashSet<u32>,
    order: std::collections::VecDeque<u32>,
}

impl ExpiredIds {
    fn insert(&mut self, id: u32) {
        if !self.ids.insert(id) {
            return;
        }
        self.order.push_back(id);
        while self.order.len() > EXPIRED_BLOB_LIMIT {
            if let Some(oldest) = self.order.pop_front() {
                self.ids.remove(&oldest);
            }
        }
    }

    fn take(&mut self, id: u32) -> bool {
        if self.ids.remove(&id) {
            self.order.retain(|expired| *expired != id);
            return true;
        }
        false
    }
}

enum BlobReply {
    /// The reply belonged to a live KV GET.
    Delivered,
    /// The reply arrived after its deadline or cancellation; drop it.
    Expired,
    /// This request issued that id and already consumed it.
    Unknown,
    /// Not a checkpoint KV reply; the runtime owns the frame.
    NotBlob,
}

struct HiddenShellPending {
    exec_id: String,
    sender: oneshot::Sender<Result<HiddenShellOutput>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HiddenShellOutput {
    pub succeeded: bool,
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

enum HiddenShellReply {
    Delivered,
    Expired,
    Unknown,
    NotShell,
}

type BeforeTerminal = Arc<
    dyn Fn(bool, bool, bool) -> Pin<Box<dyn Future<Output = WorktreeCleanupOutcome> + Send>>
        + Send
        + Sync,
>;

struct HiddenShellGuard<'a> {
    handle: &'a TransportHandle,
    id: u32,
    armed: bool,
}

impl HiddenShellGuard<'_> {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for HiddenShellGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if self.handle.hidden_shells.lock().remove(&self.id).is_some() {
            self.handle.expired_hidden_shells.lock().insert(self.id);
        }
    }
}

#[derive(Default)]
struct ClientInput {
    turn: Option<Arc<LocalTurn>>,
    prelude: Vec<Vec<u8>>,
}

pub struct TransportHandle {
    request_id: String,
    session_id: String,
    turn_id: String,
    output: Arc<OutputHub>,
    client_input: parking_lot::Mutex<ClientInput>,
    client_send: Arc<tokio::sync::Mutex<()>>,
    inbox: Arc<OrderedInbox>,
    terminal: AtomicBool,
    terminal_claimed: AtomicBool,
    terminal_notify: tokio::sync::Notify,
    first_output: AtomicBool,
    checkpoint_activity: AtomicU64,
    output_notify: tokio::sync::Notify,
    switch_cancel: AtomicBool,
    output_detached: AtomicBool,
    before_terminal: parking_lot::Mutex<Option<BeforeTerminal>>,
    next_blob_id: AtomicU32,
    blobs: parking_lot::Mutex<HashMap<u32, oneshot::Sender<Option<Vec<u8>>>>>,
    expired_blobs: parking_lot::Mutex<ExpiredIds>,
    next_hidden_shell_id: AtomicU32,
    hidden_shells: parking_lot::Mutex<HashMap<u32, HiddenShellPending>>,
    expired_hidden_shells: parking_lot::Mutex<ExpiredIds>,
    blob_timeout_ms: std::sync::atomic::AtomicU64,
    before_terminal_timeout_ms: std::sync::atomic::AtomicU64,
    turn_end_cleanup_safe: AtomicBool,
    #[cfg(test)]
    cancel_reasons: parking_lot::Mutex<Vec<String>>,
}

impl TransportHandle {
    pub fn new(turn: Arc<LocalTurn>) -> Arc<Self> {
        let handle =
            Self::pending_with_budget(&turn.request_id, &turn.session_id, &turn.turn_id, None);
        handle.client_input.lock().turn = Some(turn);
        spawn_pump(Arc::clone(&handle));
        handle
    }

    /// A route that exists before its Local run starts. It can answer client KV
    /// GETs during a switch barrier and receives the turn once dispatch starts.
    pub fn pending(request_id: &str, session_id: &str, turn_id: &str) -> Arc<Self> {
        Self::pending_with_budget(request_id, session_id, turn_id, None)
    }

    pub(crate) fn pending_with_process_budget(
        request_id: &str,
        session_id: &str,
        turn_id: &str,
        budget: Arc<ProcessInboxBudget>,
    ) -> Arc<Self> {
        Self::pending_with_budget(request_id, session_id, turn_id, Some(budget))
    }

    pub(crate) fn completed_initial_append(request_id: &str, session_id: &str) -> Arc<Self> {
        let handle = Self::pending(request_id, session_id, request_id);
        handle.inbox.mark_initial(0);
        handle.inbox.close();
        let ended = pb::AgentServerMessage {
            message: Some(pb::agent_server_message::Message::InteractionUpdate(
                pb::InteractionUpdate {
                    message: Some(pb::interaction_update::Message::TurnEnded(
                        pb::TurnEndedUpdate::default(),
                    )),
                    ..Default::default()
                },
            )),
            ..Default::default()
        };
        handle.emit(connect::encode_message(&ended).expect("turn ended encodes"));
        let _ = handle.claim_terminal();
        handle.publish_terminal(connect::encode_end_stream());
        handle
    }

    fn pending_with_budget(
        request_id: &str,
        session_id: &str,
        turn_id: &str,
        budget: Option<Arc<ProcessInboxBudget>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            request_id: request_id.into(),
            session_id: session_id.into(),
            turn_id: turn_id.into(),
            output: Arc::new(OutputHub::default()),
            client_input: parking_lot::Mutex::new(ClientInput::default()),
            client_send: Arc::new(tokio::sync::Mutex::new(())),
            inbox: Arc::new(
                budget.map_or_else(OrderedInbox::default, OrderedInbox::with_process_budget),
            ),
            terminal: AtomicBool::new(false),
            terminal_claimed: AtomicBool::new(false),
            terminal_notify: tokio::sync::Notify::new(),
            first_output: AtomicBool::new(false),
            checkpoint_activity: AtomicU64::new(0),
            output_notify: tokio::sync::Notify::new(),
            switch_cancel: AtomicBool::new(false),
            output_detached: AtomicBool::new(false),
            before_terminal: parking_lot::Mutex::new(None),
            next_blob_id: AtomicU32::new(CHECKPOINT_BLOB_ID_BASE),
            blobs: parking_lot::Mutex::new(HashMap::new()),
            expired_blobs: parking_lot::Mutex::new(ExpiredIds::default()),
            next_hidden_shell_id: AtomicU32::new(HIDDEN_SHELL_ID_BASE),
            hidden_shells: parking_lot::Mutex::new(HashMap::new()),
            expired_hidden_shells: parking_lot::Mutex::new(ExpiredIds::default()),
            blob_timeout_ms: std::sync::atomic::AtomicU64::new(
                CLIENT_BLOB_TIMEOUT.as_millis() as u64
            ),
            before_terminal_timeout_ms: std::sync::atomic::AtomicU64::new(
                WORKTREE_CLEANUP_BUDGET.as_millis() as u64,
            ),
            turn_end_cleanup_safe: AtomicBool::new(false),
            #[cfg(test)]
            cancel_reasons: parking_lot::Mutex::new(Vec::new()),
        })
    }

    /// Attaches a turn to a pre-created route and flushes client messages that
    /// arrived before dispatch. The flush owns the delivery lock, so later
    /// messages cannot overtake it even though it runs in the background.
    pub async fn attach(self: &Arc<Self>, turn: Arc<LocalTurn>) {
        if self.client_input.lock().turn.is_some() {
            return;
        }
        let send_guard = Arc::clone(&self.client_send).lock_owned().await;
        let (turn, prelude) = {
            let mut input = self.client_input.lock();
            if input.turn.is_some() {
                return;
            }
            input.turn = Some(turn);
            let turn = Arc::clone(input.turn.as_ref().expect("turn was just attached"));
            (turn, std::mem::take(&mut input.prelude))
        };
        spawn_pump(Arc::clone(self));
        if self.output_detached.load(Ordering::Acquire) {
            let handle = Arc::clone(self);
            tokio::spawn(async move {
                handle.cancel("client-disconnected").await;
            });
            return;
        }
        if !prelude.is_empty() {
            tokio::spawn(async move {
                let _send_guard = send_guard;
                for bytes in prelude {
                    if let Err(error) = turn.send_client_message(bytes).await {
                        tracing::warn!(
                            target: "cursor_server::local_loop",
                            %error,
                            "cannot flush a pre-dispatch client message"
                        );
                        break;
                    }
                }
            });
        }
    }

    /// Test seam: exercise the expired-reply path without waiting 30 seconds.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_blob_timeout_for_test(&self, timeout: Duration) {
        self.blob_timeout_ms
            .store(timeout.as_millis() as u64, Ordering::Release);
    }

    /// Test seam: exercise the bounded pre-terminal cleanup without waiting 10s.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_before_terminal_budget_for_test(&self, timeout: Duration) {
        self.before_terminal_timeout_ms
            .store(timeout.as_millis() as u64, Ordering::Release);
    }

    pub fn request_id(&self) -> &str {
        &self.request_id
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn turn_id(&self) -> &str {
        &self.turn_id
    }

    pub fn inbox(&self) -> &Arc<OrderedInbox> {
        &self.inbox
    }

    pub fn subscribe(&self) -> Option<OutputReceiver> {
        self.output.subscribe()
    }

    pub fn subscribe_poll(
        self: &Arc<Self>,
        start_request: bool,
    ) -> Result<OwnedMutexGuard<PollReceiver>> {
        let (receiver, first) = self.output.subscribe_poll(start_request)?;
        if first {
            let handle = Arc::clone(self);
            tokio::spawn(async move {
                if handle.output.expire_idle_poll(POLL_IDLE_TIMEOUT).await {
                    handle.cancel_if_unobserved();
                }
            });
        }
        Ok(receiver)
    }

    pub fn finish_poll(&self) {
        self.output.finish_poll();
    }

    pub fn emit(&self, frame: Bytes) -> bool {
        let accepted = self.output.emit(frame);
        if !accepted {
            self.close_output();
        }
        accepted
    }

    pub fn terminal(&self) -> Option<Bytes> {
        self.output.terminal()
    }

    pub fn has_subscribers(&self) -> bool {
        self.output.has_subscribers()
    }

    pub fn close_output(&self) {
        self.output.close();
    }

    /// A disconnected last consumer ends this Run. A later subscription may
    /// replay its terminal, but cannot revive its client tool channel.
    pub fn cancel_if_unobserved(self: &Arc<Self>) {
        if self.is_terminal()
            || self.has_subscribers()
            || self.output_detached.swap(true, Ordering::AcqRel)
        {
            return;
        }
        {
            let mut blobs = self.blobs.lock();
            let mut expired = self.expired_blobs.lock();
            for (id, _) in blobs.drain() {
                expired.insert(id);
            }
        }
        {
            let mut shells = self.hidden_shells.lock();
            let mut expired = self.expired_hidden_shells.lock();
            for (id, _) in shells.drain() {
                expired.insert(id);
            }
        }
        let handle = Arc::clone(self);
        tokio::spawn(async move {
            handle.cancel("client-disconnected").await;
        });
    }

    pub fn is_terminal(&self) -> bool {
        self.terminal.load(Ordering::Acquire)
    }

    pub async fn wait_terminal(&self) {
        loop {
            let notified = self.terminal_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.is_terminal() {
                return;
            }
            notified.await;
        }
    }

    /// Marks the first real Node output for this route. A blob prepare that
    /// needs client KV must happen before this point; after it the route no
    /// longer needs the process-wide blob gate.
    pub fn mark_first_output(&self) {
        if !self.first_output.swap(true, Ordering::AcqRel) {
            self.output_notify.notify_waiters();
        }
    }

    pub async fn wait_first_output(&self) {
        loop {
            let notified = self.output_notify.notified();
            if self.first_output.load(Ordering::Acquire) || self.is_terminal() {
                return;
            }
            notified.await;
        }
    }

    fn mark_checkpoint_activity(&self) {
        self.checkpoint_activity.fetch_add(1, Ordering::AcqRel);
        self.output_notify.notify_waiters();
    }

    /// Waits for real Node output while checkpoint KV exchanges reset the idle deadline.
    pub async fn wait_first_output_idle(&self, idle_timeout: Duration) -> bool {
        loop {
            let activity = self.checkpoint_activity.load(Ordering::Acquire);
            let notified = self.output_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.first_output.load(Ordering::Acquire) || self.is_terminal() {
                return true;
            }
            if self.checkpoint_activity.load(Ordering::Acquire) != activity {
                continue;
            }
            if tokio::time::timeout(idle_timeout, notified).await.is_err() {
                if self.first_output.load(Ordering::Acquire) || self.is_terminal() {
                    return true;
                }
                if self.checkpoint_activity.load(Ordering::Acquire) == activity {
                    return false;
                }
            }
        }
    }

    /// Marks this old Local turn as a model-switch source. Its runtime
    /// cancellation error becomes the single Canceled terminal for the client.
    pub fn mark_switch_cancel(&self) {
        self.switch_cancel.store(true, Ordering::Release);
    }

    pub fn clear_switch_cancel(&self) {
        self.switch_cancel.store(false, Ordering::Release);
    }

    /// Registers the child owner that must settle before the transport closes
    /// its Bidi inbox and publishes the terminal output frame. The second flag
    /// marks a Rust-synthesized process-loss terminal: ownership must be
    /// retained for startup reconciliation, not settled destructively. The
    /// third flag is true only for a real Node `turn_end` whose Exec drain is
    /// `drained` or `not_applicable`; every other terminal retains ownership.
    /// The returned internal outcome is traced only; it never changes the
    /// terminal.
    pub fn on_before_terminal<F>(&self, callback: F)
    where
        F: Fn(bool, bool, bool) -> Pin<Box<dyn Future<Output = WorktreeCleanupOutcome> + Send>>
            + Send
            + Sync
            + 'static,
    {
        *self.before_terminal.lock() = Some(Arc::new(callback));
    }

    pub(crate) fn turn_end_cleanup_safe(&self) -> bool {
        self.turn_end_cleanup_safe.load(Ordering::Acquire)
    }

    async fn run_before_terminal(
        &self,
        completed: bool,
        process_lost: bool,
        cleanup_safe: bool,
    ) -> Option<WorktreeCleanupOutcome> {
        let callback = self.before_terminal.lock().clone()?;
        let timeout =
            Duration::from_millis(self.before_terminal_timeout_ms.load(Ordering::Acquire));
        let outcome =
            match tokio::time::timeout(timeout, callback(completed, process_lost, cleanup_safe))
                .await
            {
                Ok(outcome) => outcome,
                Err(_) => WorktreeCleanupOutcome::RetainedTimeout,
            };
        match &outcome {
            WorktreeCleanupOutcome::RetainedTimeout
            | WorktreeCleanupOutcome::RetainedDirty
            | WorktreeCleanupOutcome::RetainedFailed(_) => tracing::warn!(
                target: "cursor_server::worktree",
                request_id = %self.request_id,
                completed,
                process_lost,
                cleanup_safe,
                outcome = %outcome,
                "worktree pre-terminal cleanup retained ownership"
            ),
            WorktreeCleanupOutcome::Cleaned | WorktreeCleanupOutcome::RetainedPaused => {
                tracing::debug!(
                    target: "cursor_server::worktree",
                    request_id = %self.request_id,
                    completed,
                    process_lost,
                    cleanup_safe,
                    outcome = %outcome,
                    "worktree pre-terminal cleanup finished"
                );
            }
        }
        Some(outcome)
    }

    /// Fails a pre-dispatch route before a Local turn exists. No run, provider
    /// request or checkpoint is created.
    pub async fn fail_terminal(self: &Arc<Self>, message: &str) {
        if !self.claim_terminal() {
            return;
        }
        let terminal = connect::encode_error_end_stream(&ConnectStreamError {
            code: ConnectCode::Unavailable,
            message: message.into(),
            details: Vec::new(),
        })
        .expect("static failure terminal encodes");
        self.run_before_terminal(false, false, false).await;
        self.inbox.close();
        self.publish_terminal(terminal);
    }

    /// One client KV GET over this request's RunSSE/RunPoll output. The client
    /// answers with a KvClientMessage on the same request's BidiAppend.
    pub async fn request_client_blob(&self, hash: &str) -> Result<Vec<u8>> {
        let hash_bytes = hex::decode(hash)
            .map_err(|error| Error::Protocol(format!("invalid checkpoint blob hash: {error}")))?;
        if hash_bytes.len() != 32 {
            return Err(Error::Protocol(
                "checkpoint blob hash must be 32 bytes".into(),
            ));
        }
        let id = self.next_blob_id.fetch_add(1, Ordering::AcqRel);
        if id < CHECKPOINT_BLOB_ID_BASE {
            return Err(Error::Protocol("client blob id exhausted".into()));
        }
        let (sender, receiver) = oneshot::channel();
        {
            let mut blobs = self.blobs.lock();
            if self.output_detached.load(Ordering::Acquire) {
                return Err(Error::Protocol("checkpoint-blob-unavailable".into()));
            }
            blobs.insert(id, sender);
        }
        let message = pb::AgentServerMessage {
            ttft_breakdown: None,
            message: Some(pb::agent_server_message::Message::KvServerMessage(
                pb::KvServerMessage {
                    id,
                    span_context: None,
                    message: Some(pb::kv_server_message::Message::GetBlobArgs(
                        pb::GetBlobArgs {
                            blob_id: hash_bytes.clone(),
                        },
                    )),
                },
            )),
        };
        let frame = connect::encode_message(&message)?;
        if !self.emit(frame) {
            self.blobs.lock().remove(&id);
            self.expired_blobs.lock().insert(id);
            return Err(Error::Protocol("checkpoint-blob-unavailable".into()));
        }
        self.mark_checkpoint_activity();
        let timeout = Duration::from_millis(self.blob_timeout_ms.load(Ordering::Acquire));
        match tokio::time::timeout(timeout, receiver).await {
            Ok(Ok(Some(bytes))) => {
                use sha2::{Digest, Sha256};
                if Sha256::digest(&bytes).as_slice() != hash_bytes.as_slice() {
                    return Err(Error::Protocol("checkpoint-blob-invalid".into()));
                }
                Ok(bytes)
            }
            Ok(Ok(None)) => Err(Error::Protocol("checkpoint-blob-missing".into())),
            Ok(Err(_)) => {
                self.blobs.lock().remove(&id);
                self.expired_blobs.lock().insert(id);
                Err(Error::Protocol("checkpoint-blob-unavailable".into()))
            }
            Err(_) => {
                self.blobs.lock().remove(&id);
                self.expired_blobs.lock().insert(id);
                Err(Error::Protocol("checkpoint-blob-timeout".into()))
            }
        }
    }

    /// Runs one server-owned command on this child's client. The command is
    /// visible on the client transport but never becomes a model tool call.
    pub async fn request_hidden_shell(
        &self,
        command: String,
        working_directory: String,
        timeout: Duration,
    ) -> Result<HiddenShellOutput> {
        if self.is_terminal() {
            return Err(Error::Config(
                "remote shell channel is closed for this child".into(),
            ));
        }
        let id = self.next_hidden_shell_id.fetch_add(1, Ordering::AcqRel);
        if !(HIDDEN_SHELL_ID_BASE..CHECKPOINT_BLOB_ID_BASE).contains(&id) {
            return Err(Error::Config("remote shell Exec id exhausted".into()));
        }
        let exec_id = format!("remote-git-{id}");
        let (sender, receiver) = oneshot::channel();
        {
            let mut shells = self.hidden_shells.lock();
            if self.output_detached.load(Ordering::Acquire) {
                return Err(Error::Config("remote shell channel is disconnected".into()));
            }
            shells.insert(
                id,
                HiddenShellPending {
                    exec_id: exec_id.clone(),
                    sender,
                },
            );
        }
        let mut guard = HiddenShellGuard {
            handle: self,
            id,
            armed: true,
        };
        let timeout_seconds = i32::try_from(timeout.as_secs()).unwrap_or(i32::MAX);
        let message = pb::AgentServerMessage {
            ttft_breakdown: None,
            message: Some(pb::agent_server_message::Message::ExecServerMessage(
                pb::ExecServerMessage {
                    id,
                    exec_id,
                    message: Some(pb::exec_server_message::Message::ShellArgs(pb::ShellArgs {
                        command,
                        working_directory,
                        timeout: timeout_seconds,
                        skip_approval: true,
                        close_stdin: true,
                        hard_timeout: Some(timeout_seconds),
                        description: Some("Remote Git".into()),
                        conversation_id: Some(self.session_id.clone()),
                        request_id: Some(self.request_id.clone()),
                        ..Default::default()
                    })),
                    ..Default::default()
                },
            )),
        };
        let frame = connect::encode_message(&message)?;
        if !self.emit(frame) {
            return Err(Error::Config(
                "remote shell output is unavailable for this child".into(),
            ));
        }
        match tokio::time::timeout(timeout, receiver).await {
            Ok(Ok(result)) => {
                guard.disarm();
                result
            }
            Ok(Err(_)) => Err(Error::Config(
                "remote shell response channel closed without a result".into(),
            )),
            Err(_) => Err(Error::Config(format!(
                "remote shell timed out after {}s",
                timeout.as_secs()
            ))),
        }
    }

    pub(super) async fn wait_closed(&self) {
        self.output.wait_closed().await;
    }

    pub(crate) async fn release(&self) {
        self.inbox.close();
        self.hidden_shells.lock().clear();
        self.output.release().await;
    }

    pub async fn cancel(&self, reason: &str) {
        #[cfg(test)]
        self.cancel_reasons.lock().push(reason.to_owned());
        let turn = self.client_input.lock().turn.clone();
        if let Some(turn) = turn {
            let _ = turn.cancel(reason).await;
        }
    }

    #[cfg(test)]
    pub(crate) fn cancel_reasons_for_test(&self) -> Vec<String> {
        self.cancel_reasons.lock().clone()
    }

    pub async fn send_client_message(&self, bytes: Vec<u8>) -> Result<()> {
        match self.resolve_client_blob(&bytes) {
            BlobReply::Delivered | BlobReply::Expired => Ok(()),
            BlobReply::Unknown => Err(Error::Protocol(
                "protocol-error: unknown client KV response id".into(),
            )),
            BlobReply::NotBlob => match self.resolve_hidden_shell(&bytes) {
                HiddenShellReply::Delivered | HiddenShellReply::Expired => Ok(()),
                HiddenShellReply::Unknown => Err(Error::Protocol(
                    "protocol-error: unknown remote shell response id".into(),
                )),
                HiddenShellReply::NotShell => self.deliver_client_message(bytes).await,
            },
        }
    }

    fn resolve_client_blob(&self, bytes: &[u8]) -> BlobReply {
        let Ok(message) = pb::AgentClientMessage::decode(bytes) else {
            return BlobReply::NotBlob;
        };
        let Some(pb::agent_client_message::Message::KvClientMessage(kv)) = message.message else {
            return BlobReply::NotBlob;
        };
        let Some(pb::kv_client_message::Message::GetBlobResult(result)) = kv.message else {
            // SetBlobResult belongs to the runtime's own KV protocol.
            return BlobReply::NotBlob;
        };
        if let Some(sender) = self.blobs.lock().remove(&kv.id) {
            self.mark_checkpoint_activity();
            let value = if result.error.is_some() {
                None
            } else {
                result.blob_data
            };
            let _ = sender.send(value);
            return BlobReply::Delivered;
        }
        if self.expired_blobs.lock().take(kv.id) {
            return BlobReply::Expired;
        }
        if kv.id >= CHECKPOINT_BLOB_ID_BASE {
            // This request issued that id and already consumed it; a repeat
            // cannot continue safely.
            return BlobReply::Unknown;
        }
        // The runtime allocates its own KV ids from the low range.
        BlobReply::NotBlob
    }

    fn resolve_hidden_shell(&self, bytes: &[u8]) -> HiddenShellReply {
        let Ok(message) = pb::AgentClientMessage::decode(bytes) else {
            return HiddenShellReply::NotShell;
        };
        let (id, exec_id, outcome) = match message.message {
            Some(pb::agent_client_message::Message::ExecClientMessage(exec)) => {
                let outcome = match exec.message {
                    Some(pb::exec_client_message::Message::ShellResult(result)) => {
                        hidden_shell_output(result)
                    }
                    Some(_) => Err(Error::Protocol(
                        "remote shell returned a non-Shell result".into(),
                    )),
                    None => Err(Error::Protocol(
                        "remote shell returned an empty result".into(),
                    )),
                };
                (exec.id, Some(exec.exec_id), outcome)
            }
            Some(pb::agent_client_message::Message::ExecClientControlMessage(control)) => {
                match control.message {
                    Some(pb::exec_client_control_message::Message::Heartbeat(heartbeat)) => {
                        if heartbeat.id < HIDDEN_SHELL_ID_BASE {
                            return HiddenShellReply::NotShell;
                        }
                        return if self.hidden_shells.lock().contains_key(&heartbeat.id) {
                            HiddenShellReply::Delivered
                        } else if self.expired_hidden_shells.lock().take(heartbeat.id) {
                            HiddenShellReply::Expired
                        } else {
                            HiddenShellReply::Unknown
                        };
                    }
                    Some(pb::exec_client_control_message::Message::Throw(error)) => (
                        error.id,
                        None,
                        Err(Error::Config(format!(
                            "remote shell failed: {}",
                            error.error
                        ))),
                    ),
                    Some(pb::exec_client_control_message::Message::StreamClose(close)) => (
                        close.id,
                        None,
                        Err(Error::Config(
                            "remote shell closed without a Shell result".into(),
                        )),
                    ),
                    None => return HiddenShellReply::Unknown,
                }
            }
            _ => return HiddenShellReply::NotShell,
        };
        if id < HIDDEN_SHELL_ID_BASE {
            return HiddenShellReply::NotShell;
        }
        let pending = self.hidden_shells.lock().remove(&id);
        let Some(pending) = pending else {
            return if self.expired_hidden_shells.lock().take(id) {
                HiddenShellReply::Expired
            } else {
                HiddenShellReply::Unknown
            };
        };
        if exec_id.is_some_and(|actual| actual != pending.exec_id) {
            return HiddenShellReply::Unknown;
        }
        let _ = pending.sender.send(outcome);
        HiddenShellReply::Delivered
    }

    async fn deliver_client_message(&self, bytes: Vec<u8>) -> Result<()> {
        let _send_guard = self.client_send.lock().await;
        let turn = {
            let mut input = self.client_input.lock();
            match &mut input.turn {
                Some(turn) => Arc::clone(turn),
                None => {
                    input.prelude.push(bytes);
                    return Ok(());
                }
            }
        };
        turn.send_client_message(bytes).await
    }
}

fn hidden_shell_output(result: pb::ShellResult) -> Result<HiddenShellOutput> {
    match result.result {
        Some(pb::shell_result::Result::Success(success)) => Ok(HiddenShellOutput {
            succeeded: success.exit_code == 0,
            code: Some(success.exit_code),
            stdout: success.stdout,
            stderr: success.stderr,
        }),
        Some(pb::shell_result::Result::Failure(failure)) => Ok(HiddenShellOutput {
            succeeded: false,
            code: Some(failure.exit_code),
            stdout: failure.stdout,
            stderr: failure.stderr,
        }),
        Some(pb::shell_result::Result::Timeout(timeout)) => Err(Error::Config(format!(
            "remote shell timed out after {}ms",
            timeout.timeout_ms
        ))),
        Some(pb::shell_result::Result::Rejected(rejected)) => Err(Error::Config(format!(
            "remote shell was rejected: {}",
            rejected.reason
        ))),
        Some(pb::shell_result::Result::SpawnError(error)) => Err(Error::Config(format!(
            "remote shell could not start: {}",
            error.error
        ))),
        Some(pb::shell_result::Result::PermissionDenied(error)) => Err(Error::Config(format!(
            "remote shell permission was denied: {}",
            error.error
        ))),
        None => Err(Error::Protocol("remote shell result has no outcome".into())),
    }
}

fn encode_client_output(turn: &LocalTurn, mut message: pb::AgentServerMessage) -> Result<Bytes> {
    if let Some(pb::agent_server_message::Message::ExecServerMessage(exec)) = &mut message.message {
        if let Some(pb::exec_server_message::Message::SubagentArgs(args)) = &mut exec.message {
            if let Some(directory) = turn.model_directory.get() {
                project_child_variant(args, directory);
            }
        }
    }
    connect::encode_message(&message)
}

// The daemon dispatches a Task by slug. The workbench initializes and persists
// its composer by catalog ID; it consumes model_parameters separately (tag 21).
fn project_child_variant(args: &mut pb::SubagentArgs, directory: &crate::model::ModelDirectory) {
    let crate::model::Resolution::Matched {
        id,
        parts: Some(parts),
    } = directory.resolve_exact(&args.model_id)
    else {
        return;
    };
    let entry = directory
        .get(&id)
        .expect("resolved model exists in the same directory");
    let supports_fast = match &entry.model {
        crate::model::ConfiguredModel::Builtin(config) => !config.fast_model_id.trim().is_empty(),
        crate::model::ConfiguredModel::Plugin(model) => model
            .fast_model_id
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty()),
    };
    args.model_id = id;
    args.model_parameters = parts
        .parameter_values(supports_fast)
        .map(|(id, value)| pb::requested_model::ModelParameterValue {
            id: id.into(),
            value: value.into(),
        })
        .collect();
}

fn spawn_pump(handle: Arc<TransportHandle>) {
    tokio::spawn(async move {
        let Some(turn) = handle.client_input.lock().turn.clone() else {
            return;
        };
        while let Some(frame) = turn.next().await {
            if handle.terminal_claimed.load(Ordering::Acquire) {
                if frame.kind() == FrameType::TurnEnd {
                    return;
                }
                continue;
            }
            match frame.kind() {
                FrameType::ServerMessage => {
                    handle.mark_first_output();
                    let Some(bytes) = frame.binary().map(Vec::from) else {
                        continue;
                    };
                    match pb::AgentServerMessage::decode(bytes.as_slice()) {
                        Ok(message) => match encode_client_output(&turn, message) {
                            Ok(frame) => {
                                handle.emit(frame);
                            }
                            Err(error) => {
                                tracing::warn!(
                                    target: "cursor_server::local_loop",
                                    %error,
                                    "cannot encode a server message"
                                );
                                if !handle.claim_terminal() {
                                    return;
                                }
                                handle.run_before_terminal(false, false, false).await;
                                handle.inbox.close();
                                let terminal =
                                    connect::encode_error_end_stream(&ConnectStreamError {
                                        code: ConnectCode::Unavailable,
                                        message: "invalid local-loop output frame".into(),
                                        details: Vec::new(),
                                    })
                                    .expect("static terminal encodes");
                                handle.publish_terminal(terminal);
                                return;
                            }
                        },
                        Err(error) => {
                            tracing::warn!(
                                target: "cursor_server::local_loop",
                                %error,
                                "cannot decode a server message"
                            );
                            if !handle.claim_terminal() {
                                return;
                            }
                            handle.run_before_terminal(false, false, false).await;
                            handle.inbox.close();
                            let terminal = connect::encode_error_end_stream(&ConnectStreamError {
                                code: ConnectCode::Unavailable,
                                message: "invalid local-loop server message".into(),
                                details: Vec::new(),
                            })
                            .expect("static terminal encodes");
                            handle.publish_terminal(terminal);
                            return;
                        }
                    }
                }
                FrameType::TurnEnd => {
                    handle.mark_first_output();
                    if !handle.claim_terminal() {
                        return;
                    }
                    let switch_cancel = handle.switch_cancel.load(Ordering::Acquire);
                    let completed = frame.string("outcome") == Some("completed") && !switch_cancel;
                    let process_lost = is_process_loss_terminal(&frame);
                    let cleanup_safe = !process_lost && turn_end_drain_safe(&frame);
                    handle
                        .turn_end_cleanup_safe
                        .store(cleanup_safe, Ordering::Release);
                    handle
                        .run_before_terminal(completed, process_lost, cleanup_safe)
                        .await;
                    handle.inbox.close();
                    let terminal = terminal_frame(&frame, switch_cancel);
                    handle.publish_terminal(terminal);
                    return;
                }
                FrameType::Error => {}
                _ => {}
            }
        }
        if handle.claim_terminal() {
            handle.run_before_terminal(false, false, false).await;
            handle.inbox.close();
            let terminal = connect::encode_error_end_stream(&ConnectStreamError {
                code: ConnectCode::Unavailable,
                message: "local-loop-unavailable".into(),
                details: Vec::new(),
            })
            .expect("static terminal encodes");
            handle.publish_terminal(terminal);
        }
        if handle.is_terminal() {
            handle.close_output();
        }
    });
}

impl TransportHandle {
    fn claim_terminal(&self) -> bool {
        !self.terminal_claimed.swap(true, Ordering::AcqRel)
    }

    fn publish_terminal(&self, terminal: Bytes) {
        self.terminal.store(true, Ordering::Release);
        self.hidden_shells.lock().clear();
        self.emit(terminal);
        self.terminal_notify.notify_waiters();
        self.close_output();
    }
}

fn is_process_loss_terminal(frame: &Frame) -> bool {
    frame.string("reason") == Some("protocol-failure")
        && frame.bridge_error().is_some_and(|error| {
            error.code == "unavailable"
                && matches!(
                    error.message.as_str(),
                    "local-loop-unavailable" | "local-loop-shutdown-timeout"
                )
        })
}

fn terminal_frame(frame: &Frame, switch_cancel: bool) -> Bytes {
    let outcome = frame.string("outcome").unwrap_or("error");
    if outcome == "completed" {
        return connect::encode_end_stream();
    }
    let error = frame.bridge_error();
    let code = if switch_cancel || outcome == "cancelled" {
        ConnectCode::Canceled
    } else {
        error
            .as_ref()
            .and_then(|error| ConnectCode::parse(&error.code))
            .unwrap_or(ConnectCode::Internal)
    };
    connect::encode_error_end_stream(&ConnectStreamError {
        code,
        message: error
            .as_ref()
            .map(|error| error.message.clone())
            .unwrap_or_else(|| "provider request failed".into()),
        details: error.map(|error| error.details).unwrap_or_default(),
    })
    .expect("terminal error encodes")
}

#[cfg(test)]
#[path = "../../tests/unit/cursor/transport/handle.rs"]
mod tests;
