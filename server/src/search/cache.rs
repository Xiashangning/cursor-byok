//! Owns cache cleanup and the output metadata shared by workspace spill writers.
use std::{
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
};

use walkdir::WalkDir;

use crate::{Error, Result};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceOutputLocation {
    pub file_path: String,
    pub size_bytes: i64,
    pub line_count: i64,
}

/// 删除当前实例数据根下维护的网页缓存与日志，返回释放的字节数。
pub fn clear_caches(data_root: &Path) -> Result<u64> {
    clear_directories(&cache_directories(data_root))
}

/// 当前实例数据根下维护缓存的占用字节数。与清理使用同一套预检，不会
/// 读取或统计中间/最终 symlink 指向实例根外的内容。
pub fn cache_bytes(data_root: &Path) -> Result<u64> {
    let scope = CacheScope::preflight(&cache_directories(data_root))?;
    let mut bytes = 0;
    for directory in &scope.targets {
        bytes += directory_bytes(directory)?;
    }
    Ok(bytes)
}

/// 实例数据根下由维护操作清理的目录集合：网页缓存与日志。
pub fn cache_directories(data_root: &Path) -> Vec<PathBuf> {
    vec![data_root.join("cache").join("web"), data_root.join("logs")]
}

/// 清空目录内容但保留目录本身。整批目标先完成预检，再读取/删除/重建，因此
/// 拒绝任一目标时不会已经清掉同批的安全目标；但预检不是锁，之后仍可能中途
/// 失败并留下已清空的同批目标（TOCTOU）。
pub fn clear_directories(directories: &[PathBuf]) -> Result<u64> {
    let scope = CacheScope::preflight(directories)?;
    let mut freed = 0;
    for directory in &scope.targets {
        let bytes = directory_bytes(directory).map_err(|error| match error {
            Error::Config(message) => Error::Config(format!(
                "{message}; earlier targets in the same batch may already be cleared"
            )),
            error => Error::Config(format!(
                "{error}; earlier targets in the same batch may already be cleared"
            )),
        })?;
        freed += bytes;
        if directory.exists() {
            fs::remove_dir_all(directory).map_err(|error| {
                Error::Config(format!(
                    "cannot clear cache directory {}: {error}; the target may already be partially cleared and earlier targets in the same batch may already be cleared",
                    directory.display()
                ))
            })?;
        }
        fs::create_dir_all(directory).map_err(|error| {
            Error::Config(format!(
                "cannot recreate cache directory {}: {error}; earlier targets in the same batch may already be cleared",
                directory.display()
            ))
        })?;
    }
    Ok(freed)
}

/// One preflighted cache batch resolved against the canonical instance root.
///
/// Intermediate links inside the root are allowed and preserved, so a
/// `cache -> <root>/rules` link clears and recreates `rules/web`; a final
/// symlink, a non-directory, or an unreadable target is refused for the batch.
/// This is not a lock: a concurrent rename can still change the final component
/// (TOCTOU), and a later failure can leave earlier targets cleared.
struct CacheScope {
    targets: Vec<PathBuf>,
}

impl CacheScope {
    fn preflight(directories: &[PathBuf]) -> Result<Self> {
        let root = cache_instance_root(directories)?;
        let root = fs::canonicalize(root).map_err(|error| {
            Error::Config(format!(
                "cannot resolve the Cursor BYOK data directory {} for cache cleanup: {error}",
                root.display()
            ))
        })?;
        let mut targets = Vec::with_capacity(directories.len());
        for directory in directories {
            targets.push(preflight_cache_target(directory, &root)?);
        }
        Ok(Self { targets })
    }
}

/// Every target is `<root>/cache/...` or `<root>/logs`; derive the one instance
/// root the batch belongs to instead of trusting a caller-provided root.
fn cache_instance_root(directories: &[PathBuf]) -> Result<&Path> {
    let mut root: Option<&Path> = None;
    for directory in directories {
        let candidate = if let Some(cache) = directory
            .ancestors()
            .find(|path| path.file_name() == Some(OsStr::new("cache")))
        {
            if cache == directory.as_path() {
                return Err(Error::Config(format!(
                    "cache directory {} is the cache root itself; refusing to replace it",
                    directory.display()
                )));
            }
            cache.parent().ok_or_else(|| {
                Error::Config(format!(
                    "cache directory {} has no instance root",
                    directory.display()
                ))
            })?
        } else if directory.file_name() == Some(OsStr::new("logs")) {
            directory.parent().ok_or_else(|| {
                Error::Config(format!(
                    "log directory {} has no instance root",
                    directory.display()
                ))
            })?
        } else {
            return Err(Error::Config(format!(
                "cache directory {} is not inside an instance cache directory or the instance logs directory",
                directory.display()
            )));
        };
        match root {
            Some(root) if root != candidate => {
                return Err(Error::Config(format!(
                    "cache directories do not share one instance root: {} vs {}",
                    root.display(),
                    candidate.display()
                )))
            }
            Some(_) => {}
            None => root = Some(candidate),
        }
    }
    root.ok_or_else(|| Error::Config("no cache directories to inspect".into()))
}

