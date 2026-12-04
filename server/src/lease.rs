//! Exclusive lifetime ownership of the server database file.
//!
//! The server holds the kernel file lock for its process lifetime; the offline
//! maintenance CLI takes the same lease before opening the database. A crash
//! releases the lock without PID or timestamp files, and an existing `.lock`
//! file is not evidence of ownership.
//!
//! Fail-closed: symlinks resolve to the final target, hard-linked files are
//! rejected, and dangling symlinks or non-regular files never reach the lock.
use std::{
    fs::{File, Metadata, OpenOptions, TryLockError},
    io::ErrorKind,
    path::{Path, PathBuf},
    str::FromStr,
};

use sqlx::sqlite::SqliteConnectOptions;

use crate::{Error, Result};

const MEMORY_REQUIRES_FILE: &str =
    "database lease requires a file-backed database; :memory: has no cross-process owner";

/// Held for as long as one process owns a file-backed database.
#[derive(Debug)]
#[must_use = "dropping the lease immediately releases database ownership"]
pub struct DatabaseLease {
    _file: File,
    lock_path: PathBuf,
    database_path: PathBuf,
}

impl DatabaseLease {
    /// Acquires ownership of the database named by `database_url`.
    pub fn acquire(database_url: &str) -> Result<Self> {
        if is_in_memory(database_url) {
            return Err(Error::Config(MEMORY_REQUIRES_FILE.into()));
        }
        let options = SqliteConnectOptions::from_str(database_url)
            .map_err(|error| Error::Config(format!("invalid database URL: {error}")))?;
        Self::acquire_path(options.get_filename())
    }

    /// Acquires ownership of the file-backed database at `database_path`.
    pub fn acquire_path(database_path: &Path) -> Result<Self> {
        let database = resolve_database_path(database_path)?;
        let lock_path = lock_path(&database)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)?;
        file.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => Error::Config(format!(
                "database {} is in use by another Cursor BYOK process; stop it before opening this database",
                database_path.display()
            )),
            TryLockError::Error(error) => Error::Io(error),
        })?;
        Ok(Self {
            _file: file,
            lock_path,
            database_path: database,
        })
    }

    /// The file whose OS lock represents ownership.
    pub fn lock_path(&self) -> &Path {
        &self.lock_path
    }

    /// The canonical database file protected by this lease.
    ///
    /// Errors mention the requested path; this identity is what offline reset
    /// compares against the opened [`crate::store::Store`].
    pub fn database_path(&self) -> &Path {
        &self.database_path
    }
}

/// Resolves the one file the lease protects. An existing database is fully
/// canonicalized so a symlink and its target share one lock; a missing final
/// component is a first run only when its parent is a real directory.
pub(crate) fn resolve_database_path(database_path: &Path) -> Result<PathBuf> {
    if database_path == Path::new(":memory:") {
        return Err(Error::Config(MEMORY_REQUIRES_FILE.into()));
    }
    if database_path.as_os_str().is_empty() {
        return Err(Error::Config(
            "database path is empty; refusing to lease it".into(),
        ));
    }
    let absolute = if database_path.is_absolute() {
        database_path.to_owned()
    } else {
        std::env::current_dir()?.join(database_path)
    };
    let name = absolute.file_name().ok_or_else(|| {
        Error::Config(format!(
            "database path {} has no file name for its lease",
            database_path.display()
        ))
    })?;
    let parent = absolute.parent().ok_or_else(|| {
        Error::Config(format!(
            "database path {} has no parent directory for its lease",
            database_path.display()
        ))
    })?;

    match std::fs::symlink_metadata(&absolute) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            // Follow once first so a dangling link gets an explicit error
            // instead of being mistaken for a missing first-run database.
            std::fs::metadata(&absolute).map_err(|error| {
                if error.kind() == ErrorKind::NotFound {
                    dangling_symlink_error(database_path)
                } else {
                    Error::Config(format!(
                        "cannot resolve symlinked database path {}: {error}",
                        database_path.display()
                    ))
                }
            })?;
            canonical_regular_unlinked(&absolute, database_path)
        }
        Ok(_) => canonical_regular_unlinked(&absolute, database_path),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            // Some platforms may report a dangling link as a missing path
            // instead of a link in `symlink_metadata`; reading the link itself
            // distinguishes the two without creating anything.
            if std::fs::read_link(&absolute).is_ok() {
                return Err(dangling_symlink_error(database_path));
            }
            let parent_metadata = std::fs::metadata(parent).map_err(|error| {
                if error.kind() == ErrorKind::NotFound {
                    Error::Config(format!(
                        "database path {} has no existing parent directory",
                        database_path.display()
                    ))
                } else {
                    Error::Io(error)
                }
            })?;
            if !parent_metadata.is_dir() {
                return Err(Error::Config(format!(
                    "database path {} has a parent that is not a directory",
                    database_path.display()
                )));
            }
            Ok(std::fs::canonicalize(parent)?.join(name))
        }
        Err(error) => Err(Error::Io(error)),
    }
}

