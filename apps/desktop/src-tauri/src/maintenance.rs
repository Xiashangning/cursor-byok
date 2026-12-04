//! Desktop storage-reset handoff: maintenance args, parent/child coordination,
//! one-time result access, and the local-only HTTP surface.
use std::{
    env,
    ffi::OsString,
    fs,
    future::Future,
    io,
    path::{Path, PathBuf},
    pin::Pin,
    process::{Command, ExitCode, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::{Duration, Instant},
};

use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use cursor_server::{
    config,
    maintenance::{self, record_reset_failure},
    store::{StorageResetResult, Store},
};
use serde::Deserialize;

const STORAGE_RESET_ARG: &str = "--storage-reset";
const PARENT_PID_ENV: &str = "CURSOR_BYOK_STORAGE_RESET_PARENT_PID";
const HANDOFF_ENV: &str = "CURSOR_BYOK_STORAGE_RESET_HANDOFF";
const PARENT_EXIT_TIMEOUT: Duration = Duration::from_secs(120);
const PARENT_POLL_INTERVAL: Duration = Duration::from_millis(25);

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct MaintenanceCommand {
    database: PathBuf,
    relaunch_args: Vec<OsString>,
}

/// Parses the maintenance mode flag before any desktop runtime starts.
pub(crate) fn parse_command(
    args: impl IntoIterator<Item = OsString>,
) -> std::result::Result<Option<MaintenanceCommand>, String> {
    let mut args = args.into_iter();
    let _program = args.next();
    let Some(flag) = args.next() else {
        return Ok(None);
    };
    if flag != STORAGE_RESET_ARG {
        return Ok(None);
    }
    let database = args
        .next()
        .map(PathBuf::from)
        .ok_or_else(|| format!("{STORAGE_RESET_ARG} requires a database path"))?;
    Ok(Some(MaintenanceCommand {
        database,
        relaunch_args: args.collect(),
    }))
}

/// Verifies the database is an existing direct child of the instance root and
/// rejects symlinks, in-memory names, and paths outside that root.
pub(crate) fn validate_database(database: &Path) -> std::result::Result<PathBuf, String> {
    let root = config::managed_data_dir_path().map_err(|error| error.to_string())?;
    validate_database_in_root(database, &root)
}

fn validate_database_in_root(database: &Path, root: &Path) -> std::result::Result<PathBuf, String> {
    match fs::symlink_metadata(database) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(format!(
                "storage reset database {} is a symbolic link",
                database.display()
            ))
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!(
                "cannot inspect storage reset database {}: {error}",
                database.display()
            ))
        }
    }
    config::resolve_path_database_in_root(database, root)
        .map(|resolved| resolved.path)
        .map_err(|error| error.to_string())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ParentOutcome {
    ExitedSuccessfully,
    ExitedWithFailure,
    StillRunning,
}

struct ParentHandoff {
    pid: u32,
    marker: PathBuf,
}

impl ParentHandoff {
    fn from_env() -> std::result::Result<Self, String> {
        let pid = env::var(PARENT_PID_ENV)
            .map_err(|_| format!("storage reset requires {PARENT_PID_ENV}"))?
            .parse::<u32>()
            .map_err(|error| format!("invalid {PARENT_PID_ENV}: {error}"))?;
        let marker = env::var_os(HANDOFF_ENV)
            .map(PathBuf::from)
            .ok_or_else(|| format!("storage reset requires {HANDOFF_ENV}"))?;
        Ok(Self { pid, marker })
    }
}

fn handoff_path(pid: u32) -> PathBuf {
    env::temp_dir().join(format!("cursor-byok-storage-reset-{pid}.ok"))
}

fn wait_for_parent(handoff: &ParentHandoff) -> ParentOutcome {
    wait_for_parent_with(handoff, PARENT_EXIT_TIMEOUT, process_alive)
}

fn wait_for_parent_with(
    handoff: &ParentHandoff,
    timeout: Duration,
    mut alive: impl FnMut(u32) -> bool,
) -> ParentOutcome {
    let deadline = Instant::now() + timeout;
    while alive(handoff.pid) {
        if Instant::now() >= deadline {
            return ParentOutcome::StillRunning;
        }
        std::thread::sleep(PARENT_POLL_INTERVAL);
    }
    if handoff.marker.is_file() {
        ParentOutcome::ExitedSuccessfully
    } else {
        ParentOutcome::ExitedWithFailure
    }
}

