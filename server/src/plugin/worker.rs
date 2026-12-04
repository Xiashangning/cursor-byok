//! Runs one long-lived, sandboxed Deno process per active plugin.
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    io,
    path::PathBuf,
    process::Stdio,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex as StdMutex, OnceLock,
    },
    time::{Duration, Instant},
};

use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin},
    sync::{mpsc, Mutex},
};
use tokio_util::sync::CancellationToken;

use super::{
    catalog::PluginEntry,
    definition::{file_url, read_paths, PluginDefinitionLoader},
    protocol::{HostMessage, WorkerMessage},
};
use crate::{provider::CallRecorder, store::Store, Error, Result};

const INVOCATION_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const STDIN_WRITE_TIMEOUT: Duration = Duration::from_secs(2);
const PROCESS_STOP_TIMEOUT: Duration = Duration::from_secs(2);
const PROCESS_REAP_POLL: Duration = Duration::from_millis(10);
const MAX_WORKER_FRAME_BYTES: usize = 64 * 1024 * 1024;
const MAX_STDERR_LINE_BYTES: usize = 1024 * 1024;
const MAX_HOST_CALLS: usize = 64;
const MAX_NETWORK_RESPONSE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_STREAM_BYTES: u64 = 256 * 1024 * 1024;

// POSIX `kill` and the deferred reaper loop live in `child_reaper`, shared
// by the plugin worker lifecycle.

/// 一次流式调用的输出:零或多个事件,然后恰好一个最终结果。
#[derive(Debug)]
pub enum WorkerStreamItem {
    Event(serde_json::Value),
    Result(Result<serde_json::Value>),
}

pub(crate) type Invocations = Arc<Mutex<HashMap<String, Arc<InvocationState>>>>;
type StreamLines = Arc<Mutex<mpsc::Receiver<Result<String>>>>;

#[derive(Clone)]
pub struct PluginWorker {
    pub(crate) inner: Arc<PluginWorkerInner>,
}

pub(crate) struct PluginWorkerInner {
    plugin_id: String,
    executable: PathBuf,
    directory: PathBuf,
    entry: PathBuf,
    loader: PluginDefinitionLoader,
    system_permissions: Vec<String>,
    pub(crate) host: HostContext,
    stopped: AtomicBool,
    process: Mutex<Option<WorkerProcess>>,
    /// Test-only cancellation point inside `stop`, after the process is taken
    /// and before settlement. Production builds have no gate.
    #[cfg(test)]
    stop_gate: StdMutex<Option<StopGate>>,
    /// Test-only one-shot stop failure, after the process was still stopped.
    #[cfg(test)]
    fail_next_stop: AtomicBool,
}

#[cfg(test)]
#[derive(Clone)]
pub(crate) struct StopGate {
    pub(crate) entered: Arc<tokio::sync::Notify>,
    pub(crate) release: Arc<tokio::sync::Notify>,
}

struct WorkerProcess {
    child: Child,
    stdin: Arc<Mutex<ChildStdin>>,
    generation: String,
    reader: tokio::task::JoinHandle<()>,
    stderr: tokio::task::JoinHandle<()>,
    /// POSIX process group created by this spawn, if any (`pid == pgid`).
    /// Only `Some` while the leader is unreaped; after `try_wait`/`wait`
    /// reports an exit the id may be reused, so it is cleared before any
    /// further signal.
    group: Option<u32>,
}

impl WorkerProcess {
    /// Poll the leader. A reported exit clears the group identity in the same
    /// step, so no later stop can signal a reaped pid as a process group.
    fn try_wait(&mut self) -> io::Result<Option<std::process::ExitStatus>> {
        let status = self.child.try_wait();
        observe_wait(&mut self.group, status)
    }
}

/// Apply a wait observation to the owned group. Only `Ok(None)` proves the
/// leader is still unreaped; an exit or a wait error cannot prove it, so the
/// group identity is dropped instead of being signalled later.
fn observe_wait<T>(
    group: &mut Option<u32>,
    result: io::Result<Option<T>>,
) -> io::Result<Option<T>> {
    if !matches!(&result, Ok(None)) {
        *group = None;
    }
    result
}

/// Children that exhausted the normal kill/reap deadline. A child is never
/// dropped while it may still be alive: its ownership moves to a dedicated
/// reaper thread, and the process-level owner awaits these handles at exit.
struct DeferredReap {
    pid: Option<u32>,
    /// True only when a normal stop/reap deadline was exceeded. Drop also
    /// defers the child, but that is not reported as a deadline failure.
    exceeded: bool,
    /// Set by the reaper thread when `try_wait` fails; the final owner reports
    /// this as an error instead of claiming a successful reap.
    failed: Arc<AtomicBool>,
    /// Test-only: this batch carries the injected join panic. Scoped to the
    /// batch so parallel tests cannot consume another test's fault.
    #[cfg(test)]
    panic_join: bool,
    thread: std::thread::JoinHandle<()>,
}

#[derive(Default)]
struct ReapFailure {
    /// A deadline was observed even if no pid was available.
    deadline_seen: bool,
    /// Deadline pids deduped within the same shared failure set.
    deadline_pids: BTreeSet<u32>,
    /// A reaper thread panicked, its try_wait failed, or its start failed.
    reaper_failed: bool,
    /// Concrete reaper causes (start failure, wait failure, thread panic),
    /// deduped by message. The boolean alone merged distinct causes.
    reaper_reasons: Vec<String>,
    /// JoinError/spawn failure texts, deduped by message.
    join_errors: Vec<String>,
}

impl ReapFailure {
    fn is_empty(&self) -> bool {
        !self.deadline_seen
            && !self.reaper_failed
            && self.reaper_reasons.is_empty()
            && self.join_errors.is_empty()
    }

    fn record_deadline(&mut self, pids: impl IntoIterator<Item = u32>) {
        self.deadline_seen = true;
        self.deadline_pids.extend(pids);
    }

    fn record_reaper_failure(&mut self, message: String) {
        self.reaper_failed = true;
        if !self.reaper_reasons.contains(&message) {
            self.reaper_reasons.push(message);
        }
    }

    fn record_join_error(&mut self, message: String) {
        if !self.join_errors.contains(&message) {
            self.join_errors.push(message);
        }
    }

    fn into_error(self) -> Option<Error> {
        if self.is_empty() {
            return None;
        }
        if !self.reaper_failed && self.join_errors.is_empty() {
            if self.deadline_pids.is_empty() {
                return Some(Error::Io(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "plugin worker reap deadline exceeded without a pid; the final reaper joined it",
                )));
            }
            return Some(reap_deadline_error(
                &self.deadline_pids.into_iter().collect::<Vec<_>>(),
            ));
        }
        let mut parts = Vec::new();
        if self.reaper_reasons.is_empty() {
            // Every production site records its cause; keep an explicit
            // fallback instead of pretending there was no reaper failure.
            if self.reaper_failed {
                parts
                    .push("plugin worker final reaper failed without a recorded cause".to_string());
            }
        } else {
            parts.extend(self.reaper_reasons);
        }
        if self.deadline_seen {
            if self.deadline_pids.is_empty() {
                parts.push(
                    "plugin worker reap deadline exceeded without a pid; the final reaper joined it"
                        .to_string(),
                );
            } else {
                parts.push(format!(
                    "plugin worker reap deadline exceeded for {:?}; the final reaper joined them",
                    self.deadline_pids.into_iter().collect::<Vec<_>>()
                ));
            }
        }
        parts.extend(self.join_errors);
        Some(Error::Io(io::Error::other(parts.join("; "))))
    }
}

#[derive(Default)]
struct ReapState {
    tasks: Vec<DeferredReap>,
    /// Children whose reaper thread could not be started, or returned a wait
    /// error. `finish_reaps` polls them with a bounded wait, so the
    /// application has an explicit completion point instead of relying on
    /// tokio's opportunistic orphan queue.
    unreaped: Vec<UnreapedChild>,
    /// A finisher is polling `unreaped`; another finisher must wait for it
    /// rather than settling on an empty task list.
    polling: usize,
    /// A finisher has taken tasks and is joining them. A concurrent or
    /// restarted App shutdown must wait for that owner instead of returning
    /// success while the join is still in flight.
    joining: usize,
    /// Unified reclamation result, retained across a cancelled finisher and
    /// consumed by the next settled finisher. Concurrent finishers do not get
    /// separate attribution for their batches.
    failure: ReapFailure,
    /// Test-only one-shot: the next deferral fails as if thread creation
    /// failed. Isolated reaper tests run in their own process, so this cannot
    /// be consumed by an unrelated parallel test.
    #[cfg(test)]
    fail_next_spawn: bool,
}

