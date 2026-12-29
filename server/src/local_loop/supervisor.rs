//! Lazy Node lifecycle supervision: preflight, spawn, handshake, reap.
//!
//! One `LocalLoop` owns at most one running lifecycle. A lifecycle starts on
//! the first accepting Local request, not at application startup. The lock
//! guard is moved into the reaper and dropped only after `child.wait()`
//! returns, so a new lifecycle can never overlap the old storage writer.

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Component, Path, PathBuf},
    process::Stdio,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use parking_lot::Mutex as SyncMutex;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::sync::mpsc::error::TrySendError;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::{mpsc, oneshot, watch, Mutex},
};
use unicode_normalization::UnicodeNormalization;
use uuid::Uuid;

use super::{
    ipc::{
        self, Completion, Direction, Frame, FrameReader, FrameType, Hello, HelloReady,
        OutboundFrame,
    },
    lease::LocalLoopLease,
    CLIENT_VERSION,
};
use crate::{local_loop::lease, node};

const STORAGE_DIR_NAME: &str = "local-loop";
const SIDECAR_FILE_NAME: &str = "local-loop.pid";
const RUNTIME_FILE: &str = "runtime.cjs";
const BRIDGE_RELATIVE: &str = "bridge/entrypoint.cjs";
const MANIFEST_RELATIVE: &str = "generated/manifest.json";
const PACKAGING_FILE: &str = "packaging.json";
const RUNTIME_MODULES: [&str; 3] = [
    "patches/resources.mjs",
    "patches/storage.mjs",
    "patches/switch.mjs",
];
const BRIDGE_FILES: [&str; 18] = [
    "background_shells.cjs",
    "client_blobs.cjs",
    "completion_receipts.cjs",
    "desktop_bridge.cjs",
    "agent_tools.cjs",
    "entrypoint.cjs",
    "transport.cjs",
    "turn.cjs",
    "inference.cjs",
    "main.cjs",
    "protocol.cjs",
    "run.cjs",
    "send_message_to_agent.cjs",
    "subagent_context.cjs",
    "sessions.cjs",
    "subagents.cjs",
    "storage.cjs",
    "switch.cjs",
];
const EOF_GRACE: Duration = Duration::from_millis(100);

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("local-loop unavailable: {0}")]
    Unavailable(String),
    #[error("shutdown-in-progress")]
    Shutdown,
    #[error(transparent)]
    Ipc(#[from] ipc::Error),
    #[error(transparent)]
    Lease(#[from] lease::Error),
    #[error("local-loop io error: {0}")]
    Io(#[from] std::io::Error),
}

impl Error {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Shutdown => "shutdown-in-progress",
            Self::Unavailable(_) | Self::Lease(_) | Self::Io(_) => "local-loop-unavailable",
            Self::Ipc(error) => error.code(),
        }
    }
}

/// Filesystem and timing inputs for one local-loop owner.
#[derive(Clone, Debug)]
pub struct Options {
    pub data_dir: PathBuf,
    /// Root of the extracted local-loop module: `bridge/` and `generated/`.
    pub assets_dir: PathBuf,
    pub handshake_timeout: Duration,
    pub write_timeout: Duration,
    pub shutdown_grace: Duration,
}

