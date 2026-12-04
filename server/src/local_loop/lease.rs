//! Exclusive ownership of the local-loop storage root.
//!
//! The server holds `<data_dir>/local-loop.lock` for one Node lifecycle. The
//! lock file lives beside `local-loop/`, so deleting the storage directory can
//! never remove the lock. The child inherits the locked descriptor as fd 9 and
//! keeps it open; the kernel releases the lock when both the Rust guard and the
//! Node descriptor are gone.
//!
//! Fail-closed: symlinks resolve to the final target, hard-linked files are
//! rejected, and dangling symlinks or non-regular files never reach the lock.

use std::{
    fs::{File, Metadata, OpenOptions, TryLockError},
    io::ErrorKind,
    path::{Path, PathBuf},
};

pub const LOCK_FILE_NAME: &str = "local-loop.lock";
pub const CHILD_LOCK_FD_ENV: &str = "BYOK_LOCAL_LOOP_LOCK_FD";
pub const CHILD_LOCK_PATH_ENV: &str = "BYOK_LOCAL_LOOP_LOCK_PATH";
/// Fixed descriptor the child bridge verifies with `fstat`.
pub const CHILD_LOCK_FD: i32 = 9;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("local-loop lock error: {0}")]
    Config(String),
    #[error("local-loop lock io error: {0}")]
    Io(#[from] std::io::Error),
}

/// Device/inode identity of the locked file. Node compares the inherited fd
/// against the lock path; the pair is diagnostic for Rust, never ownership.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileIdentity {
    pub device: u64,
    pub inode: u64,
}

impl FileIdentity {
    #[cfg(unix)]
    pub fn of(file: &File) -> Result<Self, Error> {
        use std::os::unix::fs::MetadataExt;
        let metadata = file.metadata()?;
        Ok(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }

    #[cfg(not(unix))]
    pub fn of(_file: &File) -> Result<Self, Error> {
        Err(Error::Config(
            "local-loop lock identity requires Unix metadata".into(),
        ))
    }

    pub fn of_path(path: &Path) -> Result<Self, Error> {
        let file = File::open(path)?;
        Self::of(&file)
    }
}

#[derive(Debug)]
pub struct LocalLoopLease {
    file: File,
    path: PathBuf,
    identity: FileIdentity,
}

impl LocalLoopLease {
    /// Acquires ownership of `<data_dir>/local-loop.lock`.
    pub fn acquire(data_dir: &Path) -> Result<Self, Error> {
        let lock_path = resolve_lock_path(data_dir)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)?;
        file.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => Error::Config(format!(
                "local-loop storage under {} is owned by another Cursor BYOK process or an orphaned Node bridge; stop it before starting another",
                data_dir.display()
            )),
            TryLockError::Error(error) => Error::Io(error),
        })?;
        let identity = FileIdentity::of(&file)?;
        Ok(Self {
            file,
            path: lock_path,
            identity,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn identity(&self) -> FileIdentity {
        self.identity
    }

    /// Adds the child-side descriptor mapping. Only this closure runs between
    /// fork and exec; it performs `dup2`/`fcntl` and nothing else.
    #[cfg(unix)]
    pub fn configure_child(&self, command: &mut std::process::Command) -> Result<(), Error> {
        use std::os::fd::AsRawFd;
        use std::os::unix::process::CommandExt;

        let source = self.file.as_raw_fd();
        if source < 0 {
            return Err(Error::Config("local-loop lock descriptor is closed".into()));
        }
        // SAFETY: the closure only calls async-signal-safe descriptor functions
        // and captures a plain descriptor number.
        unsafe {
            command.pre_exec(move || inherit_lock_fd(source));
        }
        Ok(())
    }

    #[cfg(not(unix))]
    pub fn configure_child(&self, _command: &mut std::process::Command) -> Result<(), Error> {
        Err(Error::Config(
            "local-loop lock inheritance requires Unix descriptor passing".into(),
        ))
    }
}

#[cfg(unix)]
unsafe fn inherit_lock_fd(source: std::os::fd::RawFd) -> std::io::Result<()> {
    if libc::dup2(source, CHILD_LOCK_FD) < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let flags = libc::fcntl(CHILD_LOCK_FD, libc::F_GETFD);
    if flags < 0 {
        return Err(std::io::Error::last_os_error());
    }
    if libc::fcntl(CHILD_LOCK_FD, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Resolves the one file the lease protects. A missing lock file is a first
/// run only when its parent is an existing real directory.
fn resolve_lock_path(data_dir: &Path) -> Result<PathBuf, Error> {
    let data_dir = std::fs::canonicalize(data_dir).map_err(|error| {
        if error.kind() == ErrorKind::NotFound {
            Error::Config(format!(
                "local-loop data directory {} does not exist; create it before acquiring the lock",
                data_dir.display()
            ))
        } else {
            Error::Io(error)
        }
    })?;
    if !std::fs::metadata(&data_dir)?.is_dir() {
        return Err(Error::Config(format!(
            "local-loop data directory {} is not a directory",
            data_dir.display()
        )));
    }
    let absolute = data_dir.join(LOCK_FILE_NAME);

    match std::fs::symlink_metadata(&absolute) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            std::fs::metadata(&absolute).map_err(|error| {
                if error.kind() == ErrorKind::NotFound {
                    Error::Config(format!(
                        "local-loop lock {} is a dangling symlink; refusing to lock through it",
                        absolute.display()
                    ))
                } else {
                    Error::Io(error)
                }
            })?;
            canonical_regular_unlinked(&absolute)
        }
        Ok(_) => canonical_regular_unlinked(&absolute),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            if std::fs::read_link(&absolute).is_ok() {
                return Err(Error::Config(format!(
                    "local-loop lock {} is a dangling symlink; refusing to lock through it",
                    absolute.display()
                )));
            }
            Ok(absolute)
        }
        Err(error) => Err(Error::Io(error)),
    }
}

fn canonical_regular_unlinked(path: &Path) -> Result<PathBuf, Error> {
    let canonical = std::fs::canonicalize(path)?;
    let metadata = std::fs::metadata(&canonical)?;
    require_regular_unlinked(&metadata, &canonical)?;
    Ok(canonical)
}

fn require_regular_unlinked(metadata: &Metadata, path: &Path) -> Result<(), Error> {
    if !metadata.is_file() {
        return Err(Error::Config(format!(
            "local-loop lock {} is not a regular file; refusing to lock it",
            path.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() > 1 {
            return Err(Error::Config(format!(
                "local-loop lock {} has multiple hard links; refusing a lock reachable under another name",
                path.display()
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "../tests/unit/local_loop/lease.rs"]
mod tests;