/// Resolves the final target and validates the file it actually names. The
/// second check is what stops a symlink from hiding a hard-linked target.
fn canonical_regular_unlinked(path: &Path, database_path: &Path) -> Result<PathBuf> {
    let canonical = std::fs::canonicalize(path)?;
    let metadata = std::fs::metadata(&canonical)?;
    require_regular_unlinked(&metadata, database_path, &canonical)?;
    Ok(canonical)
}

fn dangling_symlink_error(database_path: &Path) -> Error {
    Error::Config(format!(
        "database path {} is a dangling symlink; refusing to create a database through it",
        database_path.display()
    ))
}

fn require_regular_unlinked(
    metadata: &Metadata,
    database_path: &Path,
    read_path: &Path,
) -> Result<()> {
    if !metadata.is_file() {
        return Err(Error::Config(format!(
            "database path {} is not a regular file; refusing to lease it",
            database_path.display()
        )));
    }
    if hard_link_count(metadata, read_path)? > 1 {
        return Err(Error::Config(format!(
            "database path {} has multiple hard links; refusing to lease a database reachable under another name",
            database_path.display()
        )));
    }
    Ok(())
}

/// A second directory entry for the same inode defeats path canonicalization.
/// Both supported platforms expose a reliable link count through a stable API.
#[cfg(unix)]
fn hard_link_count(metadata: &Metadata, _path: &Path) -> Result<u64> {
    use std::os::unix::fs::MetadataExt;
    Ok(metadata.nlink())
}

#[cfg(not(unix))]
fn hard_link_count(_metadata: &Metadata, _path: &Path) -> Result<u64> {
    Err(Error::Config(
        "cannot verify hard-link ownership of the database on this platform; refusing to lease it"
            .into(),
    ))
}

fn lock_path(database: &Path) -> Result<PathBuf> {
    let parent = database.parent().ok_or_else(|| {
        Error::Config(format!(
            "database path {} has no parent directory for its lease",
            database.display()
        ))
    })?;
    let name = database.file_name().ok_or_else(|| {
        Error::Config(format!(
            "database path {} has no file name for its lease",
            database.display()
        ))
    })?;
    let mut lock_name = name.to_owned();
    lock_name.push(".lock");
    Ok(parent.join(lock_name))
}

/// SQLite's in-memory forms have no file for another process to contend on.
pub(crate) fn is_in_memory(database_url: &str) -> bool {
    let url = database_url
        .trim_start_matches("sqlite://")
        .trim_start_matches("sqlite:");
    let (database, params) = url.split_once('?').unwrap_or((url, ""));
    database == ":memory:" || params.split('&').any(|param| param == "mode=memory")
}

#[cfg(test)]
#[path = "tests/unit/lease.rs"]
mod tests;
