//! Concrete model catalog composition and gated save orchestration.
mod defaults;
mod mutations;

use crate::{model::ModelDirectory, plugin::PluginRegistry, store::Store, Result};

pub use defaults::{editor_defaults, ModelEditorDefaults};
#[cfg(any(test, feature = "test-support"))]
pub use mutations::test_support;

#[cfg(test)]
#[path = "../tests/unit/model_catalog/mod.rs"]
mod tests;

/// Runtime configured-model composition plus the owner of built-in saves.
#[derive(Clone)]
pub struct ModelCatalog {
    store: Store,
    plugins: PluginRegistry,
}

impl ModelCatalog {
    pub fn new(store: Store, plugins: PluginRegistry) -> Self {
        Self { store, plugins }
    }
}

/// Builds the configured/enabled directory from built-in rows plus the plugin
/// models that are currently configured and enabled. Warmed plugin entries are
/// not required for runtime reads.
pub async fn configured_directory(
    store: &Store,
    plugins: Option<&PluginRegistry>,
) -> Result<ModelDirectory> {
    let plugin_models = match plugins {
        Some(plugins) => plugins.configured_models().await?,
        None => Vec::new(),
    };
    ModelDirectory::new(&store.models().await?, &plugin_models)
}
