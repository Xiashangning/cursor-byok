//! The only offline reset entry point.
//!
//! Reset composes both process leases, a whole-batch physical worktree
//! preflight, Cursor settings restoration, one controlled data-root cleanup
//! list, and the provider-only Store reset. A live server holds the database
//! lease; an orphaned Node bridge holds the local-loop lease. Neither case
//! deletes anything.

use std::{
    fmt::Display,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use walkdir::WalkDir;

use crate::{
    lease::DatabaseLease,
    local_app::CursorHarness,
    local_loop::lease::LocalLoopLease,
    store::{DatabaseCleanup, StorageResetResult, StorageResetStatus, Store},
    worktree::WorktreeManager,
    Error, Result,
};

/// The one data-root allowlist shared by reset statistics and reset deletion.
/// Cursor's own directories (`plugins`, `ca`, `ca.previous-*`, database and
/// lock files) are intentionally absent.
const RESET_TARGETS: [(&str, ResetTargetKind); 8] = [
    ("local-loop", ResetTargetKind::Directory),
    ("local-loop.pid", ResetTargetKind::File),
    ("service.runtime.json", ResetTargetKind::File),
    ("cursor-state.vscdb", ResetTargetKind::File),
    ("cache", ResetTargetKind::Directory),
    ("rules", ResetTargetKind::Directory),
    ("remote-ssh", ResetTargetKind::Directory),
    ("logs", ResetTargetKind::Directory),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResetTargetKind {
    Directory,
    File,
}

#[derive(Debug)]
pub struct ResetReport {
    pub worktrees_removed: usize,
    pub files_freed: u64,
    pub database: DatabaseCleanup,
}

/// Runs offline reset with independent direct SSH channels for Remote rows.
/// The two process leases exclude every server/Node child Bidi lifecycle.
pub async fn reset_offline(database_path: &Path) -> Result<ResetReport> {
    reset_offline_inner(database_path, None).await
}

/// Test entry that redirects Cursor settings to an isolated file instead of
/// the real user profile. Production always uses [`reset_offline`].
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub async fn reset_offline_with_settings_path(
    database_path: &Path,
    settings_path: &Path,
) -> Result<ResetReport> {
    reset_offline_inner(database_path, Some(settings_path)).await
}

async fn reset_offline_inner(
    database_path: &Path,
    settings_path: Option<&Path>,
) -> Result<ResetReport> {
    match reset_offline_attempt(database_path, settings_path).await {
        Ok(report) => Ok(report),
        Err(error) => {
            // Never follow a rejected database identity just to persist a
            // result (for example a symlink before the lease boundary).
            if require_existing_database(database_path).is_ok() {
                record_reset_failure(database_path, error.to_string()).await;
            }
            Err(error)
        }
    }
}

async fn reset_offline_attempt(
    database_path: &Path,
    settings_path: Option<&Path>,
) -> Result<ResetReport> {
    require_existing_database(database_path).map_err(|error| stage("preflight", error))?;
    let database_lease = DatabaseLease::acquire_path(database_path)
        .map_err(|error| stage("database lease", error))?;
    let database = database_lease.database_path().to_path_buf();
    let data_dir = database
        .parent()
        .ok_or_else(|| Error::Config("database has no instance data root".into()))?
        .to_path_buf();
    let _local_loop_lease = LocalLoopLease::acquire(&data_dir).map_err(|error| {
        stage(
            "local-loop lease",
            format!(
                "offline reset requires the local-loop lock under {}; stop the app and any orphaned Node bridge: {error}",
                data_dir.display()
            ),
        )
    })?;
    // Every controlled path is proved safe before the first physical or
    // business deletion.
    let scope = ResetScope::preflight(&data_dir).map_err(|error| stage("preflight", error))?;
    let store = Store::connect(&database_url(&database))
        .await
        .map_err(|error| stage("store", error))?;
    let rows = store
        .worktrees()
        .await
        .map_err(|error| stage("preflight", error))?;
    let remote = crate::local_app::DirectSshRemoteGit::from_worktrees(&data_dir, &rows)
        .map_err(|error| stage("worktree preflight", error))?;
    let worktrees = WorktreeManager::new(
        store.clone(),
        data_dir.clone(),
        Some(std::sync::Arc::new(remote)),
    );
    let rows = worktrees
        .preflight_reset()
        .await
        .map_err(|error| stage("worktree preflight", error))?;

    // Cursor's original settings must be restorable before any generated
    // Remote SSH file disappears. `disable` keeps the takeover preference.
    let settings_path = settings_path
        .map(Path::to_path_buf)
        .or_else(test_settings_path);
    let harness = cursor_harness(store.clone(), data_dir.clone(), settings_path.as_deref());
    harness
        .disable()
        .await
        .map_err(|error| stage("Cursor settings restore", error))?;

    // Recovery runs only after all preflights: a blocked reset has no database
    // side effect. The reset then removes all Calls.
    store
        .recover_llm_calls_interrupted()
        .await
        .map_err(|error| stage("call recovery", error))?;
    let mut removed = 0usize;
    for row in &rows {
        if let Err(error) = worktrees.remove_preflighted(row).await {
            return Err(stage(
                "worktree removal",
                format!(
                    "offline reset stopped after removing {removed} worktree(s); ownership for {} is retained and the database/cache were not reset: {error}",
                    row.conversation_id
                ),
            ));
        }
        removed += 1;
    }

    let files_freed = scope
        .remove()
        .map_err(|error| stage("file cleanup", error))?;
    let database = store
        .reset_database()
        .await
        .map_err(|error| stage("database reset", error))?;
    let freed_bytes = files_freed as i64 + database.freed_bytes;
    store
        .write_storage_reset_result(&StorageResetResult {
            status: StorageResetStatus::Succeeded,
            message: None,
            freed_bytes,
        })
        .await
        .map_err(|error| stage("result", error))?;
    Ok(ResetReport {
        worktrees_removed: removed,
        files_freed,
        database,
    })
}

fn cursor_harness(store: Store, data_dir: PathBuf, settings_path: Option<&Path>) -> CursorHarness {
    let harness = CursorHarness::at(store, data_dir);
    #[cfg(any(test, feature = "test-support"))]
    if let Some(settings_path) = settings_path {
        return harness.with_settings_path(settings_path.to_path_buf());
    }
    #[cfg(not(any(test, feature = "test-support")))]
    let _ = settings_path;
    harness
}

#[cfg(feature = "test-support")]
fn test_settings_path() -> Option<PathBuf> {
    std::env::var_os("CURSOR_BYOK_TEST_SETTINGS_PATH").map(PathBuf::from)
}

#[cfg(not(feature = "test-support"))]
fn test_settings_path() -> Option<PathBuf> {
    None
}

/// Best-effort persisted failure. The caller may hold no lease when this runs,
/// so a missing result is reported but must not replace the original error.
pub async fn record_reset_failure(database_path: &Path, message: impl Into<String>) {
    let result = StorageResetResult {
        status: StorageResetStatus::Failed,
        message: Some(message.into()),
        freed_bytes: 0,
    };
    match Store::connect(&database_url(database_path)).await {
        Ok(store) => {
            if let Err(error) = store.write_storage_reset_result(&result).await {
                tracing::error!(%error, "failed to record the storage reset failure");
            }
            store.pool().close().await;
        }
        Err(error) => {
            tracing::error!(%error, "failed to open the database to record the storage reset failure");
        }
    }
}

fn stage(stage: &str, error: impl Display) -> Error {
    Error::Config(format!("storage reset failed during {stage}: {error}"))
}

fn require_existing_database(path: &Path) -> Result<()> {
    let text = path.to_string_lossy();
    if text.contains('?') || text.contains('#') || text.contains('%') {
        return Err(Error::Config(format!(
            "offline reset database path {} contains a SQLite URL alias character (?, #, %)",
            path.display()
        )));
    }
    let metadata = fs::metadata(path).map_err(|error| {
        Error::Config(format!(
            "offline reset requires an existing database file {}: {error}",
            path.display()
        ))
    })?;
    if !metadata.is_file() {
        return Err(Error::Config(format!(
            "offline reset database {} is not a regular file",
            path.display()
        )));
    }
    if fs::symlink_metadata(path)?.file_type().is_symlink() {
        return Err(Error::Config(format!(
            "offline reset database {} is a symbolic link",
            path.display()
        )));
    }
    Ok(())
}

fn database_url(path: &Path) -> String {
    format!("sqlite://{}", path.display())
}

/// Bytes owned by the fixed data-root allowlist. This is the reset preview and
/// `StorageStatistics::total_bytes`; it is not a whole-directory estimate.
pub fn reset_scope_bytes(data_root: &Path) -> Result<u64> {
    ResetScope::preflight(data_root)?.bytes()
}

/// One preflighted data-root batch resolved against the canonical root.
struct ResetScope {
    targets: Vec<(PathBuf, ResetTargetKind)>,
}

impl ResetScope {
    fn preflight(data_root: &Path) -> Result<Self> {
        let root = fs::canonicalize(data_root).map_err(|error| {
            Error::Config(format!(
                "cannot resolve the Cursor BYOK data directory {} for storage reset: {error}",
                data_root.display()
            ))
        })?;
        let mut targets = Vec::with_capacity(RESET_TARGETS.len());
        for (name, kind) in RESET_TARGETS {
            let path = root.join(name);
            match fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    return Err(Error::Config(format!(
                        "storage reset target {} is a symbolic link; refusing to follow or delete it",
                        path.display()
                    )))
                }
                Ok(metadata) => match (kind, metadata.is_dir(), metadata.is_file()) {
                    (ResetTargetKind::Directory, true, _) => {
                        fs::read_dir(&path).map_err(|error| {
                            Error::Config(format!(
                                "storage reset target {} cannot be read ({error}); refusing to clear it",
                                path.display()
                            ))
                        })?;
                    }
                    (ResetTargetKind::File, _, true) => {}
                    _ => {
                        return Err(Error::Config(format!(
                            "storage reset target {} has the wrong file type",
                            path.display()
                        )))
                    }
                },
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(Error::Config(format!(
                        "cannot inspect storage reset target {}: {error}",
                        path.display()
                    )))
                }
            }
            targets.push((path, kind));
        }
        Ok(Self { targets })
    }

    fn bytes(&self) -> Result<u64> {
        let mut bytes = 0;
        for (path, kind) in &self.targets {
            bytes += target_bytes(path, *kind)?;
        }
        Ok(bytes)
    }

    /// Deletes every preflighted target. Returns the bytes that existed
    /// immediately before deletion. Earlier targets may already be removed if a
    /// later one fails; the error says so instead of claiming a full reset.
    fn remove(self) -> Result<u64> {
        let mut freed = 0u64;
        for (path, kind) in self.targets {
            let metadata = match fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(Error::Config(format!(
                        "cannot inspect storage reset target {} before deletion: {error}; earlier targets in the same batch may already be removed",
                        path.display()
                    )))
                }
            };
            if metadata.file_type().is_symlink()
                || (kind == ResetTargetKind::Directory && !metadata.is_dir())
                || (kind == ResetTargetKind::File && !metadata.is_file())
            {
                return Err(Error::Config(format!(
                    "storage reset target {} changed type before deletion (symlink or unexpected file type); earlier targets in the same batch may already be removed",
                    path.display()
                )));
            }
            let bytes = target_bytes(&path, kind)?;
            let removed = match kind {
                ResetTargetKind::Directory => fs::remove_dir_all(&path),
                ResetTargetKind::File => fs::remove_file(&path),
            };
            removed.map_err(|error| {
                Error::Config(format!(
                    "cannot remove storage reset target {}: {error}; earlier targets in the same batch may already be removed",
                    path.display()
                ))
            })?;
            freed += bytes;
        }
        Ok(freed)
    }
}

