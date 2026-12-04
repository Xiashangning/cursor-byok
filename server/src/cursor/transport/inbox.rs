//! Bounded, per-request ordered Local input.
//!
//! Only Local frames pass through this inbox. A gap fails the affected request
//! after 30 seconds; duplicates with identical bytes are dropped, and a
//! conflicting duplicate is a protocol failure.

use std::{collections::BTreeMap, future::Future, sync::Arc, time::Duration};

use tokio::{sync::Notify, time::Instant};

use crate::{Error, Result};

pub const MAX_INBOX_FRAMES: usize = 64;
pub const MAX_INBOX_BYTES: usize = 96 * 1024 * 1024;
pub const GAP_TIMEOUT: Duration = Duration::from_secs(30);
pub const MAX_PROCESS_INBOX_FRAMES: usize = 256;
pub const MAX_PROCESS_INBOX_BYTES: usize = 256 * 1024 * 1024;

#[derive(Default)]
struct BudgetState {
    frames: usize,
    bytes: usize,
}

pub(crate) struct ProcessInboxBudget {
    state: parking_lot::Mutex<BudgetState>,
    max_frames: usize,
    max_bytes: usize,
}

impl ProcessInboxBudget {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            state: parking_lot::Mutex::new(BudgetState::default()),
            max_frames: MAX_PROCESS_INBOX_FRAMES,
            max_bytes: MAX_PROCESS_INBOX_BYTES,
        })
    }

    #[cfg(test)]
    fn with_limits(max_frames: usize, max_bytes: usize) -> Arc<Self> {
        Arc::new(Self {
            state: parking_lot::Mutex::new(BudgetState::default()),
            max_frames,
            max_bytes,
        })
    }

    fn insert(&self, bytes: usize) -> bool {
        let mut state = self.state.lock();
        if state.frames >= self.max_frames || state.bytes.saturating_add(bytes) > self.max_bytes {
            return false;
        }
        state.frames += 1;
        state.bytes += bytes;
        true
    }

    fn remove(&self, bytes: usize) {
        let mut state = self.state.lock();
        state.frames = state
            .frames
            .checked_sub(1)
            .expect("process inbox frame budget must not be released twice");
        state.bytes = state
            .bytes
            .checked_sub(bytes)
            .expect("process inbox byte budget must not be released twice");
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Insert {
    Ready,
    Buffered,
    Duplicate,
}

#[derive(Default)]
struct State {
    next_seqno: i64,
    delivered_through: i64,
    ready: Vec<Frame>,
    pending: BTreeMap<i64, Frame>,
    closed: bool,
}

struct Frame {
    seqno: i64,
    bytes: Vec<u8>,
    reservation: FrameReservation,
}

/// One accepted frame owns its request and process reservations until the
/// frame is sent, closed while queued, or its in-flight delivery is cancelled.
struct FrameReservation {
    request: Arc<parking_lot::Mutex<BudgetState>>,
    process: Option<Arc<ProcessInboxBudget>>,
    bytes: usize,
}

impl Drop for FrameReservation {
    fn drop(&mut self) {
        if let Some(process) = &self.process {
            process.remove(self.bytes);
        }
        let mut request = self.request.lock();
        request.frames = request
            .frames
            .checked_sub(1)
            .expect("request inbox frame budget must not be released twice");
        request.bytes = request
            .bytes
            .checked_sub(self.bytes)
            .expect("request inbox byte budget must not be released twice");
    }
}

pub struct OrderedInbox {
    state: parking_lot::Mutex<State>,
    budget: Arc<parking_lot::Mutex<BudgetState>>,
    notify: Arc<Notify>,
    delivery: tokio::sync::Mutex<()>,
    process: Option<Arc<ProcessInboxBudget>>,
    max_frames: usize,
    max_bytes: usize,
}

impl OrderedInbox {
    fn new(process: Option<Arc<ProcessInboxBudget>>) -> Self {
        Self {
            state: parking_lot::Mutex::new(State::default()),
            budget: Arc::new(parking_lot::Mutex::new(BudgetState::default())),
            notify: Arc::new(Notify::new()),
            delivery: tokio::sync::Mutex::new(()),
            process,
            max_frames: MAX_INBOX_FRAMES,
            max_bytes: MAX_INBOX_BYTES,
        }
    }

    #[cfg(test)]
    fn with_limits(
        max_frames: usize,
        max_bytes: usize,
        process: Option<Arc<ProcessInboxBudget>>,
    ) -> Self {
        Self {
            max_frames,
            max_bytes,
            ..Self::new(process)
        }
    }
}

impl Default for OrderedInbox {
    fn default() -> Self {
        Self::new(None)
    }
}

impl OrderedInbox {
    pub(crate) fn with_process_budget(process: Arc<ProcessInboxBudget>) -> Self {
        Self::new(Some(process))
    }

    pub fn insert(&self, seqno: i64, bytes: Vec<u8>) -> Result<Insert> {
        if seqno < 0 {
            return Err(Error::Protocol("append seqno must be nonnegative".into()));
        }
        let mut state = self.state.lock();
        if seqno < state.next_seqno {
            return Ok(Insert::Duplicate);
        }
        if state.closed {
            return Err(Error::Protocol("stale-request".into()));
        }
        if let Some(existing) = state.pending.get(&seqno) {
            return if existing.bytes == bytes {
                Ok(Insert::Duplicate)
            } else {
                Err(Error::Protocol(
                    "duplicate append seqno carries different bytes".into(),
                ))
            };
        }

        // Admission covers every accepted frame until actual delivery or close,
        // including contiguous ready frames and frames currently inside send.
        let bytes_len = bytes.len();
        let mut budget = self.budget.lock();
        let over_capacity = budget.frames >= self.max_frames
            || budget.bytes.saturating_add(bytes_len) > self.max_bytes;
        let admitted = !over_capacity
            && self
                .process
                .as_ref()
                .is_none_or(|process| process.insert(bytes_len));
        if over_capacity || !admitted {
            drop(budget);
            drop(state);
            self.close();
            return Err(Error::Protocol("local-inbox-overflow".into()));
        }
        budget.frames += 1;
        budget.bytes += bytes_len;
        drop(budget);
        let frame = Frame {
            seqno,
            bytes,
            reservation: FrameReservation {
                request: Arc::clone(&self.budget),
                process: self.process.clone(),
                bytes: bytes_len,
            },
        };

        let insert = if seqno == state.next_seqno {
            state.next_seqno += 1;
            state.ready.push(frame);
            Insert::Ready
        } else {
            state.pending.insert(seqno, frame);
            Insert::Buffered
        };
        while !state.closed {
            let next_seqno = state.next_seqno;
            let Some(next) = state.pending.remove(&next_seqno) else {
                break;
            };
            state.next_seqno += 1;
            state.ready.push(next);
        }
        let notify = insert == Insert::Ready || !state.ready.is_empty();
        drop(state);
        if notify {
            self.notify.notify_waiters();
        }
        Ok(insert)
    }

    /// Marks a first frame consumed outside the inbox (the seqno=0 RunRequest)
    /// so later frames are contiguous and its retries are idempotent.
    pub fn mark_initial(&self, seqno: i64) {
        let mut state = self.state.lock();
        if seqno >= state.next_seqno {
            state.next_seqno = seqno + 1;
            state.delivered_through = seqno + 1;
        }
    }

    pub fn was_accepted(&self, seqno: i64) -> bool {
        let state = self.state.lock();
        seqno < state.next_seqno || state.pending.contains_key(&seqno)
    }

    fn is_delivered(&self, seqno: i64) -> bool {
        self.state.lock().delivered_through > seqno
    }

    fn drain(&self) -> Vec<Frame> {
        let mut state = self.state.lock();
        std::mem::take(&mut state.ready)
    }

    fn mark_delivered(&self, seqno: i64) {
        let mut state = self.state.lock();
        state.delivered_through = state.delivered_through.max(seqno + 1);
        drop(state);
        self.notify.notify_waiters();
    }

    /// Serializes the complete drain/send/acknowledgement critical section per
    /// request. A later append can wait for an earlier gap without holding the
    /// delivery lock, so the missing earlier append can always make progress.
    pub async fn deliver<F, Fut>(&self, seqno: i64, bytes: Vec<u8>, mut send: F) -> Result<()>
    where
        F: FnMut(Vec<u8>) -> Fut,
        Fut: Future<Output = Result<()>>,
    {
        if self.insert(seqno, bytes)? == Insert::Duplicate {
            return Ok(());
        }
        let deadline = Instant::now() + GAP_TIMEOUT;
        loop {
            if self.is_delivered(seqno) {
                return Ok(());
            }
            let delivery = self.delivery.lock().await;
            let frames = self.drain();
            if frames.is_empty() {
                if self.is_delivered(seqno) {
                    return Ok(());
                }
                drop(delivery);
                self.wait_progress(seqno, deadline).await?;
                continue;
            }
            for frame in frames {
                let Frame {
                    seqno,
                    bytes,
                    reservation,
                } = frame;
                let result = send(bytes).await;
                drop(reservation);
                if let Err(error) = result {
                    self.close();
                    return Err(error);
                }
                self.mark_delivered(seqno);
            }
        }
    }

    /// Waits for actual sends or new insertions, not merely the inserted seqno
    /// high-water mark. The timeout breaks a gap that no append can fill.
    async fn wait_progress(&self, seqno: i64, deadline: Instant) -> Result<()> {
        loop {
            let notified = self.notify.notified();
            {
                let state = self.state.lock();
                if state.closed {
                    return Err(Error::Protocol("stale-request".into()));
                }
                if state.delivered_through > seqno || !state.ready.is_empty() {
                    return Ok(());
                }
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                self.close();
                return Err(Error::Protocol("local-inbox-gap-timeout".into()));
            }
            tokio::select! {
                _ = notified => return Ok(()),
                _ = tokio::time::sleep(remaining) => {}
            }
        }
    }

    pub fn close(&self) {
        let (ready, pending) = {
            let mut state = self.state.lock();
            if state.closed {
                return;
            }
            state.closed = true;
            (
                std::mem::take(&mut state.ready),
                std::mem::take(&mut state.pending),
            )
        };
        drop(ready);
        drop(pending);
        self.notify.notify_waiters();
    }

    pub fn is_closed(&self) -> bool {
        self.state.lock().closed
    }
}

#[cfg(test)]
#[path = "../../tests/unit/cursor/transport/inbox.rs"]
mod tests;