impl Options {
    pub fn new(data_dir: impl Into<PathBuf>, assets_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            assets_dir: assets_dir.into(),
            handshake_timeout: ipc::HANDSHAKE_TIMEOUT,
            write_timeout: ipc::WRITE_TIMEOUT,
            shutdown_grace: ipc::SHUTDOWN_GRACE,
        }
    }

    pub fn storage_dir(&self) -> PathBuf {
        self.data_dir.join(STORAGE_DIR_NAME)
    }

    pub fn sidecar_path(&self) -> PathBuf {
        self.data_dir.join(SIDECAR_FILE_NAME)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitReason {
    Shutdown,
    Crashed,
    ProtocolError,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Exit {
    pub code: Option<i32>,
    pub reason: ExitReason,
    /// Protocol failure code observed before the process exited.
    pub failure: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Handshaking,
    Running,
    Closing,
    Exited(Exit),
}

/// Monotonic lifecycle phase. The first terminal `Exited` wins; readers and
/// writers never overwrite it with a later failure. The recorded failure and
/// the published exit share one mutex, so a failure observed before reaping is
/// always part of `Exit.failure`.
struct Phase {
    current: SyncMutex<PhaseState>,
    notify: watch::Sender<State>,
}

struct PhaseState {
    state: State,
    failure: Option<String>,
}

impl Phase {
    fn new() -> Arc<Self> {
        let (notify, _) = watch::channel(State::Handshaking);
        Arc::new(Self {
            current: SyncMutex::new(PhaseState {
                state: State::Handshaking,
                failure: None,
            }),
            notify,
        })
    }

    fn subscribe(&self) -> watch::Receiver<State> {
        self.notify.subscribe()
    }

    fn get(&self) -> State {
        self.current.lock().state.clone()
    }

    fn failure(&self) -> Option<String> {
        self.current.lock().failure.clone()
    }

    fn set_running(&self) {
        let mut current = self.current.lock();
        if matches!(current.state, State::Handshaking) {
            current.state = State::Running;
            let _ = self.notify.send(State::Running);
        }
    }

    fn set_closing(&self) {
        let mut current = self.current.lock();
        if matches!(current.state, State::Handshaking | State::Running) {
            current.state = State::Closing;
            let _ = self.notify.send(State::Closing);
        }
    }

    /// Records the first protocol failure before the terminal exit exists.
    /// Returns `false` when `Exited` was already published; late failures are
    /// diagnostics only and cannot rewrite that exit.
    fn record_failure(&self, code: &str) -> bool {
        let mut current = self.current.lock();
        if matches!(current.state, State::Exited(_)) {
            return false;
        }
        if current.failure.is_none() {
            current.failure = Some(code.to_owned());
        }
        if matches!(current.state, State::Handshaking | State::Running) {
            current.state = State::Closing;
            let _ = self.notify.send(State::Closing);
        }
        true
    }

    /// Publishes the first terminal exit. A failure recorded before this call
    /// is part of `Exit.failure`; a failure recorded afterwards is ignored.
    fn set_exited(&self, code: Option<i32>, reason: ExitReason) {
        let mut current = self.current.lock();
        if matches!(current.state, State::Exited(_)) {
            return;
        }
        let reason = if current.failure.is_some() {
            ExitReason::ProtocolError
        } else {
            reason
        };
        let exit = Exit {
            code,
            reason,
            failure: current.failure.clone(),
        };
        current.state = State::Exited(exit.clone());
        let _ = self.notify.send(State::Exited(exit));
    }
}

fn record_failure(phase: &Phase, failure_tx: &mpsc::Sender<()>, code: &str) {
    phase.record_failure(code);
    let _ = failure_tx.try_send(());
}

/// A frame delivered to the bridge together with its inbound queue capacity.
/// The permit releases when the bridge drops the frame.
pub struct ReceivedFrame {
    pub frame: Frame,
    _permit: ipc::InboundPermit,
}

#[derive(Default)]
struct ReaderDone {
    done: AtomicBool,
    notify: tokio::sync::Notify,
}

impl ReaderDone {
    fn finish(&self) {
        self.done.store(true, Ordering::Release);
        self.notify.notify_waiters();
    }

    async fn wait(&self) {
        if self.done.load(Ordering::Acquire) {
            return;
        }
        let notified = self.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if self.done.load(Ordering::Acquire) {
            return;
        }
        notified.await;
    }
}

enum WriteCommand {
    Frame {
        wire: Vec<u8>,
        ack: oneshot::Sender<Result<(), ipc::Error>>,
    },
    CloseInput,
}

pub struct Lifecycle {
    id: String,
    pid: u32,
    phase: Arc<Phase>,
    state: watch::Receiver<State>,
    failure_tx: mpsc::Sender<()>,
    writer: mpsc::Sender<WriteCommand>,
    write_gate: Mutex<()>,
    budget: ipc::WriteBudget,
    events: Mutex<Option<mpsc::Receiver<ReceivedFrame>>>,
    responses: Arc<ipc::ResponseMap>,
    kill: mpsc::Sender<()>,
    shutdown_requested: Arc<AtomicBool>,
    shutdown_sent: AtomicBool,
    shutdown_correlation: Arc<SyncMutex<Option<u32>>>,
    shutdown_ack: Arc<SyncMutex<Option<Frame>>>,
    reader_done: Arc<ReaderDone>,
    shutdown_grace: Duration,
    write_timeout: Duration,
}

impl Lifecycle {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn state(&self) -> State {
        self.phase.get()
    }

    pub fn is_running(&self) -> bool {
        matches!(self.state(), State::Running)
    }

    fn not_running_error(&self) -> ipc::Error {
        match self.phase.get() {
            State::Closing => ipc::Error::Shutdown,
            State::Running => ipc::Error::Protocol("lifecycle-not-running"),
            State::Handshaking | State::Exited(_) => ipc::Error::Closed,
        }
    }

    fn fail(&self, code: &str) {
        record_failure(&self.phase, &self.failure_tx, code);
    }

    /// Takes the single application event stream. Handshake and shutdown
    /// control frames are handled by the supervisor and never forwarded.
    pub async fn take_events(&self) -> Option<mpsc::Receiver<ReceivedFrame>> {
        self.events.lock().await.take()
    }

    pub fn responses(&self) -> Arc<ipc::ResponseMap> {
        Arc::clone(&self.responses)
    }

    pub fn take_shutdown_ack(&self) -> Option<Frame> {
        self.shutdown_ack.lock().take()
    }

    /// Sends an application frame. Rejected once the lifecycle is closing.
    pub async fn send(&self, frame: OutboundFrame) -> Result<(), ipc::Error> {
        self.send_frame(frame, true).await
    }

    async fn send_frame(
        &self,
        frame: OutboundFrame,
        require_running: bool,
    ) -> Result<(), ipc::Error> {
        if frame.lifecycle_id() != self.id {
            return Err(ipc::Error::Protocol("lifecycle-mismatch"));
        }
        let wire = frame.encode()?;
        let permit = match self.budget.admit(wire.len()).await {
            Ok(permit) => permit,
            Err(error) => {
                self.fail(error.code());
                return Err(error);
            }
        };
        let gate = self.write_gate.lock().await;
        if require_running && !matches!(self.phase.get(), State::Running) {
            return Err(self.not_running_error());
        }
        let (ack, completed) = oneshot::channel();
        match self.writer.try_send(WriteCommand::Frame { wire, ack }) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                self.fail("ipc-backpressure-timeout");
                return Err(ipc::Error::BackpressureTimeout);
            }
            Err(TrySendError::Closed(_)) => {
                self.fail("local-loop-unavailable");
                return Err(ipc::Error::Closed);
            }
        }
        drop(gate);
        let result = match tokio::time::timeout(self.write_timeout, completed).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(ipc::Error::Closed),
            Err(_) => Err(ipc::Error::BackpressureTimeout),
        };
        drop(permit);
        if let Err(error) = &result {
            self.fail(error.code());
        }
        result
    }

    async fn send_shutdown(&self, reason: &str) -> Result<(), ipc::Error> {
        let correlation = self.responses.allocate(Direction::RustToNode)?;
        *self.shutdown_correlation.lock() = Some(correlation);
        let frame = OutboundFrame::new(FrameType::Shutdown, self.id.as_str())
            .value("correlation_id", serde_json::json!(correlation))
            .value(
                "reason",
                serde_json::json!({"code": "shutdown", "message": reason}),
            );
        let wire = frame.encode()?;
        let permit =
            match tokio::time::timeout(self.write_timeout, self.budget.admit(wire.len())).await {
                Ok(Ok(permit)) => permit,
                Ok(Err(error)) => {
                    self.fail(error.code());
                    return Err(error);
                }
                Err(_) => {
                    self.fail("ipc-backpressure-timeout");
                    return Err(ipc::Error::BackpressureTimeout);
                }
            };
        let gate = self.write_gate.lock().await;
        self.phase.set_closing();
        let (ack, completed) = oneshot::channel();
        match self.writer.try_send(WriteCommand::Frame { wire, ack }) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                self.fail("ipc-backpressure-timeout");
                return Err(ipc::Error::BackpressureTimeout);
            }
            Err(TrySendError::Closed(_)) => {
                self.fail("local-loop-unavailable");
                return Err(ipc::Error::Closed);
            }
        }
        drop(gate);
        let result = match tokio::time::timeout(self.write_timeout, completed).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(ipc::Error::Closed),
            Err(_) => Err(ipc::Error::BackpressureTimeout),
        };
        drop(permit);
        if let Err(error) = &result {
            self.fail(error.code());
        }
        result
    }

    /// Closes the child's stdin at a complete frame boundary. The bridge treats
    /// EOF as a normal close request: stop new work, cancel active tasks, exit.
    pub async fn close_input(&self) {
        self.shutdown_requested.store(true, Ordering::SeqCst);
        let _gate = self.write_gate.lock().await;
        self.phase.set_closing();
        let _ = self.writer.try_send(WriteCommand::CloseInput);
    }

    pub async fn wait_exit(&self) -> Exit {
        let mut state = self.state.clone();
        loop {
            if let State::Exited(exit) = &*state.borrow() {
                return exit.clone();
            }
            if state.changed().await.is_err() {
                if let State::Exited(exit) = self.phase.get() {
                    return exit;
                }
                return Exit {
                    code: None,
                    reason: ExitReason::Crashed,
                    failure: Some("local-loop-unavailable".into()),
                };
            }
        }
    }

    /// Graceful close: reject new work, send `shutdown`, wait for the child to
    /// exit, and let the reaper drop the lock guard after `wait()`.
    pub async fn shutdown(&self, reason: &str) -> Result<Exit, ipc::Error> {
        if let State::Exited(exit) = self.phase.get() {
            return Ok(exit);
        }
        self.shutdown_requested.store(true, Ordering::SeqCst);
        if !self.shutdown_sent.swap(true, Ordering::AcqRel) {
            let _ = self.send_shutdown(reason).await;
        }
        let result = match tokio::time::timeout(self.shutdown_grace, self.wait_exit()).await {
            Ok(exit) => Ok(exit),
            Err(_) => {
                self.close_input().await;
                match tokio::time::timeout(self.shutdown_grace, self.wait_exit()).await {
                    Ok(exit) => Ok(exit),
                    Err(_) => {
                        self.kill();
                        match tokio::time::timeout(self.shutdown_grace, self.wait_exit()).await {
                            Ok(exit) => Ok(exit),
                            Err(_) => Err(ipc::Error::Closed),
                        }
                    }
                }
            }
        };
        if result.is_ok() {
            let _ = tokio::time::timeout(self.shutdown_grace, self.reader_done.wait()).await;
        }
        result
    }

    fn kill(&self) {
        let _ = self.kill.try_send(());
    }
}

