//! Pinned Node runtime used by the local-loop bridge.
//!
//! Resolution order: the packaged desktop resource, `BYOK_NODE`, then `PATH`.
//! Every source must answer `--version` with the pinned major version; a
//! mismatching runtime fails instead of silently using another Node.

use std::{
    collections::BTreeMap,
    env,
    ffi::OsString,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::OnceLock,
    thread,
    time::{Duration, Instant},
};

use serde::Deserialize;

pub const EXECUTABLE_ENV: &str = "BYOK_NODE";

#[derive(Deserialize)]
struct Manifest {
    version: String,
    targets: BTreeMap<String, TargetAsset>,
}

#[derive(Deserialize)]
struct TargetAsset {
    archive: String,
    sha256: String,
}

static MANIFEST: OnceLock<Manifest> = OnceLock::new();

fn manifest() -> &'static Manifest {
    MANIFEST.get_or_init(|| {
        serde_json::from_str(include_str!("../node-runtime.json"))
            .expect("embedded Node runtime manifest")
    })
}

pub fn version() -> &'static str {
    &manifest().version
}

/// The major release shared by every accepted runtime.
pub fn major_version() -> &'static str {
    version().split('.').next().unwrap_or(version())
}

/// Returns the numeric major of a `MAJOR.MINOR.PATCH` release, or `None`.
fn release_major(release: &str) -> Option<&str> {
    let mut parts = release.split('.');
    let major = parts.next()?;
    let minor = parts.next()?;
    let patch = parts.next()?;
    let numeric = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    if !numeric(major) || !numeric(minor) || !numeric(patch) {
        return None;
    }
    Some(major)
}

/// The release archive for one target and the hash recorded by the manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeAsset {
    pub target: String,
    pub archive: String,
    pub sha256: String,
}

impl RuntimeAsset {
    pub fn current() -> Option<Self> {
        Self::for_platform(env::consts::OS, env::consts::ARCH)
    }

    pub fn for_platform(os: &str, arch: &str) -> Option<Self> {
        let target = match (os, arch) {
            ("macos", "aarch64") => "aarch64-apple-darwin",
            ("macos", "x86_64") => "x86_64-apple-darwin",
            ("linux", "aarch64") => "aarch64-unknown-linux-gnu",
            ("linux", "x86_64") => "x86_64-unknown-linux-gnu",
            _ => return None,
        };
        let asset = manifest().targets.get(target)?;
        Some(Self {
            target: target.to_owned(),
            archive: asset.archive.clone(),
            sha256: asset.sha256.clone(),
        })
    }

    pub fn download_url(&self) -> String {
        format!("https://nodejs.org/dist/v{}/{}", version(), self.archive)
    }

    /// Name inside the archive root.
    pub fn executable_name(&self) -> &'static str {
        "node"
    }
}

/// The app-private file name of the packaged runtime. It is deliberately not
/// `node`: the Linux package installs it under the application resource
/// directory and never owns `/usr/bin/node`.
pub const PACKAGED_EXECUTABLE: &str = "cursor-byok-node";
const PATH_EXECUTABLE: &str = "node";
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const PROBE_POLL: Duration = Duration::from_millis(20);

/// Path injected by the desktop shell before the first resolution.
static PACKAGED: OnceLock<Option<PathBuf>> = OnceLock::new();

/// Configures the executable bundled as a Tauri resource by the desktop app.
///
/// # Panics
///
/// Panics when called after the runtime has already been resolved.
pub fn set_packaged(path: Option<PathBuf>) {
    PACKAGED
        .set(path)
        .expect("packaged Node must be configured before the first resolution");
}

/// Returns the packaged runtime configured by the desktop shell.
///
/// `Ok(None)` means none was configured. `Err` means the executable does not
/// report the pinned version; the caller must not fall back to another runtime.
/// Only a verified path is cached, so a repaired installation is retried.
pub fn bundled() -> Result<Option<PathBuf>, String> {
    static VERIFIED: OnceLock<PathBuf> = OnceLock::new();
    bundled_cached(&VERIFIED, PACKAGED.get().cloned().flatten())
}

fn bundled_cached(
    cache: &OnceLock<PathBuf>,
    path: Option<PathBuf>,
) -> Result<Option<PathBuf>, String> {
    if let Some(path) = cache.get() {
        return Ok(Some(path.clone()));
    }
    let Some(path) = path else {
        return Ok(None);
    };
    verify_version(&path)?;
    let _ = cache.set(path.clone());
    Ok(Some(path))
}