/// A killed child whose reaper thread could not start. It stays owned until a
/// finisher has actually reaped it; dropping the `Child` would silently move
/// the wait to tokio's orphan queue.
struct UnreapedChild {
    child: Child,
    pid: Option<u32>,
}

fn reaps() -> &'static StdMutex<ReapState> {
    static REAPS: OnceLock<StdMutex<ReapState>> = OnceLock::new();
    REAPS.get_or_init(|| StdMutex::new(ReapState::default()))
}

/// Wakes a final owner that arrived while another owner was still joining
/// reapers. This is the synchronization point for a join already in flight;
/// there is no polling or sleep.
static REAPS_JOINED: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// Test-only synchronization point between consuming the join-failure flag
/// and blocking in `settle_stops`. It makes the concurrent publication window
/// deterministic without sleep or polling.
#[cfg(test)]
static FINISH_REAPS_BEFORE_SETTLE: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// Test-only observation at the instant `joining` is about to decrement.
/// This lets a regression assert that a batch failure was published first,
/// without timing races.
#[cfg(test)]
static JOIN_DECREMENT_SAW_FAILURE: AtomicBool = AtomicBool::new(false);

#[cfg(test)]
static JOIN_DECREMENT_CHECKS: AtomicUsize = AtomicUsize::new(0);

/// Test-only one-shot: the next final reaper observes a wait error instead of
/// entering `Child::try_wait`, so ownership transfer on that path is
/// deterministic without reaping a pid behind tokio's back.
#[cfg(test)]
static FAIL_NEXT_REAPER_WAIT: AtomicBool = AtomicBool::new(false);

/// Test-only snapshot of the failure text at the instant `joining` is about
/// to decrement. It proves the concrete cause was published before an aborted
/// async waiter could lose it.
#[cfg(test)]
static JOIN_DECREMENT_FAILURE: StdMutex<String> = StdMutex::new(String::new());

/// Number of processes taken out of a worker that are not yet reaped or
/// deferred. This is the producer settlement point for `finish_reaps`: a
/// `terminate_generation`/dead-process stop can own a `WorkerProcess` while it
/// is absent from the registry table.
static ACTIVE_STOPS: AtomicUsize = AtomicUsize::new(0);
static STOPS_SETTLED: tokio::sync::Notify = tokio::sync::Notify::const_new();

struct StopSettlement;

impl StopSettlement {
    fn begin() -> Self {
        ACTIVE_STOPS.fetch_add(1, Ordering::AcqRel);
        Self
    }
}

impl Drop for StopSettlement {
    fn drop(&mut self) {
        let previous = ACTIVE_STOPS.fetch_sub(1, Ordering::AcqRel);
        debug_assert!(previous > 0, "plugin stop settlement underflow");
        if previous == 1 {
            STOPS_SETTLED.notify_waiters();
        }
    }
}

/// Wait until every process taken by any stop path has been reaped or handed
/// to `defer_reap`. The decrement happens after the deferral is published.
pub(crate) async fn settle_stops() {
    loop {
        let notified = STOPS_SETTLED.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if ACTIVE_STOPS.load(Ordering::Acquire) == 0 {
            return;
        }
        notified.await;
    }
}

fn defer_reap(mut child: Child, group: Option<u32>, exceeded: bool) -> Option<u32> {
    let pid = child.id();
    let group = group.filter(|_| pid.is_some());
    // Every deferral path already killed the child, but the owned group is
    // only safe to signal here while the leader is unreaped.
    crate::child_reaper::kill_process_group(group);
    let _ = child.start_kill();
    #[cfg(test)]
    {
        let injected = {
            let mut state = reaps().lock().expect("plugin reaper table");
            std::mem::take(&mut state.fail_next_spawn)
        };
        if injected {
            let mut state = reaps().lock().expect("plugin reaper table");
            state.failure.record_reaper_failure(format!(
                "plugin worker final reaper could not be started for pid {pid:?}: injected start failure"
            ));
            state.unreaped.push(UnreapedChild { child, pid });
            drop(state);
            tracing::error!(?pid, "cannot start plugin worker final reaper (injected)");
            return None;
        }
    }
    let failed = Arc::new(AtomicBool::new(false));
    let reaper_failed = failed.clone();
    // The child is handed to the thread only after it actually started. A
    // failed `Builder::spawn` drops its closure, so moving the child into the
    // closure directly would lose the only owner on that path.
    let (child_tx, child_rx) = std::sync::mpsc::channel::<Child>();
    let spawned = std::thread::Builder::new()
        .name("plugin-worker-reaper".into())
        .spawn(move || {
            let Ok(mut child) = child_rx.recv() else {
                return;
            };
            let waited =
                crate::child_reaper::reap_until_exit(&mut child, PROCESS_REAP_POLL, |child| {
                    #[cfg(test)]
                    if FAIL_NEXT_REAPER_WAIT.swap(false, Ordering::AcqRel) {
                        return Err(io::Error::other(
                            "injected plugin worker reaper wait failure",
                        ));
                    }
                    child.try_wait()
                });
            if let Err(error) = waited {
                reaper_failed.store(true, Ordering::Release);
                tracing::error!(?error, ?pid, "plugin worker final reap failed");
                // A failed wait cannot prove the leader is gone. Keep the only
                // owner in the application's bounded poll instead of dropping
                // it to tokio's orphan queue.
                reaps()
                    .lock()
                    .expect("plugin reaper table")
                    .unreaped
                    .push(UnreapedChild { child, pid });
            }
        });
    match spawned {
        Ok(thread) => match child_tx.send(child) {
            Ok(()) => {
                reaps()
                    .lock()
                    .expect("plugin reaper table")
                    .tasks
                    .push(DeferredReap {
                        pid,
                        exceeded,
                        failed,
                        #[cfg(test)]
                        panic_join: false,
                        thread,
                    });
                pid
            }
            Err(error) => {
                // The reaper exited before receiving the child. Keep the child
                // under the application reaper instead of dropping it.
                let child = error.0;
                let mut state = reaps().lock().expect("plugin reaper table");
                state.failure.record_reaper_failure(format!(
                    "plugin worker final reaper could not be started for pid {pid:?}: the thread exited before receiving the child"
                ));
                state.unreaped.push(UnreapedChild { child, pid });
                drop(state);
                None
            }
        },
        Err(error) => {
            // Thread creation failure is not a reap. The child stays owned by
            // the application reaper, which polls it with a bounded wait.
            let mut state = reaps().lock().expect("plugin reaper table");
            state.failure.record_reaper_failure(format!(
                "plugin worker final reaper could not be started for pid {pid:?}: {error}"
            ));
            state.unreaped.push(UnreapedChild { child, pid });
            drop(state);
            tracing::error!(?error, ?pid, "cannot start plugin worker final reaper");
            None
        }
    }
}

fn reap_deadline_error(pids: &[u32]) -> Error {
    Error::Io(io::Error::new(
        io::ErrorKind::TimedOut,
        format!("plugin worker reap deadline exceeded for {pids:?}; the final reaper joined them"),
    ))
}