struct Inner {
    options: Options,
    lifecycle: Mutex<Option<Arc<Lifecycle>>>,
    shutting_down: AtomicBool,
}

/// The single Rust owner of the Node bridge process.
#[derive(Clone)]
pub struct LocalLoop {
    inner: Arc<Inner>,
}

impl LocalLoop {
    pub fn new(options: Options) -> Self {
        Self {
            inner: Arc::new(Inner {
                options,
                lifecycle: Mutex::new(None),
                shutting_down: AtomicBool::new(false),
            }),
        }
    }

    pub fn options(&self) -> &Options {
        &self.inner.options
    }

    /// Returns the running lifecycle, creating one if this is the first Local
    /// request or the previous lifecycle has exited.
    pub async fn ensure_running(
        &self,
        model_catalog_version: &str,
    ) -> Result<Arc<Lifecycle>, Error> {
        let mut slot = self.inner.lifecycle.lock().await;
        if self.inner.shutting_down.load(Ordering::Acquire) {
            return Err(Error::Shutdown);
        }
        if let Some(existing) = slot.as_ref() {
            if existing.is_running() {
                return Ok(Arc::clone(existing));
            }
            let existing = Arc::clone(existing);
            let _ = existing.shutdown("lifecycle-ended").await;
            *slot = None;
        }
        let options = self.inner.options.clone();
        let preflight = tokio::task::spawn_blocking(move || preflight(&options))
            .await
            .map_err(|error| Error::Unavailable(format!("local-loop preflight task: {error}")))??;
        let lifecycle = spawn(
            &self.inner.options,
            preflight,
            model_catalog_version.to_owned(),
        )
        .await?;
        *slot = Some(Arc::clone(&lifecycle));
        Ok(lifecycle)
    }

    pub async fn current(&self) -> Option<Arc<Lifecycle>> {
        self.inner.lifecycle.lock().await.clone()
    }

    /// Final close. The Node process is reaped and the lock released before
    /// this returns; later `ensure_running` calls fail explicitly.
    pub async fn shutdown(&self) -> Result<(), Error> {
        let current = {
            let mut slot = self.inner.lifecycle.lock().await;
            self.inner.shutting_down.store(true, Ordering::Release);
            slot.take()
        };
        if let Some(lifecycle) = current {
            lifecycle.shutdown("shutdown").await?;
        }
        Ok(())
    }
}

