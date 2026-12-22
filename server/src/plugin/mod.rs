//! Owns filesystem plugin discovery, sandboxed workers, and plugin providers.
mod builtin;
mod catalog;
mod data;
mod definition;
mod descriptor;
mod installation;
mod manifest;
mod oauth_callback;
mod override_policy;
mod protocol;
mod quota;
mod registry;
mod runtime;
mod selection;
mod state;
mod user_install;
mod wire;
mod worker;

#[cfg(test)]
#[path = "../tests/unit/plugin/wire.rs"]
mod wire_tests;

pub use descriptor::{
    PluginDescriptor, PluginProviderDescriptor, PluginResourceDescriptor, PluginResourceView,
};
pub use override_policy::SetModelOverrideInput;
pub use registry::{
    ImportResponse, InstallPluginResponse, OAuthBeginResponse, OAuthPollResponse, PluginRegistry,
};
pub use runtime::{PluginRuntime, PluginRuntimePhase, PluginRuntimeState, PluginRuntimeStatus};

/// Final process-level owner for plugin children whose normal reap deadline
/// was exceeded. App shutdown awaits it after stopping the registry.
pub(crate) use worker::finish_reaps;

/// The supported desktop targets never need Windows console suppression.
pub(crate) fn detach_console(_command: &mut tokio::process::Command) {}