fn preflight_cache_target(directory: &Path, root: &Path) -> Result<PathBuf> {
    let parent = directory.parent().ok_or_else(|| {
        Error::Config(format!(
            "cache directory {} has no parent directory",
            directory.display()
        ))
    })?;
    let name = directory.file_name().ok_or_else(|| {
        Error::Config(format!(
            "cache directory {} has no final component",
            directory.display()
        ))
    })?;
    let resolved_parent = resolve_existing_path(parent)?;
    if !resolved_parent.starts_with(root) {
        return Err(Error::Config(format!(
            "cache directory {} resolves outside the instance root {}; refusing to read, clear, or recreate it",
            directory.display(),
            root.display()
        )));
    }
    if resolved_parent.exists() && !resolved_parent.is_dir() {
        return Err(Error::Config(format!(
            "cannot resolve cache path {}: {} exists but is not a directory",
            directory.display(),
            resolved_parent.display()
        )));
    }
    let target = resolved_parent.join(name);
    let metadata = match fs::symlink_metadata(&target) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(target),
        Err(error) => {
            return Err(Error::Config(format!(
                "cannot inspect cache directory {}: {error}",
                target.display()
            )))
        }
    };
    if metadata.file_type().is_symlink() {
        return Err(Error::Config(format!(
            "cache directory {} is a symbolic link; refusing to replace it (the link and its target are unchanged)",
            target.display()
        )));
    }
    if !metadata.is_dir() {
        return Err(Error::Config(format!(
            "cache directory {} exists but is not a directory; refusing to read, clear, or recreate it",
            target.display()
        )));
    }
    // Portable readability probe: opening the directory fails before any cache
    // byte is read. It does not promise that descendants are readable or that
    // the directory is writable; those can still fail during the clear.
    fs::read_dir(&target).map_err(|error| {
        Error::Config(format!(
            "cache directory {} cannot be read ({error}); refusing to clear it",
            target.display()
        ))
    })?;
    Ok(target)
}

/// Canonicalizes the longest existing prefix of `path` and re-appends the
/// missing names. A dangling intermediate link fails canonicalization instead
/// of being treated as a missing directory.
fn resolve_existing_path(path: &Path) -> Result<PathBuf> {
    let mut existing = path;
    let mut missing = Vec::new();
    loop {
        match fs::symlink_metadata(existing) {
            Ok(_) => break,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let name = existing.file_name().ok_or_else(|| {
                    Error::Config(format!(
                        "cannot resolve cache path {}: no existing ancestor",
                        path.display()
                    ))
                })?;
                missing.push(name.to_os_string());
                existing = existing.parent().ok_or_else(|| {
                    Error::Config(format!(
                        "cannot resolve cache path {}: no instance root ancestor",
                        path.display()
                    ))
                })?;
            }
            Err(error) => {
                let conflict = if error.kind() == std::io::ErrorKind::NotADirectory {
                    non_directory_ancestor(existing)
                        .map(|path| format!("; {} exists but is not a directory", path.display()))
                        .unwrap_or_default()
                } else {
                    String::new()
                };
                return Err(Error::Config(format!(
                    "cannot resolve cache path {}: {error}{conflict}",
                    existing.display()
                )));
            }
        }
    }
    let mut resolved = fs::canonicalize(existing).map_err(|error| {
        Error::Config(format!(
            "cannot resolve cache path {}: {error}",
            existing.display()
        ))
    })?;
    for name in missing.iter().rev() {
        resolved.push(name);
    }
    Ok(resolved)
}

/// The nearest existing ancestor that is not a directory. `ENOTDIR` on a
/// deeper path is caused by one of these components; naming it avoids
/// reporting only the target path that happens to contain it as a prefix.
fn non_directory_ancestor(path: &Path) -> Option<&Path> {
    path.ancestors().find(|ancestor| {
        fs::symlink_metadata(ancestor)
            .map(|metadata| !metadata.is_dir())
            .unwrap_or(false)
    })
}

fn directory_bytes(directory: &Path) -> Result<u64> {
    match fs::symlink_metadata(directory) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => {
            return Err(Error::Config(format!(
                "cache directory {} is no longer a directory; refusing to read it",
                directory.display()
            )))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => {
            return Err(Error::Config(format!(
                "cannot inspect cache directory {}: {error}",
                directory.display()
            )))
        }
    }
    let mut bytes = 0;
    for entry in WalkDir::new(directory) {
        let entry = entry.map_err(|error| cache_error(directory, &error))?;
        if entry.file_type().is_file() {
            bytes += entry
                .metadata()
                .map_err(|error| cache_error(directory, &error))?
                .len();
        }
    }
    Ok(bytes)
}

fn cache_error(directory: &Path, error: impl std::fmt::Display) -> Error {
    Error::Config(format!(
        "cannot read cache directory {}: {error}",
        directory.display()
    ))
}

#[cfg(test)]
#[path = "../tests/unit/search/cache.rs"]
mod tests;
