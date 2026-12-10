//! Locates every Cursor file and directory a cleanup reads or deletes.
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use walkdir::WalkDir;

use crate::{Error, Result};

/// Exact locations relative to Cursor's support directory, never basename patterns.
const CACHE_PATHS: &[&str] = &[
    "Cache",
    "CachedData",
    "logs",
    "CachedExtensions",
    "CachedExtensionVSIXs",
    "Code Cache",
    "GPUCache",
    "DawnCache",
    "DawnGraphiteCache",
    "DawnWebGPUCache",
    "ShaderCache",
    "GrShaderCache",
    "GraphiteDawnCache",
    "Service Worker/CacheStorage",
    "Service Worker/ScriptCache",
];

const UUID_LEN: usize = 36;

pub struct CursorPaths {
    dot_cursor: PathBuf,
    support: PathBuf,
    stores: PathBuf,
    local_loop: PathBuf,
}

impl CursorPaths {
    pub fn resolve() -> Result<Self> {
        let home = dirs::home_dir()
            .ok_or_else(|| Error::Config("cannot resolve user home directory".into()))?;
        let support = match std::env::consts::OS {
            "macos" => home.join("Library/Application Support/Cursor"),
            "windows" => std::env::var_os("APPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join("AppData/Roaming"))
                .join("Cursor"),
            "linux" => std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".config"))
                .join("Cursor"),
            platform => {
                return Err(Error::Config(format!(
                    "Cursor data cleanup is unsupported on {platform}"
                )))
            }
        };
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
        let stores = stores_directory(&support, runtime.as_deref());
        Ok(Self::at(home.join(".cursor"), support, stores))
    }

    pub(crate) fn at(dot_cursor: PathBuf, support: PathBuf, stores: PathBuf) -> Self {
        let local_loop = dot_cursor
            .parent()
            .map(|parent| parent.join(".cursor-byok"))
            .unwrap_or_else(|| dot_cursor.join(".cursor-byok"));
        Self {
            dot_cursor,
            support,
            stores,
            local_loop,
        }
    }

    pub(super) fn global_db(&self) -> PathBuf {
        self.support.join("User/globalStorage/state.vscdb")
    }

    pub(super) fn search_db(&self) -> PathBuf {
        self.support
            .join("User/globalStorage/conversation-search.db")
    }

    /// `~/.cursor/projects/*/agent-transcripts/<conversation id>` directories.
    pub(super) fn transcript_roots(&self) -> Result<HashMap<String, Vec<PathBuf>>> {
        let mut roots = HashMap::<String, Vec<PathBuf>>::new();
        for project in optional_directories(&self.dot_cursor.join("projects"))? {
            for directory in optional_directories(&project.join("agent-transcripts"))? {
                if let Some(id) = directory
                    .file_name()
                    .and_then(|s| s.to_str())
                    .filter(|id| is_uuid(id))
                {
                    roots.entry(id.to_owned()).or_default().push(directory);
                }
            }
        }
        for directories in roots.values_mut() {
            directories.sort();
        }
        Ok(roots)
    }

    /// `cursor_agent_stores/<conversation id>` directories.
    pub(super) fn store_roots(&self) -> HashMap<String, PathBuf> {
        let mut roots = HashMap::new();
        for entry in read_dir(&self.stores) {
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) && is_uuid(&name) {
                roots.insert(name, entry.path());
            }
        }
        roots
    }

    /// `~/.cursor-byok/local-loop/sessions/<conversation id>` directories.
    pub(super) fn local_loop_roots(&self) -> HashMap<String, PathBuf> {
        let mut roots = HashMap::new();
        for entry in read_dir(&self.local_loop.join("local-loop/sessions")) {
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) && is_uuid(&name) {
                roots.insert(name, entry.path());
            }
        }
        roots
    }

    /// Every database that can hold rows keyed by a conversation id.
    pub(super) fn state_databases(&self) -> Result<Vec<PathBuf>> {
        let mut workspaces = optional_directories(&self.support.join("User/workspaceStorage"))?;
        workspaces.sort();
        let host = self
            .support
            .join("User/globalStorage/anysphere.cursor-agent-host/data.sqlite");
        let mut paths = vec![self.global_db()];
        for path in workspaces
            .into_iter()
            .map(|dir| dir.join("state.vscdb"))
            .chain([host])
        {
            if optional_unlinked(&path)? {
                if !std::fs::metadata(&path)?.is_file() {
                    return Err(Error::Config(format!(
                        "expected a regular database: {}",
                        path.display()
                    )));
                }
                paths.push(path);
            }
        }
        Ok(paths)
    }

    pub(super) fn cache_directories(&self) -> Vec<PathBuf> {
        CACHE_PATHS
            .iter()
            .map(|relative| self.support.join(relative))
            .filter(|path| unlinked(path) && path.is_dir())
            .collect()
    }

    pub(super) fn browser_directories(&self) -> Vec<PathBuf> {
        self.existing_directory(self.support.join("Partitions/cursor-browser"))
    }

    pub(super) fn history_directories(&self) -> Vec<PathBuf> {
        self.existing_directory(self.support.join("User/History"))
    }

    pub(super) fn ai_tracking_directories(&self) -> Vec<PathBuf> {
        self.existing_directory(self.dot_cursor.join("ai-tracking"))
    }

    pub(super) fn workspace_directories(&self) -> Result<Vec<PathBuf>> {
        optional_directories(&self.support.join("User/workspaceStorage"))
    }

    pub(super) fn storage_file(&self) -> PathBuf {
        self.support.join("User/globalStorage/storage.json")
    }

    pub(super) fn plans_directory(&self) -> PathBuf {
        self.dot_cursor.join("plans")
    }

    pub(super) fn projects_directory(&self) -> PathBuf {
        self.dot_cursor.join("projects")
    }

    pub(super) fn project_directories(&self) -> Result<Vec<PathBuf>> {
        optional_directories(&self.projects_directory())
    }

    fn existing_directory(&self, path: PathBuf) -> Vec<PathBuf> {
        (unlinked(&path) && path.is_dir())
            .then_some(path)
            .into_iter()
            .collect()
    }
}