/// Final process-level owner: joins all observed reapers and out-of-table
/// stops before reporting the unified reclamation result. Cancellation keeps
/// child ownership and recorded failures for a later finisher. With overlapping
/// finishers, the first settled caller consumes the shared result; per-caller
/// failure attribution is not supported. Uninterruptible OS waits are not
/// bounded, and detached work can begin after the final zero observation.
pub(crate) async fn finish_reaps() -> Result<()> {
    // Timed-out children return to the table on cancellation, never to tokio's
    // orphan queue.
    let mut retained = PolledChildren::new(Vec::new());
    loop {
        let unpublished = {
            let mut state = reaps().lock().expect("plugin reaper table");
            std::mem::take(&mut state.unreaped)
        };
        if !unpublished.is_empty() {
            let _polling = Polling::begin();
            let still = poll_unreaped(unpublished).await;
            retained
                .0
                .as_mut()
                .expect("retained unreaped children")
                .extend(still);
        }
        let tasks = {
            let mut state = reaps().lock().expect("plugin reaper table");
            let tasks = std::mem::take(&mut state.tasks);
            if !tasks.is_empty() {
                if tasks.iter().any(|task| task.exceeded) {
                    state.failure.record_deadline(
                        tasks
                            .iter()
                            .filter(|task| task.exceeded)
                            .filter_map(|task| task.pid),
                    );
                }
                state.joining += 1;
            }
            tasks
        };
        if !tasks.is_empty() {
            if let Err(error) = join_reap_batch(tasks).await {
                tracing::error!(%error, "plugin worker reaper join failed");
            }
            continue;
        }
        wait_for_reap_joins().await;
        #[cfg(test)]
        FINISH_REAPS_BEFORE_SETTLE.notify_waiters();
        settle_stops().await;
        // Consume only after all awaits, so cancelling this future cannot lose
        // an already published failure.
        let mut state = reaps().lock().expect("plugin reaper table");
        if !state.tasks.is_empty()
            || state.joining != 0
            || state.polling != 0
            || !state.unreaped.is_empty()
            || ACTIVE_STOPS.load(Ordering::Acquire) != 0
        {
            continue;
        }
        state
            .unreaped
            .extend(retained.0.take().expect("retained unreaped children"));
        return match std::mem::take(&mut state.failure).into_error() {
            Some(error) => Err(error),
            None => Ok(()),
        };
    }
}

/// Join one taken batch into the unified result before decrementing `joining`.
/// A cancelled async caller leaves the blocking join and its child ownership
/// intact, and a later finisher can report the recorded cause.
async fn join_reap_batch(tasks: Vec<DeferredReap>) -> Result<bool> {
    let finished = Arc::new(AtomicBool::new(false));
    let join_finished = finished.clone();
    let joined = tokio::task::spawn_blocking(move || {
        struct Joining(Arc<AtomicBool>);
        impl Drop for Joining {
            fn drop(&mut self) {
                complete_reap_join(&self.0);
            }
        }
        let _joining = Joining(join_finished);
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            #[cfg(test)]
            if tasks.iter().any(|task| task.panic_join) {
                panic!("b51 injected reaper join panic");
            }
            let mut failed = false;
            for task in tasks {
                let DeferredReap {
                    pid,
                    exceeded: _,
                    failed: reaper_failed,
                    #[cfg(test)]
                        panic_join: _,
                    thread,
                } = task;
                let thread_failed = thread.join().is_err();
                if thread_failed || reaper_failed.load(Ordering::Acquire) {
                    let reason = if thread_failed {
                        format!("plugin worker final reaper thread for pid {pid:?} panicked")
                    } else {
                        format!("plugin worker final reaper for pid {pid:?} failed while waiting")
                    };
                    reaps()
                        .lock()
                        .expect("plugin reaper table")
                        .failure
                        .record_reaper_failure(reason);
                    failed = true;
                }
            }
            failed
        }));
        match outcome {
            Ok(failed) => failed,
            Err(payload) => {
                reaps()
                    .lock()
                    .expect("plugin reaper table")
                    .failure
                    .record_join_error(format!(
                        "plugin worker final reaper join failed: join panicked: {}",
                        crate::child_reaper::panic_message(payload.as_ref())
                    ));
                std::panic::resume_unwind(payload);
            }
        }
    })
    .await;
    match joined {
        Ok(failed) => Ok(failed),
        Err(error) => {
            // Panic causes were published by the blocking task before its
            // guard decremented joining. Only task cancellation needs a cause.
            if !finished.load(Ordering::Acquire) {
                reaps()
                    .lock()
                    .expect("plugin reaper table")
                    .failure
                    .record_join_error(format!("plugin worker final reaper join failed: {error}"));
                complete_reap_join(&finished);
            }
            Err(io::Error::other(format!("plugin worker final reaper join failed: {error}")).into())
        }
    }
}

/// Wait until no other owner is joining reapers and no other owner is polling
/// start-failed children. The shared failure is not consumed here; settlement
/// takes it only after every await completed.
async fn wait_for_reap_joins() {
    loop {
        let notified = REAPS_JOINED.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        {
            let state = reaps().lock().expect("plugin reaper table");
            if state.joining == 0 && state.polling == 0 {
                return;
            }
        }
        notified.await;
    }
}

/// Marks a bounded poll as in flight so a concurrent finisher cannot settle
/// on an empty task list while a start-failed child is still being reaped.
struct Polling;

impl Polling {
    fn begin() -> Self {
        reaps().lock().expect("plugin reaper table").polling += 1;
        Self
    }
}

impl Drop for Polling {
    fn drop(&mut self) {
        let mut state = reaps().lock().expect("plugin reaper table");
        debug_assert!(state.polling > 0, "plugin poll settlement underflow");
        state.polling -= 1;
        drop(state);
        REAPS_JOINED.notify_waiters();
    }
}

/// Owns start-failed children while one finisher polls them. Dropping the
/// guard (an aborted finisher) returns them to the table for the next
/// settlement instead of dropping the children into tokio's orphan queue.
struct PolledChildren(Option<Vec<UnreapedChild>>);

impl PolledChildren {
    fn new(children: Vec<UnreapedChild>) -> Self {
        Self(Some(children))
    }
}

impl Drop for PolledChildren {
    fn drop(&mut self) {
        if let Some(children) = self.0.take() {
            if !children.is_empty() {
                reaps()
                    .lock()
                    .expect("plugin reaper table")
                    .unreaped
                    .extend(children);
                REAPS_JOINED.notify_waiters();
            }
        }
    }
}

/// Reap start-failed children with one bounded wait. The caller reports any
/// child that is still unreaped and keeps it in the table for a later retry;
/// this function never hands a child to the orphan queue.
async fn poll_unreaped(children: Vec<UnreapedChild>) -> Vec<UnreapedChild> {
    let mut guard = PolledChildren::new(children);
    let deadline = Instant::now() + PROCESS_STOP_TIMEOUT;
    loop {
        let mut remaining = guard.0.take().expect("polled unreaped children");
        let mut index = 0;
        while index < remaining.len() {
            match remaining[index].child.try_wait() {
                Ok(Some(_)) => {
                    // Reaped: ownership ends here, never signalled again.
                    remaining.remove(index);
                }
                Ok(None) => index += 1,
                Err(error) => {
                    let pid = remaining[index].pid;
                    reaps()
                        .lock()
                        .expect("plugin reaper table")
                        .failure
                        .record_reaper_failure(format!(
                        "plugin worker final reaper for pid {pid:?} failed while waiting: {error}"
                    ));
                    index += 1;
                }
            }
        }
        if remaining.is_empty() {
            return Vec::new();
        }
        if Instant::now() >= deadline {
            for entry in &remaining {
                let pid = entry.pid;
                reaps()
                    .lock()
                    .expect("plugin reaper table")
                    .failure
                    .record_reaper_failure(format!(
                        "plugin worker final reaper for pid {pid:?} did not exit within {PROCESS_STOP_TIMEOUT:?}; it remains owned for the next settlement"
                    ));
            }
            return remaining;
        }
        guard.0 = Some(remaining);
        tokio::time::sleep(PROCESS_REAP_POLL).await;
    }
}

fn complete_reap_join(finished: &AtomicBool) {
    if finished.swap(true, Ordering::AcqRel) {
        return;
    }
    let mut state = reaps().lock().expect("plugin reaper table");
    #[cfg(test)]
    {
        let failure = &state.failure;
        JOIN_DECREMENT_SAW_FAILURE.store(!failure.is_empty(), Ordering::Release);
        JOIN_DECREMENT_FAILURE
            .lock()
            .expect("join decrement failure")
            .clone_from(&format!(
                "{} {}",
                failure.reaper_reasons.join("; "),
                failure.join_errors.join("; ")
            ));
        JOIN_DECREMENT_CHECKS.fetch_add(1, Ordering::AcqRel);
    }
    state.joining -= 1;
    drop(state);
    REAPS_JOINED.notify_waiters();
}

/// Ownership of a process taken out of `PluginWorkerInner::process`. `stop`
/// and `terminate_generation` await settlement before they can stop it; if
/// their future is cancelled in between, this guard performs the same
/// kill+defer as `Drop` so the child never becomes unreachable.
struct OwnedProcess(Option<WorkerProcess>);

impl OwnedProcess {
    fn new(process: WorkerProcess) -> Self {
        Self(Some(process))
    }