#[derive(Debug)]
struct Assets {
    bridge: PathBuf,
    target: String,
    runtime_sha256: String,
    manifest_sha256: String,
    storage_dir: String,
    data_dir: String,
}

struct Preflight {
    node: PathBuf,
    bridge: PathBuf,
    target: String,
    runtime_sha256: String,
    manifest_sha256: String,
    storage_dir: String,
    data_dir: String,
}

fn preflight(options: &Options) -> Result<Preflight, Error> {
    let assets = inspect_assets(options)?;
    Ok(Preflight {
        node: node::resolve().map_err(Error::Unavailable)?,
        bridge: assets.bridge,
        target: assets.target,
        runtime_sha256: assets.runtime_sha256,
        manifest_sha256: assets.manifest_sha256,
        storage_dir: assets.storage_dir,
        data_dir: assets.data_dir,
    })
}

fn inspect_assets(options: &Options) -> Result<Assets, Error> {
    let target = super::local_target().ok_or_else(|| {
        Error::Unavailable(format!(
            "no pinned local-loop target for {}/{}",
            std::env::consts::OS,
            std::env::consts::ARCH
        ))
    })?;
    let generated = options.assets_dir.join("generated");
    let manifest_path = options.assets_dir.join(MANIFEST_RELATIVE);
    let manifest_bytes = fs::read(&manifest_path).map_err(|error| {
        Error::Unavailable(format!(
            "cannot read local-loop manifest {}: {error}",
            manifest_path.display()
        ))
    })?;
    let manifest: GeneratedManifest = serde_json::from_slice(&manifest_bytes).map_err(|error| {
        Error::Unavailable(format!(
            "invalid local-loop manifest {}: {error}",
            manifest_path.display()
        ))
    })?;
    if manifest.client_version != CLIENT_VERSION {
        return Err(Error::Unavailable(format!(
            "local-loop manifest client version {} does not match {CLIENT_VERSION}",
            manifest.client_version
        )));
    }
    if manifest.target != target {
        return Err(Error::Unavailable(format!(
            "local-loop manifest target {} does not match {target}",
            manifest.target
        )));
    }
    if manifest.source_patches.is_empty() {
        return Err(Error::Unavailable(
            "local-loop manifest has no source patches".into(),
        ));
    }
    let mut runtime_sha256 = None;
    let mut native = false;
    for record in &manifest.files {
        let path = relative_path(&generated, &record.path)?;
        let contents = fs::read(&path).map_err(|error| {
            Error::Unavailable(format!(
                "cannot read local-loop asset {}: {error}",
                path.display()
            ))
        })?;
        if record.bytes.is_some_and(|bytes| bytes != contents.len()) {
            return Err(Error::Unavailable(format!(
                "local-loop asset {} has the wrong size",
                record.path
            )));
        }
        let hash = hex::encode(Sha256::digest(&contents));
        if hash != record.sha256 {
            return Err(Error::Unavailable(format!(
                "local-loop asset {} hash mismatch",
                record.path
            )));
        }
        if record.path == RUNTIME_FILE {
            runtime_sha256 = Some(hash);
        }
        if record.path.ends_with(".node") {
            native = true;
        }
    }
    let Some(runtime_sha256) = runtime_sha256 else {
        return Err(Error::Unavailable(
            "local-loop manifest does not list runtime.cjs".into(),
        ));
    };
    if !native {
        return Err(Error::Unavailable(
            "local-loop manifest does not list a native .node asset".into(),
        ));
    }
    let manifest_sha256 = hex::encode(Sha256::digest(&manifest_bytes));
    for patch in &manifest.source_patches {
        let path = relative_path(&options.assets_dir, &patch.path)?;
        let contents = fs::read(&path).map_err(|error| {
            Error::Unavailable(format!(
                "cannot read local-loop patch {}: {error}",
                path.display()
            ))
        })?;
        let hash = hex::encode(Sha256::digest(&contents));
        if hash != patch.sha256 {
            return Err(Error::Unavailable(format!(
                "local-loop patch {} hash mismatch",
                patch.path
            )));
        }
    }
    inspect_runtime_modules(
        options,
        &manifest,
        &manifest_sha256,
        packaged_assets(options),
    )?;
    let bridge = options.assets_dir.join(BRIDGE_RELATIVE);
    if !bridge.is_file() {
        return Err(Error::Unavailable(format!(
            "local-loop bridge {} is missing",
            bridge.display()
        )));
    }
    let storage_dir = options
        .storage_dir()
        .to_str()
        .ok_or_else(|| Error::Unavailable("local-loop storage path is not UTF-8".into()))?
        .to_owned();
    let data_dir = options
        .data_dir
        .to_str()
        .ok_or_else(|| Error::Unavailable("local-loop data path is not UTF-8".into()))?
        .to_owned();
    Ok(Assets {
        bridge,
        target: target.to_owned(),
        runtime_sha256,
        manifest_sha256,
        storage_dir,
        data_dir,
    })
}

/// True when `assets_dir` is the directory injected by `set_packaged_dir`.
fn packaged_assets(options: &Options) -> bool {
    super::PACKAGED
        .get()
        .and_then(|value| value.as_ref())
        .is_some_and(|path| path == &options.assets_dir)
}

