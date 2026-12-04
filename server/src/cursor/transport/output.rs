//! Buffers, replays, broadcasts, and atomically closes downstream output.

use std::{
    ops::{Deref, DerefMut},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

use bytes::Bytes;
use tokio::sync::{mpsc, Mutex, Notify, OwnedMutexGuard};
use tokio_util::sync::CancellationToken;

use crate::{Error, Result};

const MAX_REPLAY_BYTES: usize = 64 * 1024 * 1024;
const MAX_REPLAY_FRAMES: usize = 512;
const SUBSCRIBER_CAPACITY: usize = 1024;
pub(super) const POLL_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(600);

pub struct OutputHub {
    state: Arc<parking_lot::Mutex<OutputState>>,
    closed: AtomicBool,
    closed_notify: Notify,
    poll: Arc<Mutex<PollReceiver>>,
    poll_started: Arc<AtomicBool>,
    poll_finished: Arc<parking_lot::Mutex<CancellationToken>>,
    last_poll: Arc<parking_lot::Mutex<Option<tokio::time::Instant>>>,
}

impl Default for OutputHub {
    fn default() -> Self {
        Self {
            state: Arc::new(parking_lot::Mutex::new(OutputState::new())),
            closed: AtomicBool::new(false),
            closed_notify: Notify::new(),
            poll: Arc::new(Mutex::new(PollReceiver::default())),
            poll_started: Arc::new(AtomicBool::new(false)),
            poll_finished: Arc::new(parking_lot::Mutex::new(CancellationToken::new())),
            last_poll: Arc::new(parking_lot::Mutex::new(None)),
        }
    }
}

/// One output consumer survives normal HTTP poll slices. This is a delivery
/// cursor, not another run lifecycle or a second replay history.
#[derive(Default)]
pub struct PollReceiver {
    pub receiver: Option<OutputReceiver>,
    pub next_seqno: i64,
    pub finished: bool,
    /// Exact terminal wire response, including error details, for HTTP retries.
    pub terminal: Option<Bytes>,
}

impl PollReceiver {
    pub fn finish(&mut self) {
        self.receiver.take();
        self.finished = true;
    }
}

struct OutputSubscriber {
    sender: mpsc::Sender<Bytes>,
    overflowed: Arc<AtomicBool>,
}

pub struct OutputReceiver {
    receiver: mpsc::Receiver<Bytes>,
    overflowed: Arc<AtomicBool>,
}

impl OutputReceiver {
    pub fn overflowed(&self) -> bool {
        self.overflowed.load(Ordering::Acquire)
    }
}

impl Deref for OutputReceiver {
    type Target = mpsc::Receiver<Bytes>;

    fn deref(&self) -> &Self::Target {
        &self.receiver
    }
}

impl DerefMut for OutputReceiver {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.receiver
    }
}

#[derive(Default)]
struct OutputState {
    terminal: Option<Bytes>,
    history: Vec<Bytes>,
    /// Data frames indexed for RunPoll continuation. Frames share the buffers
    /// in `history`, so this adds handles, not retained bytes.
    data_history: Vec<Bytes>,
    history_bytes: usize,
    replayable: bool,
    subscribers: Vec<OutputSubscriber>,
    closed: bool,
}

impl OutputState {
    fn new() -> Self {
        Self {
            replayable: true,
            ..Self::default()
        }
    }
}

pub(super) struct EmitStatus {
    pub accepted: bool,
}

impl OutputHub {
    pub(super) fn terminal(&self) -> Option<Bytes> {
        self.state.lock().terminal.clone()
    }

    pub(super) async fn wait_closed(&self) {
        loop {
            let notified = self.closed_notify.notified();
            if self.closed.load(Ordering::Acquire) {
                return;
            }
            notified.await;
        }
    }

    pub fn emit(&self, frame: Bytes) -> bool {
        self.emit_status(frame).accepted
    }

    pub(super) fn emit_status(&self, frame: Bytes) -> EmitStatus {
        let mut state = self.state.lock();
        if self.closed.load(Ordering::Acquire) || state.closed {
            return EmitStatus { accepted: false };
        }
        if crate::cursor::protocol::connect::is_end_stream(&frame) {
            state.terminal = Some(frame.clone());
        }
        if state.replayable && !frame.is_empty() {
            let next_bytes = state.history_bytes.saturating_add(frame.len());
            if next_bytes <= MAX_REPLAY_BYTES
                && state.history.len() < MAX_REPLAY_FRAMES
                && state.data_history.len() < MAX_REPLAY_FRAMES
            {
                state.history_bytes = next_bytes;
                state.history.push(frame.clone());
                if !crate::cursor::protocol::connect::is_end_stream(&frame) {
                    state.data_history.push(frame.clone());
                }
            } else {
                // Active streams continue, but a later subscriber cannot start
                // in the middle and mistake that suffix for a complete replay.
                state.history.clear();
                state.data_history.clear();
                state.history_bytes = 0;
                state.replayable = false;
            }
        }
        state.subscribers.retain(|subscriber| {
            if frame.is_empty() || subscriber.sender.try_send(frame.clone()).is_ok() {
                return true;
            }
            subscriber.overflowed.store(true, Ordering::Release);
            false
        });
        EmitStatus { accepted: true }
    }