    fn take(mut self) -> WorkerProcess {
        self.0.take().expect("owned plugin process")
    }
}

impl Drop for OwnedProcess {
    fn drop(&mut self) {
        if let Some(process) = self.0.take() {
            defer_process(process);
        }
    }
}

fn defer_process(process: WorkerProcess) {
    let WorkerProcess {
        child,
        stdin,
        reader,
        stderr,
        group,
        ..
    } = process;
    reader.abort();
    stderr.abort();
    drop(stdin);
    defer_reap(child, group, false);
}

/// Owns a killed child while `stop_process` awaits reader joins and the reap
/// deadline. If that future is cancelled, the child moves to the final reaper
/// instead of being dropped unreachable with only `kill_on_drop`.
struct DeferredChild {
    child: Option<Child>,
    /// Cleared as soon as the leader is reaped; the pgid must not be used
    /// after that point.
    group: Option<u32>,
}

impl DeferredChild {
    fn new(mut child: Child, group: Option<u32>) -> Self {
        let group = group.filter(|_| child.id().is_some());
        crate::child_reaper::kill_process_group(group);
        let _ = child.start_kill();
        Self {
            child: Some(child),
            group,
        }
    }

    fn try_wait(&mut self) -> io::Result<Option<std::process::ExitStatus>> {
        let Some(child) = self.child.as_mut() else {
            return Ok(None);
        };
        let status = child.try_wait();
        let status = observe_wait(&mut self.group, status);
        if matches!(&status, Ok(Some(_))) {
            self.child = None;
        }
        status
    }

    fn reaped(mut self) {
        self.child = None;
        self.group = None;
    }

    /// Returns whether a final reaper actually took ownership. `false` means
    /// the child was killed but no reaper exists to wait for it.
    fn defer(mut self, exceeded: bool) -> bool {
        match self.child.take() {
            Some(child) => defer_reap(child, self.group.take(), exceeded).is_some(),
            None => false,
        }
    }
}

impl Drop for DeferredChild {
    fn drop(&mut self) {
        if let Some(child) = self.child.take() {
            defer_reap(child, self.group.take(), false);
        }
    }
}

/// Test-only final-owner seam: register an already-killed child whose reaper
/// waits for a test gate before reaping. This makes "the final owner returned
/// on an empty table before the abort-created reaper ran" observable without
/// waiting for any production deadline.
#[cfg(all(test, unix))]
pub(crate) struct GatedDeferral {
    pub pid: u32,
    pub entered: std::sync::mpsc::Receiver<()>,
    pub release: std::sync::mpsc::Sender<()>,
}

#[cfg(all(test, unix))]
pub(crate) fn defer_gated_child(
    directory: &std::path::Path,
    panic_join: bool,
    exceeded: bool,
) -> GatedDeferral {
    let mut child = std::process::Command::new("/bin/sleep")
        .arg("60")
        .current_dir(directory)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("gated deferral child");
    let pid = child.id();
    let _ = child.kill();
    let (entered_tx, entered) = std::sync::mpsc::channel();
    let (release, release_rx) = std::sync::mpsc::channel();
    let thread = std::thread::Builder::new()
        .name("plugin-worker-reaper-test".into())
        .spawn(move || {
            let _ = entered_tx.send(());
            // Dropping the sender releases the reaper, so a panicking test
            // cannot leave this thread blocked.
            let _ = release_rx.recv();
            let _ = child.wait();
        })
        .expect("gated reaper thread");
    reaps()
        .lock()
        .expect("plugin reaper table")
        .tasks
        .push(DeferredReap {
            pid: Some(pid),
            exceeded,
            failed: Arc::new(AtomicBool::new(false)),
            #[cfg(test)]
            panic_join,
            thread,
        });
    GatedDeferral {
        pid,
        entered,
        release,
    }
}

pub(crate) struct InvocationState {
    method: String,
    generation: String,
    sender: mpsc::UnboundedSender<WorkerStreamItem>,
    /// 调用生命周期:结算/取消时取消,watcher 用它判断调用已结束。
    cancellation: CancellationToken,
    /// 宿主网络 IO:Done 只取消这个子 token,不结束调用生命周期。
    network_cancellation: CancellationToken,
    recorder: Option<CallRecorder>,
}

#[derive(Clone)]
pub(crate) struct HostContext {
    plugin_id: String,
    network_hosts: Arc<HashSet<String>>,
    store: Store,
    pub(crate) invocations: Invocations,
    streams: Arc<Mutex<HashMap<String, HostStream>>>,
}

struct HostStream {
    request_id: String,
    lines: StreamLines,
    task: tokio::task::JoinHandle<()>,
}

impl PluginWorker {
    pub fn new(
        plugin: &PluginEntry,
        executable: PathBuf,
        loader: PluginDefinitionLoader,
        store: Store,
    ) -> Self {
        let plugin_id = plugin.manifest.id.clone();
        Self {
            inner: Arc::new(PluginWorkerInner {
                host: HostContext {
                    plugin_id: plugin_id.clone(),
                    network_hosts: Arc::new(
                        plugin
                            .manifest
                            .permissions
                            .network
                            .iter()
                            .map(|host| host.to_ascii_lowercase())
                            .collect(),
                    ),
                    store,
                    invocations: Arc::new(Mutex::new(HashMap::new())),
                    streams: Arc::new(Mutex::new(HashMap::new())),
                },
                plugin_id,
                executable,
                directory: plugin.directory.clone(),
                entry: plugin.entry.clone(),
                loader,
                system_permissions: plugin.manifest.permissions.system.clone(),
                stopped: AtomicBool::new(false),
                process: Mutex::new(None),
                #[cfg(test)]
                stop_gate: StdMutex::new(None),
                #[cfg(test)]
                fail_next_stop: AtomicBool::new(false),
            }),
        }
    }

    /// 一元调用:忽略事件,等待最终结果,受统一超时约束。
    pub async fn invoke(
        &self,
        method: &str,
        params: serde_json::Value,
        cancellation: CancellationToken,
    ) -> Result<serde_json::Value> {
        let (id, mut items) = self
            .start_invocation(method, params, cancellation, None)
            .await?;
        let result = tokio::time::timeout(INVOCATION_TIMEOUT, async {
            while let Some(item) = items.recv().await {
                if let WorkerStreamItem::Result(result) = item {
                    return result;
                }
            }
            Err(Error::Provider(format!(
                "plugin '{}' worker stopped",
                self.inner.plugin_id
            )))
        })
        .await;
        match result {
            Ok(result) => result,
            Err(_) => {
                cancel_invocation(&self.inner, &id, false).await;
                Err(Error::Provider(format!(
                    "plugin '{}' invocation timed out",
                    self.inner.plugin_id
                )))
            }
        }
    }

    /// 流式调用:事件按序转发,最终以恰好一个 Result 收尾。
    /// 取消通过传入的令牌传播到 Worker 与其挂起的宿主网络请求。
    pub async fn invoke_streaming(
        &self,
        method: &str,
        params: serde_json::Value,
        cancellation: CancellationToken,
        recorder: Option<CallRecorder>,
    ) -> Result<mpsc::UnboundedReceiver<WorkerStreamItem>> {
        self.start_invocation(method, params, cancellation, recorder)
            .await
            .map(|(_, receiver)| receiver)
    }