/// Runtime modules required by bridge/transport.cjs, bridge/storage.cjs and
/// bridge/switch.cjs.
///
/// A packaged asset root also carries `packaging.json`, the staging record
/// written by `fetch-local-loop-assets.mjs`. Packaged preflight requires the
/// exact local-loop record set, unique path/content identities, and matching
/// bytes and SHA-256 for every recorded file. The development tree has no
/// `packaging.json`, so it only proves that all three runtime modules exist.
/// These are internal-consistency checks, not repository-source provenance:
/// staging and release verification own source comparison. A packaged root
/// without `packaging.json` fails instead of falling back to dev checks.
fn inspect_runtime_modules(
    options: &Options,
    manifest: &GeneratedManifest,
    manifest_sha256: &str,
    packaged: bool,
) -> Result<(), Error> {
    for module in RUNTIME_MODULES {
        let path = relative_path(&options.assets_dir, module)?;
        if !path.is_file() {
            return Err(Error::Unavailable(format!(
                "local-loop runtime module {module} is missing"
            )));
        }
    }
    let packaging_path = options.assets_dir.join(PACKAGING_FILE);
    if !packaging_path.exists() {
        if packaged {
            return Err(Error::Unavailable(
                "packaged local-loop assets are missing packaging.json".into(),
            ));
        }
        return Ok(());
    }
    let packaging_bytes = fs::read(&packaging_path).map_err(|error| {
        Error::Unavailable(format!(
            "cannot read local-loop packaging {}: {error}",
            packaging_path.display()
        ))
    })?;
    let packaging: PackagingRecord = serde_json::from_slice(&packaging_bytes).map_err(|error| {
        Error::Unavailable(format!(
            "invalid local-loop packaging {}: {error}",
            packaging_path.display()
        ))
    })?;
    if packaging.local_loop.manifest_sha256 != manifest_sha256 {
        return Err(Error::Unavailable(
            "local-loop packaging manifest hash does not match generated/manifest.json".into(),
        ));
    }

    let mut expected = Vec::new();
    expected.extend(
        manifest
            .files
            .iter()
            .map(|record| format!("generated/{}", record.path)),
    );
    expected.push(MANIFEST_RELATIVE.to_owned());
    expected.extend(
        manifest
            .source_patches
            .iter()
            .map(|patch| patch.path.clone()),
    );
    expected.extend(RUNTIME_MODULES.map(str::to_owned));
    expected.push("index.cjs".to_owned());
    expected.extend(BRIDGE_FILES.map(|file| format!("bridge/{file}")));
    expected.sort();
    let expected_set: HashSet<&str> = expected.iter().map(String::as_str).collect();
    if expected_set.len() != expected.len() {
        return Err(Error::Unavailable(
            "local-loop manifest and runtime allowlist contain a duplicate path".into(),
        ));
    }

    let case_insensitive = manifest.target.starts_with("darwin-");
    let mut path_identities = HashMap::new();
    let mut content_identities = HashMap::new();
    for record in &packaging.local_loop.files {
        if record.path.contains('\\')
            || record.path.starts_with('/')
            || record
                .path
                .split('/')
                .any(|part| part.is_empty() || part == "." || part == "..")
        {
            return Err(Error::Unavailable(format!(
                "unsafe local-loop packaging path: {}",
                record.path
            )));
        }
        let identity = if case_insensitive {
            record.path.nfd().collect::<String>().to_lowercase()
        } else {
            record.path.clone()
        };
        if let Some(first) = path_identities.insert(identity, record.path.as_str()) {
            if first == record.path && RUNTIME_MODULES.contains(&record.path.as_str()) {
                return Err(Error::Unavailable(format!(
                    "local-loop packaging lists runtime module {} more than once",
                    record.path
                )));
            }
            return Err(Error::Unavailable(format!(
                "duplicate or conflicting local-loop packaging path identity: {first} and {}",
                record.path
            )));
        }
        let content = (record.bytes, record.sha256.as_str());
        if let Some(first) = content_identities.insert(content, record.path.as_str()) {
            return Err(Error::Unavailable(format!(
                "duplicate local-loop packaging content identity: {first} and {}",
                record.path
            )));
        }
    }

    for path in &expected {
        if !packaging
            .local_loop
            .files
            .iter()
            .any(|record| &record.path == path)
        {
            if RUNTIME_MODULES.contains(&path.as_str()) {
                return Err(Error::Unavailable(format!(
                    "local-loop packaging does not list runtime module {path}"
                )));
            }
            return Err(Error::Unavailable(format!(
                "local-loop packaging records do not list {path}"
            )));
        }
    }
    if packaging.local_loop.files.len() != expected.len()
        || packaging
            .local_loop
            .files
            .iter()
            .any(|record| !expected_set.contains(record.path.as_str()))
    {
        return Err(Error::Unavailable(format!(
            "local-loop packaging records do not match the exact {}-file allowlist",
            expected.len()
        )));
    }

    for record in &packaging.local_loop.files {
        let path = relative_path(&options.assets_dir, &record.path)?;
        let contents = fs::read(&path).map_err(|error| {
            Error::Unavailable(format!(
                "cannot read packaged local-loop asset {}: {error}",
                record.path
            ))
        })?;
        if record.bytes != Some(contents.len()) {
            return Err(Error::Unavailable(format!(
                "packaged local-loop asset {} has the wrong size",
                record.path
            )));
        }
        if hex::encode(Sha256::digest(&contents)) != record.sha256 {
            if RUNTIME_MODULES.contains(&record.path.as_str()) {
                return Err(Error::Unavailable(format!(
                    "local-loop runtime module {} hash mismatch",
                    record.path
                )));
            }
            return Err(Error::Unavailable(format!(
                "packaged local-loop asset {} hash mismatch",
                record.path
            )));
        }
    }
    Ok(())
}