#[cfg(unix)]
fn process_alive(pid: u32) -> bool {
    let result = unsafe { libc::kill(pid as i32, 0) };
    if result == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

#[cfg(windows)]
fn process_alive(pid: u32) -> bool {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, WAIT_OBJECT_0},
        System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE},
    };
    unsafe {
        let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if handle.is_null() {
            return false;
        }
        let wait = WaitForSingleObject(handle, 0);
        CloseHandle(handle);
        wait != WAIT_OBJECT_0
    }
}

#[cfg(not(any(unix, windows)))]
fn process_alive(_pid: u32) -> bool {
    false
}

/// Spawns the same executable in maintenance mode. The child receives the
/// parent PID, the handoff marker path, and the original app arguments for the
/// normal relaunch.
pub(crate) fn launch_maintenance_child(
    database: &Path,
    relaunch_args: &[OsString],
) -> io::Result<()> {
    let executable = env::current_exe()?;
    let marker = handoff_path(std::process::id());
    match fs::remove_file(&marker) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let mut command = Command::new(executable);
    command
        .arg(STORAGE_RESET_ARG)
        .arg(database)
        .args(relaunch_args)
        .env(PARENT_PID_ENV, std::process::id().to_string())
        .env(HANDOFF_ENV, &marker)
        .stdin(Stdio::null());
    command.spawn()?;
    arm_handoff(marker);
    Ok(())
}

static PENDING_HANDOFF: Mutex<Option<PathBuf>> = Mutex::new(None);

fn arm_handoff(marker: PathBuf) {
    *PENDING_HANDOFF.lock().expect("handoff lock poisoned") = Some(marker);
}

/// Writes the success marker only after the parent's server cleanup completed.
/// A failed shutdown leaves no marker, so the child reports failure and deletes
/// nothing.
pub(crate) fn finish_parent_shutdown(success: bool) -> io::Result<()> {
    let marker = PENDING_HANDOFF
        .lock()
        .expect("handoff lock poisoned")
        .take();
    let Some(marker) = marker else {
        return Ok(());
    };
    finish_handoff(&marker, success)
}

fn finish_handoff(marker: &Path, success: bool) -> io::Result<()> {
    if success {
        fs::write(marker, b"ok")
    } else {
        match fs::remove_file(marker) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }
}

#[derive(Debug)]
struct ChildRun {
    reset: Option<std::result::Result<(), String>>,
    relaunch: Option<std::result::Result<(), String>>,
}

/// Runs the reset only after the parent exited successfully, then relaunches
/// the normal app. A failed shutdown never runs the reset; it still relaunches
/// when the parent process is gone so the user gets a working app and result.
fn run_child_steps(
    parent: ParentOutcome,
    reset: impl FnOnce() -> std::result::Result<(), String>,
    relaunch: impl FnOnce() -> std::result::Result<(), String>,
) -> ChildRun {
    match parent {
        ParentOutcome::StillRunning => ChildRun {
            reset: None,
            relaunch: None,
        },
        ParentOutcome::ExitedWithFailure => ChildRun {
            reset: None,
            relaunch: Some(relaunch()),
        },
        ParentOutcome::ExitedSuccessfully => ChildRun {
            reset: Some(reset()),
            relaunch: Some(relaunch()),
        },
    }
}

fn runtime() -> std::result::Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("cannot create the maintenance runtime: {error}"))
}