    async fn start_invocation(
        &self,
        method: &str,
        params: serde_json::Value,
        cancellation: CancellationToken,
        recorder: Option<CallRecorder>,
    ) -> Result<(String, mpsc::UnboundedReceiver<WorkerStreamItem>)> {
        let id = uuid::Uuid::new_v4().to_string();
        let request_cancellation = CancellationToken::new();
        let (sender, receiver) = mpsc::unbounded_channel();
        // Register against one process generation, but never hold its lock
        // while waiting for pipe IO or reader teardown.
        let (stdin, generation) = loop {
            let mut process = self.inner.process.lock().await;
            if self.inner.stopped.load(Ordering::Acquire) || cancellation.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let dead = match process.as_mut() {
                Some(current) => current.reader.is_finished() || current.try_wait()?.is_some(),
                None => false,
            };
            if dead {
                let _settlement = StopSettlement::begin();
                let old = process.take().expect("dead process exists");
                let generation = old.generation.clone();
                drop(process);
                if let Err(error) = stop_process(old, PROCESS_STOP_TIMEOUT).await {
                    tracing::error!(%error, "dead plugin worker missed its reap deadline");
                }
                // The reader normally fails this generation at EOF, but it may
                // itself have been aborted or stuck after the child died. Fail
                // the old generation explicitly so no invocation waits for the
                // full invocation timeout before its process is respawned.
                self.inner
                    .host
                    .fail_generation(Some(&generation), "plugin worker exited")
                    .await;
                continue;
            }
            if process.is_none() {
                *process = Some(self.spawn().await?);
            }
            let current = process.as_ref().expect("worker started");
            self.inner.host.invocations.lock().await.insert(
                id.clone(),
                Arc::new(InvocationState {
                    method: method.to_owned(),
                    generation: current.generation.clone(),
                    sender: sender.clone(),
                    cancellation: request_cancellation.clone(),
                    network_cancellation: request_cancellation.child_token(),
                    recorder,
                }),
            );
            break (current.stdin.clone(), current.generation.clone());
        };
        let message = HostMessage::Request {
            id: &id,
            method,
            params: &params,
        };
        let write_started = AtomicBool::new(false);
        let send_result = tokio::select! {
            _ = cancellation.cancelled() => Err(Error::Cancelled),
            result = write_message(&stdin, &message, Some(&write_started)) => result,
        };
        if let Err(error) = send_result {
            self.inner.host.complete_invocation(&id).await;
            // No bytes were written while the writer was still waiting for the
            // pipe, so the generation's protocol is intact and other
            // invocations must keep running. Once a write started, a partial
            // frame may remain: terminate this generation as usual.
            if !write_started.load(Ordering::Acquire) {
                return Err(error);
            }
            terminate_generation(&self.inner, &generation).await;
            return Err(error);
        }

        // 取消监视:通知 Worker,同时中止该请求挂起的宿主网络调用。只持有
        // Weak,否则 in-flight 调用会阻止最后一个 worker 句柄的 Drop。监视器
        // 在调用结算后立即退出,避免它自己的 sender 延长通道关闭。
        // settled 是调用生命周期 token;Done 的 cancel_network 只取消 network
        // 子 token,所以 post-Done 的 receiver drop 仍会走 sender.closed -> Cancel。
        let inner = Arc::downgrade(&self.inner);
        let request_id = id.clone();
        let settled = request_cancellation.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = cancellation.cancelled() => {
                    if let Some(inner) = inner.upgrade() {
                        cancel_invocation(&inner, &request_id, true).await;
                    }
                }
                _ = settled.cancelled() => {}
                _ = sender.closed() => {
                    if let Some(inner) = inner.upgrade() {
                        cancel_invocation(&inner, &request_id, false).await;
                    }
                }
            }
        });
        Ok((id, receiver))
    }

    #[cfg(test)]
    pub(crate) async fn child_pid_for_test(&self) -> Option<u32> {
        self.inner
            .process
            .lock()
            .await
            .as_ref()
            .and_then(|process| process.child.id())
    }

    #[cfg(test)]
    pub(crate) fn gate_next_stop(&self) -> StopGate {
        let gate = StopGate {
            entered: Arc::new(tokio::sync::Notify::new()),
            release: Arc::new(tokio::sync::Notify::new()),
        };
        *self.inner.stop_gate.lock().expect("plugin stop gate") = Some(gate.clone());
        gate
    }

    /// Test-only: the next `stop()` still stops and reaps the child, then
    /// returns this failure. Exercises registry-level error aggregation without
    /// pretending a real OS process ignored SIGKILL.
    #[cfg(test)]
    pub(crate) fn fail_next_stop_for_test(&self) {
        self.inner.fail_next_stop.store(true, Ordering::Release);
    }

    #[cfg(test)]
    async fn await_stop_gate(&self) {
        await_stop_gate_inner(&self.inner).await;
    }

    #[cfg(test)]
    pub(crate) async fn terminate_current_generation_for_test(&self) -> bool {
        let generation = self
            .inner
            .process
            .lock()
            .await
            .as_ref()
            .map(|process| process.generation.clone());
        match generation {
            Some(generation) => {
                terminate_generation(&self.inner, &generation).await;
                true
            }
            None => false,
        }
    }

    pub(crate) fn kill_for_drop(&self) {
        let Ok(mut process) = self.inner.process.try_lock() else {
            tracing::warn!(plugin = %self.inner.plugin_id, "plugin process is locked during owner drop; its worker cleanup remains responsible");
            return;
        };
        if let Some(process) = process.take() {
            defer_process(process);
        }
    }

    pub async fn stop(&self) -> Result<()> {
        // Declared before the process guard so the guard's deferral is
        // published before the active-stop count drops.
        let _settlement = StopSettlement::begin();
        self.inner.stopped.store(true, Ordering::Release);
        let process = self
            .inner
            .process
            .lock()
            .await
            .take()
            .map(OwnedProcess::new);
        #[cfg(test)]
        self.await_stop_gate().await;
        self.inner
            .host
            .fail_generation(None, "plugin worker stopped")
            .await;
        let result = match process {
            Some(process) => stop_process(process.take(), PROCESS_STOP_TIMEOUT).await,
            None => Ok(()),
        };
        #[cfg(test)]
        if self.inner.fail_next_stop.swap(false, Ordering::AcqRel) {
            return Err(Error::Config(format!(
                "injected plugin stop failure for {}",
                self.inner.plugin_id
            )));
        }
        result
    }

    async fn spawn(&self) -> Result<WorkerProcess> {
        let paths = read_paths(&self.inner.directory, self.inner.loader.sdk_dir())?;
        let entry_url = file_url(&self.inner.entry)?;
        let mut command = tokio::process::Command::new(&self.inner.executable);
        super::detach_console(&mut command);
        command
            .arg("run")
            .arg("--quiet")
            .arg("--no-config")
            .arg("--no-lock")
            .arg("--no-npm")
            .arg("--no-remote")
            .arg("--no-prompt")
            .arg(paths.permission);
        if !self.inner.system_permissions.is_empty() {
            command.arg(format!(
                "--allow-sys={}",
                self.inner.system_permissions.join(",")
            ));
        }
        command
            .arg(format!(
                "--import-map={}",
                self.inner.loader.import_map().display()
            ))
            .arg(self.inner.loader.worker_path())
            .arg(entry_url.as_str())
            .env("DENO_DIR", self.inner.loader.deno_dir())
            .env("DENO_NO_UPDATE_CHECK", "1")
            .current_dir(paths.directory)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        // A plugin worker owns its descendants. The group is created here, so
        // the group id is known without scanning processes or inferring it
        // from a pid. Windows has no POSIX process group.
        #[cfg(unix)]
        command.process_group(0);
        let child = command.spawn().map_err(|error| {
            Error::Config(format!(
                "cannot start plugin worker {}: {error}",
                self.inner.executable.display()
            ))
        })?;
        let group = {
            #[cfg(unix)]
            {
                child.id()
            }
            #[cfg(not(unix))]
            {
                None
            }
        };
        // A failure while taking the piped stdio must not drop the child to
        // `kill_on_drop`; the guard clears the owned group and hands the
        // child to the application reaper.
        let mut child = SpawnGuard::new(child, group);
        let stdin =
            Arc::new(Mutex::new(child.child_mut().stdin.take().ok_or_else(
                || Error::Config("cannot open plugin worker stdin".into()),
            )?));
        let stdout = child
            .child_mut()
            .stdout
            .take()
            .ok_or_else(|| Error::Config("cannot open plugin worker stdout".into()))?;
        let stderr = child
            .child_mut()
            .stderr
            .take()
            .ok_or_else(|| Error::Config("cannot open plugin worker stderr".into()))?;
        let generation = uuid::Uuid::new_v4().to_string();
        let reader = spawn_stdout_reader(
            self.inner.plugin_id.clone(),
            generation.clone(),
            stdout,
            stdin.clone(),
            self.inner.host.clone(),
            Arc::downgrade(&self.inner),
        );
        let stderr = spawn_stderr_reader(self.inner.plugin_id.clone(), stderr);
        let (child, group) = child.take();
        Ok(WorkerProcess {
            child,
            stdin,
            generation,
            reader,
            stderr,
            group,
        })
    }
}

/// Owns a just-spawned leader until `WorkerProcess` is handed off. Any error
/// while taking the piped stdio drops this guard instead of the bare `Child`.
struct SpawnGuard {
    child: Option<Child>,
    group: Option<u32>,
}

