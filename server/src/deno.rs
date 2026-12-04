//! Pinned Deno runtime shared by plugin workers and the plugin loader.
//!
//! Resolution order: the packaged desktop resource, `BYOK_DENO`, then `PATH`.
//! A packaged runtime is probed with `--version` and must share the pinned
//! major version, so a broken package fails loudly instead of downloading
//! another Deno. `BYOK_REQUIRE_DENO=1` turns a missing runtime into a startup
//! error instead of a first-use plugin error.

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

pub const EXECUTABLE_ENV: &str = "BYOK_DENO";
pub const REQUIRE_ENV: &str = "BYOK_REQUIRE_DENO";

#[derive(Deserialize)]
struct Manifest {
    version: String,
    targets: BTreeMap<String, String>,
}

static MANIFEST: OnceLock<Manifest> = OnceLock::new();

fn manifest() -> &'static Manifest {
    MANIFEST.get_or_init(|| {
        serde_json::from_str(include_str!("../deno-runtime.json"))
            .expect("embedded Deno runtime manifest")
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
#[derive(Clone, Copy, Debug)]
pub struct RuntimeAsset {
    pub target: &'static str,
    pub sha256: &'static str,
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
        Some(Self {
            target,
            sha256: manifest().targets.get(target)?.as_str(),
        })
    }

    pub fn archive_name(self) -> String {
        format!("deno-{}.zip", self.target)
    }

    pub fn download_url(self) -> String {
        format!(
            "https://github.com/denoland/deno/releases/download/v{}/{}",
            version(),
            self.archive_name()
        )
    }

    pub fn executable_name(self) -> &'static str {
        "deno"
    }
}

/// The packaged runtime keeps the archive member name. It is installed under
/// the application resource directory (`deno/deno`), never `/usr/bin/deno`.
pub const PACKAGED_EXECUTABLE: &str = "deno";
/// The system/development fallback looked up on `PATH`.
const PATH_EXECUTABLE: &str = "deno";
/// A packaged runtime that does not answer `--version` in this budget is
/// treated as broken instead of blocking application startup forever.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const PROBE_POLL: Duration = Duration::from_millis(20);

/// Path injected by the desktop shell before the first resolution.
static PACKAGED: OnceLock<Option<PathBuf>> = OnceLock::new();

/// Configures the executable bundled as a Tauri resource by the desktop app.
///
/// Standalone server builds, `cargo run`, `tauri dev`, and CI do not call it, so
/// they keep falling back to `BYOK_DENO` and `PATH`.
///
/// # Panics
///
/// Panics when called after the runtime has already been resolved.
pub fn set_packaged(path: Option<PathBuf>) {
    PACKAGED
        .set(path)
        .expect("packaged Deno must be configured before the first resolution");
}

/// Returns the packaged runtime configured by the desktop shell.
///
/// `Ok(None)` means none was configured. `Err` means the executable does not
/// report the pinned version; the caller must not fall back to another runtime.
pub fn bundled() -> Result<Option<PathBuf>, String> {
    static BUNDLED: OnceLock<Result<Option<PathBuf>, String>> = OnceLock::new();
    BUNDLED
        .get_or_init(|| bundled_with(PACKAGED.get().cloned().flatten()))
        .clone()
}

fn bundled_with(path: Option<PathBuf>) -> Result<Option<PathBuf>, String> {
    let Some(path) = path else {
        return Ok(None);
    };
    verify_version(&path)?;
    Ok(Some(path))
}

/// Resolves the Deno executable once per process.
pub fn resolve() -> Result<PathBuf, String> {
    static RESOLVED: OnceLock<Result<PathBuf, String>> = OnceLock::new();
    RESOLVED
        .get_or_init(|| resolve_with(bundled(), env::var_os(EXECUTABLE_ENV), env::var_os("PATH")))
        .clone()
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
            if path.is_file() {
                return Ok(path);
            }
            return Err(format!(
                "{EXECUTABLE_ENV} does not point to a file: {}",
                path.display()
            ));
        }
        if let Some(found) = path_executable(&path.to_string_lossy(), path_env.as_deref()) {
            return Ok(found);
        }
        return Err(format!(
            "{EXECUTABLE_ENV}={} is not on PATH",
            path.display()
        ));
    }
    // Development and CI fallback. Packaged installs configure the resource first.
    if let Some(path) = path_executable(PATH_EXECUTABLE, path_env.as_deref()) {
        return Ok(path);
    }
    Err(format!(
        "Deno {} is not available: no packaged runtime configured, {EXECUTABLE_ENV} is unset, and {PATH_EXECUTABLE} is not on PATH",
        version()
    ))
}

/// Called during application startup. Without `BYOK_REQUIRE_DENO` a missing
/// runtime stays a first-use plugin error; with it, startup fails loudly.
pub fn preflight() -> Result<(), String> {
    preflight_with(require()?, resolve())
}

fn preflight_with(require: bool, resolved: Result<PathBuf, String>) -> Result<(), String> {
    if !require {
        return Ok(());
    }
    resolved
        .map(|_| ())
        .map_err(|error| format!("{REQUIRE_ENV}=1 but {error}"))
}

fn require() -> Result<bool, String> {
    match env::var(REQUIRE_ENV) {
        Ok(value) => parse_require(Some(&value)),
        Err(env::VarError::NotPresent) => parse_require(None),
        Err(error) => Err(format!("invalid {REQUIRE_ENV}: {error}")),
    }
}

fn parse_require(value: Option<&str>) -> Result<bool, String> {
    match value.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        None | Some("false" | "0" | "no") => Ok(false),
        Some("true" | "1" | "yes") => Ok(true),
        Some(_) => Err(format!("{REQUIRE_ENV} must be true/false, 1/0, or yes/no")),
    }
}

#[cfg(test)]
#[path = "tests/unit/deno_flag.rs"]
mod flag_tests;

#[cfg(test)]
#[path = "tests/unit/deno_startup.rs"]
mod startup_tests;

fn path_executable(name: &str, path: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    env::split_paths(path?)
        .map(|directory| directory.join(name))
        .find(|candidate| candidate.is_file())
}

/// Runs `deno --version` and checks the first line against the pinned major.
/// The package script already checks the archive sha256 and the extracted
/// binary; this is the runtime half of the same pin.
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
        .map_err(|error| format!("cannot run packaged Deno {}: {error}", path.display()))?;
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "packaged Deno {} did not respond within {timeout:?}",
                    path.display()
                ));
            }
            Ok(None) => thread::sleep(PROBE_POLL),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "cannot inspect packaged Deno {}: {error}",
                    path.display()
                ));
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
        .map_err(|error| format!("cannot read packaged Deno stdout: {error}"))?;
    child
        .stderr
        .take()
        .expect("piped stderr")
        .read_to_end(&mut stderr_bytes)
        .map_err(|error| format!("cannot read packaged Deno stderr: {error}"))?;
    if !status.success() {
        return Err(format!(
            "packaged Deno {} exited with {}: {}",
            path.display(),
            status,
            String::from_utf8_lossy(&stderr_bytes).trim()
        ));
    }
    let stdout = String::from_utf8_lossy(&stdout_bytes);
    let line = stdout.lines().next().unwrap_or_default().trim();
    let actual = line
        .strip_prefix("deno ")
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(release_major);
    if actual != Some(major_version()) {
        return Err(format!(
            "packaged Deno version mismatch: expected deno {}.x, got {line}",
            major_version()
        ));
    }
    Ok(())
}

#[cfg(test)]
#[path = "tests/unit/deno.rs"]
mod tests;
