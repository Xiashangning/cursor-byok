//! Server library root; exposes the application, API, runtime, persistence, and integration layers.
pub mod api;
pub mod app;
pub(crate) mod child_reaper;
pub mod config;
pub mod control;
// Generated Cursor oneof closures intentionally mirror large protobuf messages.
#[allow(clippy::large_enum_variant)]
pub mod cursor;
pub mod deno;
pub mod error;
pub(crate) mod fs;
pub mod lease;
pub mod local_app;
pub mod local_loop;
pub mod maintenance;
pub mod model;
pub mod model_catalog;
pub mod network;
pub mod node;
pub mod plugin;
pub mod provider;
pub mod search;
pub mod store;
#[cfg(any(test, feature = "test-support"))]
#[path = "tests/support.rs"]
pub(crate) mod test_support;
pub mod worktree;

pub use app::App;
pub use config::Config;
pub use error::{Error, Result};

#[cfg(test)]
#[path = "tests/unit/fs/replacement.rs"]
mod fs_tests;