impl SpawnGuard {
    fn new(child: Child, group: Option<u32>) -> Self {
        Self {
            child: Some(child),
            group,
        }
    }

    fn child_mut(&mut self) -> &mut Child {
        self.child.as_mut().expect("spawned plugin child")
    }

    fn take(mut self) -> (Child, Option<u32>) {
        (
            self.child.take().expect("spawned plugin child"),
            self.group.take(),
        )
    }
}

impl Drop for SpawnGuard {
    fn drop(&mut self) {
        if let Some(child) = self.child.take() {
            defer_reap(child, self.group.take(), false);
        }
    }
}

impl Drop for PluginWorkerInner {
    fn drop(&mut self) {
        // 最后一个句柄消失:先同步结算仍在等待的调用,避免 receiver 只看到
        // 通道关闭而没有终止错误。stdout reader 若正持有调用表,它会在 EOF
        // 时完成同一次结算。
        if let Ok(mut invocations) = self.host.invocations.try_lock() {
            for (_, state) in invocations.drain() {
                state.cancellation.cancel();
                let _ = state
                    .sender
                    .send(WorkerStreamItem::Result(Err(Error::Provider(format!(
                        "plugin '{}' worker dropped",
                        self.plugin_id
                    )))));
            }
        }
        if let Ok(mut streams) = self.host.streams.try_lock() {
            for (_, stream) in streams.drain() {
                stream.task.abort();
            }
        }
        let _settlement = StopSettlement::begin();
        let Some(process) = self.process.get_mut().take() else {
            return;
        };
        // Drop cannot await. Hand the live child to the process-level reaper
        // owner instead of dropping a Child that may still be unreaped.
        defer_process(process);
    }
}

async fn stop_process(process: WorkerProcess, wait: Duration) -> Result<()> {
    let WorkerProcess {
        child,
        stdin,
        generation: _,
        reader,
        stderr,
        group,
    } = process;
    let pid = child.id();
    // The guard owns the child across every await below. Cancellation at a
    // reader join or a reap poll therefore defers the child instead of
    // dropping an unreaped Child with only kill_on_drop. The owned group is
    // cleared by the first poll that reports the leader's exit.
    let mut child = DeferredChild::new(child, group);
    // Reader tasks own clones of the stdout/stderr pipes and stdin. Abort and
    // await them before waiting: they must neither extend the process
    // deadline nor keep a writing child alive after its kill. Abort+await is
    // an actual task join, not a detach.
    for task in [reader, stderr] {
        task.abort();
        let _ = task.await;
    }
    // Close the write side before waiting so a child that ignored SIGKILL can
    // still observe EOF instead of blocking forever on an open stdin pipe.
    drop(stdin);
    let outcome = wait_for_exit(wait, || child.try_wait().map(|status| status.is_some())).await;
    match outcome {
        Ok(()) => {
            child.reaped();
            Ok(())
        }
        Err(error) => {
            let deferred = child.defer(true);
            let detail = if deferred {
                "it remains owned by the final reaper"
            } else {
                "it was killed but the final reaper could not be started"
            };
            Err(Error::Io(io::Error::new(
                error.kind(),
                format!("plugin worker {pid:?} did not exit within {wait:?}: {error}; {detail}"),
            )))
        }
    }
}

/// Poll one owned child until it is reaped or the supplied deadline expires.
/// The poll closure is the seam that lets tests simulate a wait that never
/// returns or fails without pretending a real OS process is in D-state.
async fn wait_for_exit(
    wait: Duration,
    mut exited: impl FnMut() -> io::Result<bool>,
) -> io::Result<()> {
    let deadline = Instant::now() + wait;
    loop {
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "process did not exit within the reap deadline",
            ));
        }
        if exited()? {
            return Ok(());
        }
        tokio::time::sleep(PROCESS_REAP_POLL).await;
    }
}

#[cfg(test)]
async fn await_stop_gate_inner(inner: &PluginWorkerInner) {
    let gate = inner.stop_gate.lock().expect("plugin stop gate").take();
    if let Some(gate) = gate {
        gate.entered.notify_one();
        gate.release.notified().await;
    }
}

async fn terminate_generation(inner: &PluginWorkerInner, generation: &str) {
    let _settlement = StopSettlement::begin();
    let process = {
        let mut current = inner.process.lock().await;
        if current
            .as_ref()
            .is_some_and(|process| process.generation == generation)
        {
            current.take().map(OwnedProcess::new)
        } else {
            None
        }
    };
    #[cfg(test)]
    await_stop_gate_inner(inner).await;
    inner
        .host
        .fail_generation(Some(generation), "plugin worker input failed")
        .await;
    if let Some(process) = process {
        if let Err(error) = stop_process(process.take(), PROCESS_STOP_TIMEOUT).await {
            tracing::error!(%error, "terminated plugin generation missed its reap deadline");
        }
    }
}

/// Report a host call outcome to the worker. A failed write may leave a
/// partial frame in the pipe, so this generation's protocol is no longer
/// trustworthy: terminate it, exactly like a failed Request or Cancel write.
async fn report_host_result(
    inner: &PluginWorkerInner,
    generation: &str,
    stdin: &Arc<Mutex<ChildStdin>>,
    id: &str,
    result: Result<serde_json::Value>,
) {
    let failed = match &result {
        Ok(value) => write_message(stdin, &HostMessage::HostResult { id, result: value }, None)
            .await
            .is_err(),
        Err(error) => {
            let text = error.to_string();
            write_message(stdin, &HostMessage::HostError { id, error: &text }, None)
                .await
                .is_err()
        }
    };
    if failed {
        terminate_generation(inner, generation).await;
    }
}

async fn cancel_invocation(inner: &PluginWorkerInner, id: &str, report_cancelled: bool) {
    let Some(state) = inner.host.complete_invocation(id).await else {
        return;
    };
    if report_cancelled {
        let _ = state
            .sender
            .send(WorkerStreamItem::Result(Err(Error::Cancelled)));
    }
    let stdin = inner
        .process
        .lock()
        .await
        .as_ref()
        .filter(|process| process.generation == state.generation)
        .map(|process| process.stdin.clone());
    if let Some(stdin) = stdin {
        let write_started = AtomicBool::new(false);
        if write_message(&stdin, &HostMessage::Cancel { id }, Some(&write_started))
            .await
            .is_err()
        {
            // A cancel that never reached the pipe leaves the protocol intact;
            // only a partially written cancel frame poisons the generation.
            if write_started.load(Ordering::Acquire) {
                terminate_generation(inner, &state.generation).await;
            } else {
                tracing::debug!(id, "plugin cancel was not written; keeping the generation");
            }
        }
    }
}

fn spawn_stdout_reader(
    plugin_id: String,
    generation: String,
    stdout: tokio::process::ChildStdout,
    stdin: Arc<Mutex<ChildStdin>>,
    host: HostContext,
    owner: std::sync::Weak<PluginWorkerInner>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut calls = tokio::task::JoinSet::new();
        let mut lines = BufReader::new(stdout);
        let mut terminal_message = format!("plugin '{plugin_id}' worker exited");
        loop {
            let frame = match read_worker_frame(&mut lines).await {
                Ok(Some(frame)) => frame,
                Ok(None) => break,
                Err(error) => {
                    tracing::warn!(plugin = %plugin_id, %error, "plugin worker output rejected");
                    terminal_message = format!("plugin '{plugin_id}' output rejected: {error}");
                    break;
                }
            };
            let message = match serde_json::from_slice::<WorkerMessage>(&frame) {
                Ok(message) => message,
                Err(error) => {
                    tracing::warn!(plugin = %plugin_id, %error, "plugin worker wrote an invalid message");
                    continue;
                }
            };
            match message {
                WorkerMessage::Result { id, result, error } => {
                    if !host.owns_generation(&id, &generation).await {
                        continue;
                    }
                    if let Some(state) = host.complete_invocation(&id).await {
                        let value = match error {
                            Some(error) => {
                                Err(Error::Provider(format!("plugin '{plugin_id}': {error}")))
                            }
                            None => Ok(result),
                        };
                        let _ = state.sender.send(WorkerStreamItem::Result(value));
                    }
                }
                WorkerMessage::Event { id, event } => {
                    if !host.owns_generation(&id, &generation).await {
                        continue;
                    }
                    if event.get("type").and_then(serde_json::Value::as_str) == Some("done") {
                        host.cancel_network(&id).await;
                    }
                    if let Some(state) = host.invocations.lock().await.get(&id) {
                        let _ = state.sender.send(WorkerStreamItem::Event(event));
                    }
                }
                WorkerMessage::HostCall {
                    id,
                    request_id,
                    method,
                    params,
                } => {
                    if !host.owns_generation(&request_id, &generation).await {
                        continue;
                    }
                    let host = host.clone();
                    let stdin = stdin.clone();
                    let owner = owner.clone();
                    let generation = generation.clone();
                    while calls.try_join_next().is_some() {}
                    if calls.len() >= MAX_HOST_CALLS {
                        tracing::warn!(plugin = %plugin_id, "plugin worker host call limit exceeded");
                        break;
                    }
                    calls.spawn(async move {
                        let result = host.call(&request_id, &method, params).await;
                        if let Some(inner) = owner.upgrade() {
                            report_host_result(&inner, &generation, &stdin, &id, result).await;
                        }
                    });
                }
            }
        }
        if let Some(owner) = owner.upgrade() {
            let mut process = owner.process.lock().await;
            if let Some(current) = process
                .as_mut()
                .filter(|process| process.generation == generation)
            {
                // The leader may already have exited while its group still
                // has descendants. Only signal while it is unreaped, so the
                // pgid cannot have been reused.
                crate::child_reaper::kill_process_group(
                    current.group.filter(|_| current.child.id().is_some()),
                );
                let _ = current.child.start_kill();
            }
        }
        host.fail_generation(Some(&generation), &terminal_message)
            .await;
        calls.abort_all();
        while calls.join_next().await.is_some() {}
    })
}