pub(crate) fn run_storage_reset(command: MaintenanceCommand) -> ExitCode {
    match run_storage_reset_inner(command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Cursor BYOK storage reset: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run_storage_reset_inner(command: MaintenanceCommand) -> std::result::Result<(), String> {
    let database = validate_database(&command.database)?;
    let handoff = ParentHandoff::from_env()?;
    let parent = wait_for_parent(&handoff);
    let runtime = runtime()?;
    match parent {
        ParentOutcome::StillRunning => {
            let message = format!(
                "the parent process {} did not exit; no data was cleared",
                handoff.pid
            );
            runtime.block_on(record_reset_failure(&database, message.clone()));
            return Err(message);
        }
        ParentOutcome::ExitedWithFailure => {
            runtime.block_on(record_reset_failure(
                &database,
                "the desktop shutdown did not complete; no data was cleared",
            ));
        }
        ParentOutcome::ExitedSuccessfully => {}
    }
    let run = run_child_steps(
        parent,
        || {
            runtime
                .block_on(maintenance::reset_offline(&database))
                .map(|_| ())
                .map_err(|error| error.to_string())
        },
        || relaunch(&command.relaunch_args),
    );
    let mut failure = None;
    if let Some(Err(error)) = &run.reset {
        failure = Some(error.clone());
    }
    if let Some(Err(error)) = &run.relaunch {
        failure = Some(match failure {
            Some(existing) => format!("{existing}; relaunch failed: {error}"),
            None => format!("relaunch failed: {error}"),
        });
    }
    match failure {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

fn relaunch(args: &[OsString]) -> std::result::Result<(), String> {
    let executable = env::current_exe().map_err(|error| error.to_string())?;
    Command::new(executable)
        .args(args)
        .stdin(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("cannot relaunch the desktop app: {error}"))
}

/// Reads and deletes the persisted one-time result on normal startup.
pub(crate) fn load_startup_result() {
    let database = match config::managed_database_path() {
        Ok(database) => database,
        Err(error) => {
            tracing::warn!(%error, "cannot resolve the database for the storage reset result");
            return;
        }
    };
    let runtime = match runtime() {
        Ok(runtime) => runtime,
        Err(error) => {
            tracing::warn!(%error, "cannot create the startup runtime");
            return;
        }
    };
    let result = runtime.block_on(async {
        let store = Store::connect(&format!("sqlite://{}", database.display())).await?;
        let result = store.take_storage_reset_result().await;
        store.pool().close().await;
        result
    });
    match result {
        Ok(Some(result)) => result_slot().set(result),
        Ok(None) => {}
        Err(error) => tracing::warn!(%error, "cannot read the storage reset result"),
    }
}

#[derive(Default)]
struct ResultSlot {
    result: Mutex<Option<StorageResetResult>>,
}

impl ResultSlot {
    fn set(&self, result: StorageResetResult) {
        *self.result.lock().expect("reset result lock poisoned") = Some(result);
    }

    fn take(&self) -> Option<StorageResetResult> {
        self.result
            .lock()
            .expect("reset result lock poisoned")
            .take()
    }
}

fn result_slot() -> &'static ResultSlot {
    static SLOT: OnceLock<ResultSlot> = OnceLock::new();
    SLOT.get_or_init(ResultSlot::default)
}

pub(crate) fn set_current_result(result: StorageResetResult) {
    result_slot().set(result);
}

pub(crate) fn take_current_result() -> Option<StorageResetResult> {
    result_slot().take()
}

#[derive(Default)]
struct ResetGate {
    claimed: AtomicBool,
}

impl ResetGate {
    fn try_claim(&self) -> bool {
        self.claimed
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    fn release(&self) {
        self.claimed.store(false, Ordering::Release);
    }
}

type ResetFuture = Pin<Box<dyn Future<Output = std::result::Result<(), String>> + Send>>;

#[derive(Clone)]
pub(crate) struct StorageResetApi {
    gate: Arc<ResetGate>,
    request: Arc<dyn Fn() -> ResetFuture + Send + Sync>,
    result: Arc<dyn Fn() -> Option<StorageResetResult> + Send + Sync>,
}

impl StorageResetApi {
    pub(crate) fn new(
        request: impl Fn() -> ResetFuture + Send + Sync + 'static,
        result: impl Fn() -> Option<StorageResetResult> + Send + Sync + 'static,
    ) -> Self {
        Self {
            gate: Arc::new(ResetGate::default()),
            request: Arc::new(request),
            result: Arc::new(result),
        }
    }
}

#[derive(Deserialize)]
struct StorageResetBody {
    #[serde(default)]
    confirm: bool,
}

async fn request_storage_reset(
    State(api): State<StorageResetApi>,
    Json(body): Json<StorageResetBody>,
) -> Response {
    if !body.confirm {
        return (
            StatusCode::BAD_REQUEST,
            "storage reset requires explicit confirm: true",
        )
            .into_response();
    }
    if !api.gate.try_claim() {
        return (
            StatusCode::CONFLICT,
            "storage reset is already being requested",
        )
            .into_response();
    }
    match (api.request)().await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => {
            api.gate.release();
            (StatusCode::INTERNAL_SERVER_ERROR, error).into_response()
        }
    }
}

async fn storage_reset_result(
    State(api): State<StorageResetApi>,
) -> Json<Option<StorageResetResult>> {
    Json((api.result)())
}

pub(crate) fn storage_reset_router(api: StorageResetApi) -> Router {
    Router::new()
        .route(
            "/__byok-api__/api/desktop/storage-reset",
            post(request_storage_reset),
        )
        .route(
            "/__byok-api__/api/desktop/storage-reset/result",
            get(storage_reset_result),
        )
        .with_state(api)
        .layer(axum::middleware::from_fn(
            cursor_server::control::require_local,
        ))
}

#[cfg(test)]
#[path = "tests/maintenance.rs"]
mod tests;
