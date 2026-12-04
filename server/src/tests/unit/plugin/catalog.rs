use super::*;
#[path = "catalog_ids.rs"]
mod catalog_ids;
#[test]
fn repository_examples_have_valid_static_manifests() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("plugins/build-in");
    let sdk = tempfile::tempdir().unwrap();
    let catalog = PluginCatalog {
        roots: vec![root.clone()],
        installed: root,
        definition_loader: PluginDefinitionLoader::for_test(sdk.path()).unwrap(),
        app_version: env!("CARGO_PKG_VERSION").into(),
    };
    let ids: Vec<_> = catalog
        .manifests()
        .into_iter()
        .map(|(manifest, _)| manifest.id)
        .collect();
    assert_eq!(
        ids,
        [
            "dev.cursorbyok.examples.codex-auth",
            "dev.cursorbyok.examples.grok-auth",
            "dev.cursorbyok.examples.kimi-auth",
            "dev.cursorbyok.examples.qoder-auth",
            "dev.cursorbyok.examples.trae-auth",
        ]
    );
}