async fn read_worker_frame(
    reader: &mut (impl tokio::io::AsyncRead + Unpin),
) -> Result<Option<Vec<u8>>> {
    let first = match reader.read_u8().await {
        Ok(first) => first,
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut header = [0_u8; 4];
    header[0] = first;
    reader.read_exact(&mut header[1..]).await?;
    let length = u32::from_le_bytes(header) as usize;
    if length > MAX_WORKER_FRAME_BYTES {
        return Err(Error::Protocol(
            "plugin worker frame exceeds byte limit".into(),
        ));
    }
    let mut frame = vec![0; length];
    reader.read_exact(&mut frame).await?;
    Ok(Some(frame))
}

async fn read_stderr_line(
    reader: &mut (impl tokio::io::AsyncBufRead + Unpin),
) -> Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok((!line.is_empty()).then_some(line));
        }
        let count = available
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(available.len(), |at| at + 1);
        if line.len().saturating_add(count) > MAX_STDERR_LINE_BYTES {
            return Err(Error::Protocol(
                "plugin worker stderr line exceeds byte limit".into(),
            ));
        }
        let ended = available[count - 1] == b'\n';
        line.extend_from_slice(&available[..count]);
        reader.consume(count);
        if ended {
            return Ok(Some(line));
        }
    }
}

fn spawn_stderr_reader(
    plugin_id: String,
    stderr: tokio::process::ChildStderr,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut lines = BufReader::new(stderr);
        while let Ok(Some(line)) = read_stderr_line(&mut lines).await {
            tracing::warn!(plugin = %plugin_id, message = %String::from_utf8_lossy(&line), "plugin worker stderr");
        }
    })
}

async fn write_message(
    stdin: &Arc<Mutex<ChildStdin>>,
    message: &HostMessage<'_>,
    write_started: Option<&AtomicBool>,
) -> Result<()> {
    let payload = serde_json::to_vec(message)?;
    if payload.len() > MAX_WORKER_FRAME_BYTES {
        return Err(Error::Protocol(
            "plugin host frame exceeds byte limit".into(),
        ));
    }
    let length = u32::try_from(payload.len())
        .map_err(|_| Error::Protocol("plugin host frame exceeds byte limit".into()))?;
    let mut frame = Vec::with_capacity(4 + payload.len());
    frame.extend_from_slice(&length.to_le_bytes());
    frame.extend_from_slice(&payload);
    tokio::time::timeout(STDIN_WRITE_TIMEOUT, async {
        let mut stdin = stdin.lock().await;
        if let Some(write_started) = write_started {
            write_started.store(true, Ordering::Release);
        }
        stdin.write_all(&frame).await?;
        stdin.flush().await?;
        Ok::<_, std::io::Error>(())
    })
    .await
    .map_err(|_| Error::Provider("plugin worker stdin write timed out".into()))??;
    Ok(())
}

fn recorded_network_request(
    params: &serde_json::Value,
) -> Result<(serde_json::Value, serde_json::Value)> {
    let mut recorded_headers = serde_json::Map::new();
    if let Some(headers) = params.get("headers").and_then(serde_json::Value::as_object) {
        for (name, value) in headers {
            let value = value.as_str().ok_or_else(|| {
                Error::Config(format!("plugin HTTP header '{name}' must be a string"))
            })?;
            if CallRecorder::is_recordable_header(name) {
                recorded_headers.insert(name.clone(), value.into());
            }
        }
    }
    let body = params
        .get("body")
        .and_then(serde_json::Value::as_str)
        .map(|body| {
            serde_json::from_str(body)
                .map(|value| CallRecorder::redact_request_body(&value))
                .unwrap_or_else(|_| "[OPAQUE BODY OMITTED]".into())
        })
        .unwrap_or(serde_json::Value::Null);
    Ok((serde_json::Value::Object(recorded_headers), body))
}

impl HostContext {
    async fn owns_generation(&self, id: &str, generation: &str) -> bool {
        self.invocations
            .lock()
            .await
            .get(id)
            .is_some_and(|state| state.generation == generation)
    }

    async fn complete_invocation(&self, id: &str) -> Option<Arc<InvocationState>> {
        let state = self.invocations.lock().await.remove(id)?;
        state.cancellation.cancel();
        self.close_invocation_streams(id).await;
        Some(state)
    }

    async fn cancel_network(&self, id: &str) {
        if let Some(state) = self.invocations.lock().await.get(id) {
            // Done 只中止该调用的宿主网络 IO;调用生命周期仍由 watcher 持有,
            // 这样 post-Done receiver drop/超时仍能发送 Cancel。
            state.network_cancellation.cancel();
        }
        self.close_invocation_streams(id).await;
    }

    async fn close_invocation_streams(&self, id: &str) {
        let streams = {
            let mut streams = self.streams.lock().await;
            let ids = streams
                .iter()
                .filter(|(_, stream)| stream.request_id == id)
                .map(|(id, _)| id.clone())
                .collect::<Vec<_>>();
            ids.into_iter()
                .filter_map(|id| streams.remove(&id))
                .collect::<Vec<_>>()
        };
        for stream in streams {
            stream.task.abort();
            let _ = stream.task.await;
        }
    }

    async fn fail_generation(&self, generation: Option<&str>, message: &str) {
        let ids = self
            .invocations
            .lock()
            .await
            .iter()
            .filter(|(_, state)| generation.is_none_or(|generation| state.generation == generation))
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        for id in ids {
            if let Some(state) = self.complete_invocation(&id).await {
                let _ = state
                    .sender
                    .send(WorkerStreamItem::Result(Err(Error::Provider(
                        message.into(),
                    ))));
            }
        }
    }

    async fn close_stream(&self, id: &str) {
        let stream = self.streams.lock().await.remove(id);
        if let Some(stream) = stream {
            stream.task.abort();
            let _ = stream.task.await;
        }
    }