/// Resolves the Node executable and verifies its version. Only success is
/// cached; a transient failure is retried by the next preflight.
pub fn resolve() -> Result<PathBuf, String> {
    static RESOLVED: OnceLock<PathBuf> = OnceLock::new();
    resolve_cached(
        &RESOLVED,
        bundled(),
        env::var_os(EXECUTABLE_ENV),
        env::var_os("PATH"),
    )
}

fn resolve_cached(
    cache: &OnceLock<PathBuf>,
    bundled: Result<Option<PathBuf>, String>,
    explicit: Option<OsString>,
    path_env: Option<OsString>,
) -> Result<PathBuf, String> {
    if let Some(path) = cache.get() {
        return Ok(path.clone());
    }
    let path = resolve_with(bundled, explicit, path_env)?;
    let _ = cache.set(path.clone());
    Ok(path)
}

/// The supervisor's gate: resolution already proves the major version.
pub fn preflight() -> Result<PathBuf, String> {
    resolve()
}

fn resolve_with(
    bundled: Result<Option<PathBuf>, String>,
    explicit: Option<OsString>,
    path_env: Option<OsString>,
) -> Result<PathBuf, String> {
    if let Some(path) = bundled? {
        return Ok(path);
    }
    if let Some(value) = explicit {
        let path = PathBuf::from(&value);
        if path.is_absolute() || path.components().count() > 1 {
            if !path.is_file() {
                return Err(format!(
                    "{EXECUTABLE_ENV} does not point to a file: {}",
                    path.display()
                ));
            }
            verify_version(&path)?;
            return Ok(path);
        }
        let found = path_executable(&path.to_string_lossy(), path_env.as_deref())
            .ok_or_else(|| format!("{EXECUTABLE_ENV}={} is not on PATH", path.display()))?;
        verify_version(&found)?;
        return Ok(found);
    }
    let found = path_executable(PATH_EXECUTABLE, path_env.as_deref()).ok_or_else(|| {
        format!(
            "Node {} is not available: no packaged runtime configured, {EXECUTABLE_ENV} is unset, and {PATH_EXECUTABLE} is not on PATH",
            version()
        )
    })?;
    verify_version(&found)?;
    Ok(found)
}

fn path_executable(name: &str, path: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    env::split_paths(path?)
        .map(|directory| directory.join(name))
        .find(|candidate| candidate.is_file())
}

/// Runs `node --version` and requires the first line to share the pinned major.
fn verify_version(path: &Path) -> Result<(), String> {
    verify_version_with_timeout(path, PROBE_TIMEOUT)
}

fn verify_version_with_timeout(path: &Path, timeout: Duration) -> Result<(), String> {
    let mut command = Command::new(path);
    command
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|error| format!("cannot run Node {}: {error}", path.display()))?;
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "Node {} did not respond within {timeout:?}",
                    path.display()
                ));
            }
            Ok(None) => thread::sleep(PROBE_POLL),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("cannot inspect Node {}: {error}", path.display()));
            }
        }
    };
    let mut stdout_bytes = Vec::new();
    let mut stderr_bytes = Vec::new();
    child
        .stdout
        .take()
        .expect("piped stdout")
        .read_to_end(&mut stdout_bytes)
        .map_err(|error| format!("cannot read Node stdout: {error}"))?;
    child
        .stderr
        .take()
        .expect("piped stderr")
        .read_to_end(&mut stderr_bytes)
        .map_err(|error| format!("cannot read Node stderr: {error}"))?;
    if !status.success() {
        return Err(format!(
            "Node {} exited with {}: {}",
            path.display(),
            status,
            String::from_utf8_lossy(&stderr_bytes).trim()
        ));
    }
    let stdout = String::from_utf8_lossy(&stdout_bytes);
    let line = stdout.lines().next().unwrap_or_default().trim();
    let actual = line.strip_prefix('v').and_then(release_major);
    if actual != Some(major_version()) {
        return Err(format!(
            "Node version mismatch: expected v{}.x, got {line}",
            major_version()
        ));
    }
    Ok(())
}

#[cfg(test)]
#[path = "tests/unit/node.rs"]
mod tests;
