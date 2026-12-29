//! Rust side of the local agent loop: Node lifecycle, IPC framing, the
//! storage lock shared with the bridge process, and the text-turn bridge.
//!
//! The transport and process boundary is independent of the bridge, inference,
//! `metadata`, and `agent_tools`. No alternate loop or fallback route lives
//! here.

pub mod agent_tools;
pub mod bridge;
pub mod inference;
pub mod ipc;
pub mod lease;
pub mod metadata;
pub mod protocol_projection;
pub mod supervisor;
pub mod turn;

pub use bridge::{Bridge, ExecEvent, LocalTurn, StartTurn};
pub use ipc::{Frame, FrameType, OutboundFrame};
pub use supervisor::{
    Error, Exit, ExitReason, Lifecycle, LocalLoop, Options, ReceivedFrame, State,
};

use std::{
    env,
    path::{Path, PathBuf},
    sync::OnceLock,
};

/// The only supported Cursor client version for the local loop.
pub const CLIENT_VERSION: &str = "3.27.22";
/// Extracted local-loop module root: `bridge/` and `generated/`.
pub const ASSETS_ENV: &str = "BYOK_LOCAL_LOOP_DIR";

static PACKAGED: OnceLock<Option<PathBuf>> = OnceLock::new();

/// Configures the local-loop module bundled as a desktop resource.
///
/// # Panics
///
/// Panics when called after [`assets_dir`] has been resolved.
pub fn set_packaged_dir(path: Option<PathBuf>) {
    PACKAGED
        .set(path)
        .expect("packaged local-loop assets must be configured before first use");
}

/// Resolves the extracted local-loop module once per process.
///
/// Packaged desktop resource first, then [`ASSETS_ENV`], then the in-repo
/// module for development and CI. Resolution performs no filesystem access;
/// the supervisor preflights every file on the first Local request.
pub fn assets_dir() -> PathBuf {
    static RESOLVED: OnceLock<PathBuf> = OnceLock::new();
    RESOLVED
        .get_or_init(|| {
            if let Some(path) = PACKAGED.get().and_then(Option::as_ref) {
                return path.clone();
            }
            if let Some(path) = env::var_os(ASSETS_ENV) {
                return PathBuf::from(path);
            }
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../support/cursor-local-loop")
        })
        .clone()
}

/// Manifest target label for a platform pair.
pub(crate) fn target_for(os: &str, arch: &str) -> Option<&'static str> {
    Some(match (os, arch) {
        ("macos", "aarch64") => "darwin-arm64",
        ("macos", "x86_64") => "darwin-x64",
        ("linux", "aarch64") => "linux-arm64",
        ("linux", "x86_64") => "linux-x64",
        _ => return None,
    })
}

/// Manifest target label for the running server.
pub fn local_target() -> Option<&'static str> {
    target_for(env::consts::OS, env::consts::ARCH)
}

#[cfg(test)]
#[path = "../tests/unit/local_loop/mod.rs"]
mod tests;