    /// Returns complete retained output followed by live frames. An overflowed
    /// history fails explicitly instead of looking like a normally empty run.
    pub fn subscribe(&self) -> Option<OutputReceiver> {
        self.subscribe_from(0)
    }

    fn subscribe_from(&self, skip: i64) -> Option<OutputReceiver> {
        let (sender, receiver) = mpsc::channel(SUBSCRIBER_CAPACITY);
        let overflowed = Arc::new(AtomicBool::new(false));
        let mut state = self.state.lock();
        if !state.replayable {
            return None;
        }
        if skip == 0 {
            for frame in &state.history {
                sender.try_send(frame.clone()).ok()?;
            }
        } else {
            let start = usize::try_from(skip).ok()?;
            for frame in state.data_history.get(start..)? {
                sender.try_send(frame.clone()).ok()?;
            }
            if let Some(terminal) = &state.terminal {
                sender.try_send(terminal.clone()).ok()?;
            }
        }
        if !state.closed {
            state.subscribers.push(OutputSubscriber {
                sender,
                overflowed: overflowed.clone(),
            });
        }
        Some(OutputReceiver {
            receiver,
            overflowed,
        })
    }

    /// A concurrent poll cannot safely consume the same unacknowledged output.
    pub(super) fn subscribe_poll(
        &self,
        start_request: bool,
    ) -> Result<(OwnedMutexGuard<PollReceiver>, bool)> {
        let mut poll = self.poll.clone().try_lock_owned().map_err(|_| {
            Error::Protocol("another RunPoll request is still consuming this run".into())
        })?;
        let mut first = !self.poll_started.swap(true, Ordering::AcqRel);
        if start_request {
            let mut finished = self.poll_finished.lock();
            finished.cancel();
            *finished = CancellationToken::new();
            first = true;
            poll.next_seqno = 0;
            poll.receiver = None;
            poll.finished = false;
            poll.terminal = None;
        }
        if poll.receiver.is_none() && !poll.finished {
            poll.receiver = self.subscribe_from(poll.next_seqno);
        }
        *self.last_poll.lock() = Some(tokio::time::Instant::now());
        Ok((poll, first))
    }

    /// A single watchdog bounds abandoned gaps between HTTP slices. It owns no
    /// run state; expiration releases this consumer and uses OutputDetached.
    pub(super) async fn expire_idle_poll(&self, timeout: std::time::Duration) -> bool {
        let finished = self.poll_finished.lock().clone();
        let mut delay = timeout;
        loop {
            tokio::select! {
                _ = finished.cancelled() => return false,
                _ = tokio::time::sleep(delay) => {}
            }
            let deadline = self
                .last_poll
                .lock()
                .expect("poll watchdog starts after subscription")
                + timeout;
            let now = tokio::time::Instant::now();
            if deadline > now {
                delay = deadline - now;
                continue;
            }
            let mut poll = tokio::select! {
                biased;
                _ = finished.cancelled() => return false,
                poll = self.poll.lock() => poll,
            };
            if poll.finished || finished.is_cancelled() {
                return false;
            }
            let deadline = self
                .last_poll
                .lock()
                .expect("poll watchdog starts after subscription")
                + timeout;
            let now = tokio::time::Instant::now();
            if deadline <= now {
                poll.finish();
                self.finish_poll();
                return true;
            }
            delay = deadline - now;
        }
    }

    pub fn finish_poll(&self) {
        self.poll_finished.lock().cancel();
    }

    pub fn has_subscribers(&self) -> bool {
        self.state
            .lock()
            .subscribers
            .iter()
            .any(|subscriber| !subscriber.sender.is_closed())
    }

    /// Closes output idempotently while retaining replay for the registry's
    /// bounded terminal-retention interval.
    pub fn close(&self) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        let mut state = self.state.lock();
        state.closed = true;
        state.subscribers.clear();
        drop(state);
        self.closed_notify.notify_waiters();
    }

    /// Releases retained bytes after the registry removes the request route.
    pub(super) async fn release(&self) {
        self.close();
        {
            let mut state = self.state.lock();
            state.history.clear();
            state.data_history.clear();
            state.history_bytes = 0;
            state.terminal = None;
        }
        self.poll.lock().await.finish();
    }
}

#[cfg(test)]
#[path = "../../tests/unit/cursor/transport/output.rs"]
mod tests;