/// Cursor puts per-conversation agent stores in its user-data directory on
/// macOS and Windows, but in the session runtime directory on Linux.
pub(super) fn stores_directory(support: &Path, runtime: Option<&Path>) -> PathBuf {
    if cfg!(target_os = "linux") {
        runtime
            .map(Path::to_path_buf)
            .unwrap_or_else(std::env::temp_dir)
            .join("cursor_agent_stores")
    } else {
        support.join("AgentStores/cursor_agent_stores")
    }
}

fn optional_directories(path: &Path) -> Result<Vec<PathBuf>> {
    if !optional_unlinked(path)? {
        return Ok(Vec::new());
    }
    let mut directories = Vec::new();
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        if optional_unlinked(&entry.path())? && entry.file_type()?.is_dir() {
            directories.push(entry.path());
        }
    }
    Ok(directories)
}

pub(super) fn optional_unlinked(path: &Path) -> Result<bool> {
    match checked_unlinked(path) {
        Ok(true) => Ok(true),
        Ok(false) => Err(Error::Config(format!(
            "cannot inventory linked Cursor path: {}",
            path.display()
        ))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn unlinked(path: &Path) -> bool {
    checked_unlinked(path).unwrap_or(false)
}

pub(super) fn checked_unlinked(path: &Path) -> std::io::Result<bool> {
    let mut prefix = PathBuf::new();
    if !path.is_absolute() {
        return Ok(false);
    }
    for component in path.components() {
        if component == std::path::Component::ParentDir {
            return Ok(false);
        }
        prefix.push(component);
        if !matches!(component, std::path::Component::Normal(_)) {
            continue;
        }
        let metadata = std::fs::symlink_metadata(&prefix)?;
        if metadata.is_symlink() {
            return Ok(false);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
            if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn read_dir(path: &Path) -> impl Iterator<Item = std::fs::DirEntry> {
    unlinked(path)
        .then(|| std::fs::read_dir(path).ok())
        .flatten()
        .into_iter()
        .flatten()
        .filter_map(std::result::Result::ok)
        .filter(|entry| unlinked(&entry.path()))
}

/// Drops paths nested inside another candidate so nothing is counted twice.
pub(super) fn topmost(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut sorted = paths;
    sorted.sort();
    sorted.dedup();
    let mut kept: Vec<PathBuf> = Vec::new();
    for path in sorted {
        if !kept.iter().any(|parent| path.starts_with(parent)) {
            kept.push(path);
        }
    }
    kept
}

/// File count and total bytes of `paths`, treating symlinks as plain files.
pub(super) fn stats(paths: &[PathBuf]) -> (u64, u64) {
    let mut files = 0;
    let mut bytes = 0;
    for path in topmost(paths.to_vec()) {
        if !unlinked(&path) {
            continue;
        }
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !metadata.is_dir() {
            files += 1;
            bytes += metadata.len();
            continue;
        }
        for entry in WalkDir::new(&path)
            .follow_links(false)
            .into_iter()
            .filter_map(std::result::Result::ok)
        {
            if entry.file_type().is_dir() {
                continue;
            }
            if let Ok(metadata) = entry.metadata() {
                files += 1;
                bytes += metadata.len();
            }
        }
    }
    (files, bytes)
}

/// Removes every path, failing on the first one that cannot be deleted.
pub(super) fn remove(paths: &[PathBuf]) -> Result<()> {
    for path in topmost(paths.to_vec()) {
        if !unlinked(&path) {
            return Err(Error::Config(format!(
                "cleanup path changed: {}",
                path.display()
            )));
        }
        let metadata = std::fs::symlink_metadata(&path)?;
        let result = if metadata.is_dir() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        result.map_err(|error| {
            Error::Io(std::io::Error::new(
                error.kind(),
                format!("cannot delete {}: {error}", path.display()),
            ))
        })?;
    }
    Ok(())
}

/// Overwrites one file after proving no component of its path is linked.
pub(super) fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    if !checked_unlinked(path)? {
        return Err(Error::Config(format!(
            "cleanup path changed: {}",
            path.display()
        )));
    }
    std::fs::write(path, bytes).map_err(|error| {
        Error::Io(std::io::Error::new(
            error.kind(),
            format!("cannot write {}: {error}", path.display()),
        ))
    })
}

/// Removes a directory only when it is actually empty.
pub(super) fn remove_empty_dir(path: &Path) -> Result<()> {
    if !unlinked(path) {
        return Err(Error::Config(format!(
            "cleanup path changed: {}",
            path.display()
        )));
    }
    match std::fs::read_dir(path) {
        Ok(mut entries) => {
            if entries.next().is_some() {
                return Ok(());
            }
            std::fs::remove_dir(path).map_err(|error| {
                Error::Io(std::io::Error::new(
                    error.kind(),
                    format!("cannot delete {}: {error}", path.display()),
                ))
            })
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn is_uuid(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() == UUID_LEN
        && bytes.iter().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                *byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}