fn relative_path(root: &Path, relative: &str) -> Result<PathBuf, Error> {
    let path = Path::new(relative);
    if path.is_absolute()
        || path
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(Error::Unavailable(format!(
            "unsafe local-loop manifest path: {relative}"
        )));
    }
    Ok(root.join(path))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GeneratedManifest {
    client_version: String,
    target: String,
    #[serde(default)]
    files: Vec<FileRecord>,
    #[serde(default)]
    source_patches: Vec<PatchRecord>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PackagingRecord {
    local_loop: LocalLoopRecord,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LocalLoopRecord {
    manifest_sha256: String,
    #[serde(default)]
    files: Vec<FileRecord>,
}

#[derive(Deserialize)]
struct FileRecord {
    path: String,
    #[serde(default)]
    bytes: Option<usize>,
    sha256: String,
}

#[derive(Deserialize)]
struct PatchRecord {
    path: String,
    sha256: String,
}

async fn write_stdin(
    mut stdin: ChildStdin,
    mut commands: mpsc::Receiver<WriteCommand>,
    phase: Arc<Phase>,
    failure_tx: mpsc::Sender<()>,
    write_timeout: Duration,
) {
    while let Some(command) = commands.recv().await {
        match command {
            WriteCommand::Frame { wire, ack } => {
                let result = tokio::time::timeout(write_timeout, async {
                    stdin.write_all(&wire).await?;
                    stdin.flush().await?;
                    Ok::<_, std::io::Error>(())
                })
                .await;
                let result = match result {
                    Ok(Ok(())) => Ok(()),
                    Ok(Err(_)) => Err(ipc::Error::Eof),
                    Err(_) => Err(ipc::Error::BackpressureTimeout),
                };
                if let Err(error) = &result {
                    let code = match error {
                        ipc::Error::BackpressureTimeout => "ipc-backpressure-timeout",
                        ipc::Error::Eof | ipc::Error::HalfFrame | ipc::Error::Io(_) => "ipc-eof",
                        _ => "local-loop-unavailable",
                    };
                    record_failure(&phase, &failure_tx, code);
                    let _ = ack.send(Err(error.clone()));
                    return;
                }
                let _ = ack.send(Ok(()));
            }
            WriteCommand::CloseInput => return,
        }
    }
}

async fn spawn(
    options: &Options,
    preflight: Preflight,
    model_catalog_version: String,
) -> Result<Arc<Lifecycle>, Error> {
    let lease = LocalLoopLease::acquire(&options.data_dir)?;
    fs::create_dir_all(options.storage_dir())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(options.storage_dir(), fs::Permissions::from_mode(0o700))?;
    }

    let mut command = Command::new(&preflight.node);
    command
        .arg(&preflight.bridge)
        .env(lease::CHILD_LOCK_FD_ENV, lease::CHILD_LOCK_FD.to_string())
        .env(lease::CHILD_LOCK_PATH_ENV, lease.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    lease.configure_child(command.as_std_mut())?;
    let mut child = command.spawn().map_err(|error| {
        Error::Unavailable(format!(
            "cannot start local-loop Node {}: {error}",
            preflight.node.display()
        ))
    })?;
    let pid = child
        .id()
        .ok_or_else(|| Error::Unavailable("local-loop Node has no process id".into()))?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| Error::Unavailable("local-loop Node stdin is unavailable".into()))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| Error::Unavailable("local-loop Node stdout is unavailable".into()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| Error::Unavailable("local-loop Node stderr is unavailable".into()))?;

    let id = Uuid::new_v4().to_string();
    let phase = Phase::new();
    let state = phase.subscribe();
    let (events_tx, events_rx) = mpsc::channel(ipc::QUEUE_MAX_FRAMES);
    let (kill_tx, kill_rx) = mpsc::channel(1);
    let (failure_tx, failure_rx) = mpsc::channel(1);
    let (writer_tx, writer_rx) = mpsc::channel(ipc::QUEUE_MAX_FRAMES);
    let shutdown_requested = Arc::new(AtomicBool::new(false));
    let shutdown_correlation = Arc::new(SyncMutex::new(None));
    let shutdown_ack = Arc::new(SyncMutex::new(None));
    let reader_done = Arc::new(ReaderDone::default());
    let responses = Arc::new(ipc::ResponseMap::default());

    let expected = Hello {
        client_version: CLIENT_VERSION.to_owned(),
        target: preflight.target.clone(),
        storage_dir: preflight.storage_dir.clone(),
        data_dir: preflight.data_dir.clone(),
        model_catalog_version,
        node_version: node::version().to_owned(),
        runtime_sha256: preflight.runtime_sha256.clone(),
        manifest_sha256: preflight.manifest_sha256.clone(),
    };

    let _writer = tokio::spawn(write_stdin(
        stdin,
        writer_rx,
        Arc::clone(&phase),
        failure_tx.clone(),
        options.write_timeout,
    ));
    let _reader = tokio::spawn(read_stdout(
        stdout,
        ReaderConfig {
            lifecycle_id: id.clone(),
            expected: expected.clone(),
            state: state.clone(),
            phase: Arc::clone(&phase),
            failure_tx: failure_tx.clone(),
            events: events_tx,
            inbound: ipc::InboundBudget::standard(),
            responses: Arc::clone(&responses),
            shutdown_requested: Arc::clone(&shutdown_requested),
            shutdown_correlation: Arc::clone(&shutdown_correlation),
            shutdown_ack: Arc::clone(&shutdown_ack),
            reader_done: Arc::clone(&reader_done),
        },
    ));
    let _stderr = tokio::spawn(read_stderr(stderr));
    let _monitor = tokio::spawn(monitor(MonitorConfig {
        child,
        lease,
        phase: Arc::clone(&phase),
        kill: kill_rx,
        failure_rx,
        shutdown_requested: Arc::clone(&shutdown_requested),
        sidecar: options.sidecar_path(),
        lifecycle_id: id.clone(),
        started_at_ms: now_ms(),
    }));

    let lifecycle = Arc::new(Lifecycle {
        id: id.clone(),
        pid,
        phase: Arc::clone(&phase),
        state: state.clone(),
        failure_tx,
        writer: writer_tx,
        write_gate: Mutex::new(()),
        budget: ipc::WriteBudget::standard(),
        events: Mutex::new(Some(events_rx)),
        responses,
        kill: kill_tx,
        shutdown_requested,
        shutdown_sent: AtomicBool::new(false),
        shutdown_correlation,
        shutdown_ack,
        reader_done,
        shutdown_grace: options.shutdown_grace,
        write_timeout: options.write_timeout,
    });

    let hello = expected.write(OutboundFrame::new(FrameType::Hello, id.as_str()));
    if let Err(error) = lifecycle.send_frame(hello, false).await {
        lifecycle.fail(error.code());
        lifecycle.kill();
        let _ = tokio::time::timeout(options.shutdown_grace, lifecycle.wait_exit()).await;
        return Err(Error::Ipc(error));
    }
    let handshake_failure = Arc::clone(&lifecycle.phase);
    let mut observed = state;
    let handshake = tokio::time::timeout(options.handshake_timeout, async {
        loop {
            match observed.borrow().clone() {
                State::Running => return Ok(()),
                State::Closing => {
                    let code = handshake_failure.failure();
                    return Err(match code {
                        Some(code) => Error::Unavailable(code),
                        None => Error::Shutdown,
                    });
                }
                State::Exited(exit) => {
                    return Err(Error::Unavailable(
                        exit.failure
                            .unwrap_or_else(|| "local-loop-unavailable".into()),
                    ))
                }
                State::Handshaking => {}
            }
            if observed.changed().await.is_err() {
                return Err(Error::Unavailable(
                    "local-loop state channel closed during handshake".into(),
                ));
            }
        }
    })
    .await;
    match handshake {
        Ok(Ok(())) => Ok(lifecycle),
        Ok(Err(error)) => {
            if !matches!(error, Error::Shutdown) {
                lifecycle.fail(error.code());
            }
            lifecycle.kill();
            let _ = tokio::time::timeout(options.shutdown_grace, lifecycle.wait_exit()).await;
            Err(error)
        }
        Err(_) => {
            lifecycle.fail("local-loop-unavailable");
            lifecycle.kill();
            let _ = tokio::time::timeout(options.shutdown_grace, lifecycle.wait_exit()).await;
            Err(Error::Unavailable("local-loop handshake timed out".into()))
        }
    }
}

struct ReaderConfig {
    lifecycle_id: String,
    expected: Hello,
    state: watch::Receiver<State>,
    phase: Arc<Phase>,
    failure_tx: mpsc::Sender<()>,
    events: mpsc::Sender<ReceivedFrame>,
    inbound: ipc::InboundBudget,
    responses: Arc<ipc::ResponseMap>,
    shutdown_requested: Arc<AtomicBool>,
    shutdown_correlation: Arc<SyncMutex<Option<u32>>>,
    shutdown_ack: Arc<SyncMutex<Option<Frame>>>,
    reader_done: Arc<ReaderDone>,
}

async fn read_stdout(stdout: ChildStdout, config: ReaderConfig) {
    let done = Arc::clone(&config.reader_done);
    read_stdout_inner(stdout, config).await;
    done.finish();
}

async fn read_stdout_inner(stdout: ChildStdout, config: ReaderConfig) {
    let mut reader = FrameReader::new(stdout);
    let mut handshake = ipc::Handshake::default();
    loop {
        let frame = match ipc::read_node_frame(&mut reader).await {
            Ok(frame) => frame,
            Err(ipc::Error::Eof) => {
                if config.shutdown_requested.load(Ordering::Acquire) {
                    return;
                }
                let mut state = config.state.clone();
                if tokio::time::timeout(EOF_GRACE, wait_exited(&mut state))
                    .await
                    .is_err()
                {
                    record_failure(&config.phase, &config.failure_tx, "ipc-eof");
                }
                return;
            }
            Err(ipc::Error::UnknownFrame) if handshake.running() => {
                tracing::debug!(
                    target: "cursor_server::local_loop",
                    "dropping an unknown local-loop frame"
                );
                continue;
            }
            Err(error) => {
                record_failure(&config.phase, &config.failure_tx, error.code());
                return;
            }
        };
        if frame.lifecycle_id() != config.lifecycle_id {
            if handshake.running() {
                tracing::debug!(
                    target: "cursor_server::local_loop",
                    lifecycle_id = frame.lifecycle_id(),
                    "dropping a frame from another local-loop lifecycle"
                );
                continue;
            }
            record_failure(&config.phase, &config.failure_tx, "lifecycle-mismatch");
            return;
        }
        if !handshake.running() {
            if frame.kind() == FrameType::Error {
                let code = frame
                    .bridge_error()
                    .map(|error| error.code)
                    .unwrap_or_else(|| "local-loop-unavailable".into());
                record_failure(&config.phase, &config.failure_tx, &code);
                return;
            }
            if let Err(error) = handshake.accept(frame.kind()) {
                record_failure(&config.phase, &config.failure_tx, error.code());
                return;
            }
            match HelloReady::from_frame(&frame) {
                Ok(ready)
                    if ready.client_version == config.expected.client_version
                        && ready.target == config.expected.target
                        && ready.manifest_sha256 == config.expected.manifest_sha256 =>
                {
                    config.phase.set_running();
                }
                Ok(_) => {
                    record_failure(&config.phase, &config.failure_tx, "local-loop-unavailable");
                    return;
                }
                Err(error) => {
                    record_failure(&config.phase, &config.failure_tx, error.code());
                    return;
                }
            }
            continue;
        }
        match frame.kind() {
            FrameType::Hello | FrameType::HelloReady => {
                record_failure(&config.phase, &config.failure_tx, "protocol-error");
                return;
            }
            FrameType::ShutdownAck => {
                if !config.shutdown_requested.load(Ordering::Acquire) {
                    record_failure(&config.phase, &config.failure_tx, "protocol-error");
                    return;
                }
                let Some(response_to) = frame.u64("response_to") else {
                    record_failure(&config.phase, &config.failure_tx, "protocol-error");
                    return;
                };
                let expected = *config.shutdown_correlation.lock();
                if expected != Some(response_to as u32) {
                    record_failure(&config.phase, &config.failure_tx, "protocol-error");
                    return;
                }
                match config
                    .responses
                    .complete(Direction::RustToNode, response_to as u32)
                {
                    Completion::Complete => {
                        *config.shutdown_ack.lock() = Some(frame);
                    }
                    Completion::Stale | Completion::Unknown => {
                        record_failure(&config.phase, &config.failure_tx, "unknown-response-id");
                        return;
                    }
                }
                continue;
            }
            _ => {}
        }
        if let Some(response_to) = frame.u64("response_to") {
            match config
                .responses
                .complete(Direction::RustToNode, response_to as u32)
            {
                Completion::Complete => {}
                Completion::Stale => {
                    if frame.kind() != FrameType::TurnAdmission {
                        tracing::debug!(
                            target: "cursor_server::local_loop",
                            response_to,
                            "dropping a late local-loop response"
                        );
                        continue;
                    }
                }
                Completion::Unknown => {
                    record_failure(&config.phase, &config.failure_tx, "unknown-response-id");
                    return;
                }
            }
        } else if frame.kind() == FrameType::Error {
            if let Some(correlation) = frame
                .u64("correlation_id")
                .and_then(|id| u32::try_from(id).ok())
            {
                match config
                    .responses
                    .complete(Direction::RustToNode, correlation)
                {
                    Completion::Complete | Completion::Stale => {}
                    Completion::Unknown => {
                        tracing::debug!(
                            target: "cursor_server::local_loop",
                            correlation,
                            "correlated control error has no live response id"
                        );
                    }
                }
            }
        }
        let permit = match config.inbound.admit(frame.wire_bytes()).await {
            Ok(permit) => permit,
            Err(_) => return,
        };
        if config
            .events
            .send(ReceivedFrame {
                frame,
                _permit: permit,
            })
            .await
            .is_err()
        {
            record_failure(&config.phase, &config.failure_tx, "local-loop-unavailable");
            return;
        }
    }
}

async fn wait_exited(state: &mut watch::Receiver<State>) {
    loop {
        if matches!(&*state.borrow(), State::Exited(_)) {
            return;
        }
        if state.changed().await.is_err() {
            return;
        }
    }
}

async fn read_stderr(stderr: tokio::process::ChildStderr) {
    let mut lines = BufReader::new(stderr).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        tracing::info!(target: "cursor_server::local_loop", "{line}");
    }
}