fn target_bytes(path: &Path, kind: ResetTargetKind) -> Result<u64> {
    match kind {
        ResetTargetKind::File => match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_file() => Ok(metadata.len()),
            Ok(_) => Err(Error::Config(format!(
                "storage reset target {} is no longer a regular file",
                path.display()
            ))),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(0),
            Err(error) => Err(Error::Config(format!(
                "cannot inspect storage reset target {}: {error}",
                path.display()
            ))),
        },
        ResetTargetKind::Directory => {
            match fs::symlink_metadata(path) {
                Ok(metadata) if metadata.is_dir() => {}
                Ok(_) => {
                    return Err(Error::Config(format!(
                        "storage reset target {} is no longer a directory",
                        path.display()
                    )))
                }
                Err(error) if error.kind() == ErrorKind::NotFound => return Ok(0),
                Err(error) => {
                    return Err(Error::Config(format!(
                        "cannot inspect storage reset target {}: {error}",
                        path.display()
                    )))
                }
            }
            let mut bytes = 0;
            for entry in WalkDir::new(path) {
                let entry = entry.map_err(|error| {
                    Error::Config(format!(
                        "cannot read storage reset target {}: {error}",
                        path.display()
                    ))
                })?;
                if entry.file_type().is_file() {
                    bytes += entry
                        .metadata()
                        .map_err(|error| {
                            Error::Config(format!(
                                "cannot read storage reset target {}: {error}",
                                path.display()
                            ))
                        })?
                        .len();
                }
            }
            Ok(bytes)
        }
    }
}

#[cfg(test)]
#[path = "tests/unit/maintenance.rs"]
mod tests;