    async fn call(
        &self,
        request_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value> {
        if !self.invocations.lock().await.contains_key(request_id) {
            return Err(Error::Cancelled);
        }
        match method {
            "network.fetch" => self.fetch(request_id, params).await,
            "network.stream.open" => self.stream_open(request_id, params).await,
            "network.stream.read" => self.stream_read(params).await,
            "network.stream.close" => {
                self.close_stream(required_string(&params, "streamId")?)
                    .await;
                Ok(serde_json::Value::Null)
            }
            _ => Err(Error::Protocol(format!(
                "unsupported plugin host method: {method}"
            ))),
        }
    }

    async fn request(
        &self,
        request_id: &str,
        params: &serde_json::Value,
    ) -> Result<(
        reqwest::RequestBuilder,
        CancellationToken,
        Option<CallRecorder>,
    )> {
        let raw_url = required_string(params, "url")?;
        let url = url::Url::parse(raw_url)
            .map_err(|error| Error::Config(format!("invalid plugin network URL: {error}")))?;
        if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
            return Err(Error::Config(
                "plugin network URL must be HTTPS without credentials".into(),
            ));
        }
        let host = url
            .host_str()
            .ok_or_else(|| Error::Config("plugin network URL has no host".into()))?
            .to_ascii_lowercase();
        if !self.network_hosts.contains(&host) {
            return Err(Error::Config(format!(
                "plugin '{}' cannot access host '{host}'",
                self.plugin_id
            )));
        }
        let method = params
            .get("method")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("GET")
            .parse::<reqwest::Method>()
            .map_err(|error| Error::Config(format!("invalid plugin HTTP method: {error}")))?;
        let client = crate::network::client_builder(&self.store)
            .await?
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(30))
            .build()?;
        let mut request = client.request(method, url);
        if let Some(headers) = params.get("headers").and_then(serde_json::Value::as_object) {
            for (name, value) in headers {
                let value = value.as_str().ok_or_else(|| {
                    Error::Config(format!("plugin HTTP header '{name}' must be a string"))
                })?;
                request = request.header(name, value);
            }
        }
        if let Some(body) = params.get("body").and_then(serde_json::Value::as_str) {
            request = request.body(body.to_owned());
        }
        let invocation = self
            .invocations
            .lock()
            .await
            .get(request_id)
            .cloned()
            .ok_or(Error::Cancelled)?;
        let cancellation = invocation.network_cancellation.clone();
        if cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let purpose = match params.get("purpose") {
            None => "auxiliary",
            Some(serde_json::Value::String(purpose)) => purpose.as_str(),
            Some(_) => {
                return Err(Error::Protocol(
                    "plugin network purpose must be a string".into(),
                ))
            }
        };
        if !matches!(purpose, "model" | "auxiliary") {
            return Err(Error::Protocol(
                "plugin network purpose must be model or auxiliary".into(),
            ));
        }
        if purpose == "model" && invocation.method != "provider.invoke" {
            return Err(Error::Protocol(
                "only provider.invoke may declare a model request".into(),
            ));
        }
        let recorder = if purpose == "model" {
            invocation.recorder.clone()
        } else {
            None
        };
        if let Some(recorder) = &recorder {
            let (headers, body) = recorded_network_request(params)?;
            recorder.request(headers, &body).await?;
        }
        Ok((request, cancellation, recorder))
    }

    async fn fetch(
        &self,
        request_id: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value> {
        let (request, cancellation, recorder) = self.request(request_id, &params).await?;
        let request = request.timeout(Duration::from_secs(60));
        let response = tokio::select! {
            _ = cancellation.cancelled() => return Err(Error::Cancelled),
            response = request.send() => response?,
        };
        let status = response.status().as_u16();
        if let Some(recorder) = &recorder {
            recorder.response_headers(status).await?;
        }
        if response
            .content_length()
            .is_some_and(|size| size > MAX_NETWORK_RESPONSE_BYTES)
        {
            return Err(Error::Provider(
                "plugin network response is larger than allowed".into(),
            ));
        }
        let headers = header_map(&response);
        let body = tokio::select! {
            _ = cancellation.cancelled() => return Err(Error::Cancelled),
            body = response.bytes() => body?,
        };
        if body.len() as u64 > MAX_NETWORK_RESPONSE_BYTES {
            return Err(Error::Provider(
                "plugin network response is larger than allowed".into(),
            ));
        }
        if let Some(recorder) = &recorder {
            recorder.response_chunk(&body).await?;
        }
        Ok(
            serde_json::json!({ "status": status, "headers": headers, "body": String::from_utf8_lossy(&body) }),
        )
    }

    /// 打开流式响应:立即返回状态与响应头,响应体按行经 stream.read 拉取。
    async fn stream_open(
        &self,
        request_id: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value> {
        let (request, cancellation, recorder) = self.request(request_id, &params).await?;
        let response = tokio::select! {
            _ = cancellation.cancelled() => return Err(Error::Cancelled),
            response = request.send() => response?,
        };
        let status = response.status().as_u16();
        if let Some(recorder) = &recorder {
            recorder.response_headers(status).await?;
        }
        let headers = header_map(&response);
        let (sender, receiver) = mpsc::channel::<Result<String>>(256);
        let task = tokio::spawn(async move {
            use futures_util::StreamExt;
            let mut body = response.bytes_stream();
            let mut buffered = Vec::<u8>::new();
            let mut total = 0_u64;
            loop {
                let chunk = tokio::select! {
                    _ = cancellation.cancelled() => {
                        let _ = sender.send(Err(Error::Cancelled)).await;
                        return;
                    }
                    chunk = body.next() => chunk,
                };
                let Some(chunk) = chunk else { break };
                let chunk = match chunk {
                    Ok(chunk) => chunk,
                    Err(error) => {
                        let _ = sender.send(Err(Error::from(error))).await;
                        return;
                    }
                };
                total += chunk.len() as u64;
                if total > MAX_STREAM_BYTES {
                    let _ = sender
                        .send(Err(Error::Provider(
                            "plugin network stream is larger than allowed".into(),
                        )))
                        .await;
                    return;
                }
                if let Some(recorder) = &recorder {
                    if let Err(error) = recorder.response_chunk(&chunk).await {
                        let _ = sender.send(Err(error)).await;
                        return;
                    }
                }
                buffered.extend_from_slice(&chunk);
                while let Some(position) = buffered.iter().position(|byte| *byte == b'\n') {
                    let mut line = buffered.drain(..=position).collect::<Vec<u8>>();
                    line.pop();
                    if line.last() == Some(&b'\r') {
                        line.pop();
                    }
                    if sender
                        .send(Ok(String::from_utf8_lossy(&line).into_owned()))
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
            }
            if !buffered.is_empty() {
                let _ = sender
                    .send(Ok(String::from_utf8_lossy(&buffered).into_owned()))
                    .await;
            }
        });
        let stream_id = uuid::Uuid::new_v4().to_string();
        let invocations = self.invocations.lock().await;
        if !invocations.contains_key(request_id) {
            task.abort();
            let _ = task.await;
            return Err(Error::Cancelled);
        }
        self.streams.lock().await.insert(
            stream_id.clone(),
            HostStream {
                request_id: request_id.to_owned(),
                lines: Arc::new(Mutex::new(receiver)),
                task,
            },
        );
        drop(invocations);
        Ok(serde_json::json!({
            "streamId": stream_id,
            "status": status,
            "headers": headers,
        }))
    }

    async fn stream_read(&self, params: serde_json::Value) -> Result<serde_json::Value> {
        let stream_id = required_string(&params, "streamId")?;
        let lines_handle = self
            .streams
            .lock()
            .await
            .get(stream_id)
            .map(|stream| stream.lines.clone())
            .ok_or_else(|| Error::Protocol(format!("unknown plugin stream: {stream_id}")))?;
        let mut receiver = lines_handle.lock().await;
        let mut lines = Vec::new();
        match receiver.recv().await {
            Some(Ok(line)) => lines.push(line),
            Some(Err(error)) => {
                drop(receiver);
                self.close_stream(stream_id).await;
                return Err(error);
            }
            None => {
                drop(receiver);
                self.close_stream(stream_id).await;
                return Ok(serde_json::json!({ "lines": [], "done": true }));
            }
        }
        // 把已就绪的行一并带走,减少往返。
        while lines.len() < 256 {
            match receiver.try_recv() {
                Ok(Ok(line)) => lines.push(line),
                Ok(Err(error)) => {
                    drop(receiver);
                    self.close_stream(stream_id).await;
                    return Err(error);
                }
                Err(_) => break,
            }
        }
        Ok(serde_json::json!({ "lines": lines, "done": false }))
    }
}

fn header_map(response: &reqwest::Response) -> std::collections::BTreeMap<String, String> {
    response
        .headers()
        .iter()
        .filter_map(|(name, value)| {
            value
                .to_str()
                .ok()
                .map(|value| (name.to_string(), value.to_string()))
        })
        .collect()
}

fn required_string<'a>(params: &'a serde_json::Value, key: &str) -> Result<&'a str> {
    params
        .get(key)
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| Error::Protocol(format!("plugin host call requires string '{key}'")))
}

#[cfg(test)]
#[path = "../tests/unit/plugin/worker.rs"]
mod tests;