struct MonitorConfig {
    child: Child,
    lease: LocalLoopLease,
    phase: Arc<Phase>,
    kill: mpsc::Receiver<()>,
    failure_rx: mpsc::Receiver<()>,
    shutdown_requested: Arc<AtomicBool>,
    sidecar: PathBuf,
    lifecycle_id: String,
    started_at_ms: u64,
}

async fn monitor(mut config: MonitorConfig) {
    write_sidecar(
        &config.sidecar,
        &config.lifecycle_id,
        config.child.id().unwrap_or(0),
        config.started_at_ms,
    );
    let mut kill = config.kill;
    let mut failure_rx = config.failure_rx;
    let mut failure_open = true;
    let status = loop {
        tokio::select! {
            status = config.child.wait() => break status,
            _ = kill.recv() => {
                let _ = config.child.start_kill();
                break config.child.wait().await;
            }
            signal = failure_rx.recv(), if failure_open => {
                if signal.is_some() {
                    let _ = config.child.start_kill();
                    break config.child.wait().await;
                }
                failure_open = false;
            }
        }
    };
    // Reap first: the storage lock stays held until `wait()` has returned.
    drop(config.lease);
    remove_sidecar(&config.sidecar);
    let succeeded = status.as_ref().is_ok_and(std::process::ExitStatus::success);
    let reason = if config.shutdown_requested.load(Ordering::Acquire) && succeeded {
        ExitReason::Shutdown
    } else {
        ExitReason::Crashed
    };
    // `set_exited` reads the failure under the same mutex it publishes under,
    // so every failure recorded before the exit is part of `Exit.failure`.
    config
        .phase
        .set_exited(status.ok().and_then(|status| status.code()), reason);
}

#[derive(serde::Serialize)]
struct Sidecar<'a> {
    pid: u32,
    lifecycle_id: &'a str,
    started_at_ms: u64,
}

fn write_sidecar(path: &Path, lifecycle_id: &str, pid: u32, started_at_ms: u64) {
    let record = Sidecar {
        pid,
        lifecycle_id,
        started_at_ms,
    };
    match serde_json::to_vec(&record)
        .map_err(std::io::Error::other)
        .and_then(|bytes| fs::write(path, bytes))
    {
        Ok(()) => {}
        Err(error) => tracing::warn!(
            target: "cursor_server::local_loop",
            path = %path.display(),
            %error,
            "failed to write local-loop diagnostic sidecar"
        ),
    }
}

fn remove_sidecar(path: &Path) {
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => tracing::warn!(
            target: "cursor_server::local_loop",
            path = %path.display(),
            %error,
            "failed to remove local-loop diagnostic sidecar"
        ),
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
#[path = "../tests/unit/local_loop/supervisor.rs"]
mod tests;
