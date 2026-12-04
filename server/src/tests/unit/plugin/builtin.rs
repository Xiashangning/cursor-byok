use super::*;

fn embedded_main() -> &'static str {
    CODEX_AUTH
        .iter()
        .find(|(name, _)| *name == "main.ts")
        .unwrap()
        .1
}

#[test]
fn install_repairs_modified_and_version_changed_bundles() {
    let root = tempfile::tempdir().unwrap();
    let plugin = root.path().join("codex-auth");

    install(root.path()).unwrap();
    assert_eq!(
        std::fs::read_to_string(plugin.join("main.ts")).unwrap(),
        embedded_main()
    );

    // A matching manifest alone is not completion: modified and stale files
    // are repaired from a newly validated staging directory.
    std::fs::write(plugin.join("main.ts"), "edited").unwrap();
    std::fs::write(plugin.join("stale.ts"), "extra").unwrap();
    install(root.path()).unwrap();
    assert_eq!(
        std::fs::read_to_string(plugin.join("main.ts")).unwrap(),
        embedded_main()
    );
    assert!(!plugin.join("stale.ts").exists());

    // 版本变化:整目录同步回嵌入内容并清理残留。
    let manifest = std::fs::read_to_string(plugin.join("plugin.json")).unwrap();
    let mut value: serde_json::Value = serde_json::from_str(&manifest).unwrap();
    value["version"] = serde_json::Value::String("0.0.1".into());
    std::fs::write(plugin.join("plugin.json"), value.to_string()).unwrap();
    install(root.path()).unwrap();
    assert_eq!(
        std::fs::read_to_string(plugin.join("main.ts")).unwrap(),
        embedded_main()
    );
    assert!(!plugin.join("stale.ts").exists());
}

#[test]
fn builtin_bundles_embed_every_relative_typescript_import() {
    let import =
        regex::Regex::new(r#"(?:\bfrom\s*|\bimport\s*(?:\(\s*)?)[\"'](\.[^\"']+)[\"']"#).unwrap();

    for (plugin, files) in PLUGINS {
        let embedded: std::collections::HashSet<std::path::PathBuf> = files
            .iter()
            .map(|(name, _)| std::path::PathBuf::from(name))
            .collect();
        for (name, content) in files.iter().filter(|(name, _)| name.ends_with(".ts")) {
            for captures in import.captures_iter(content) {
                let Some(relative) = captures[1].strip_prefix("./") else {
                    continue;
                };
                let imported = std::path::Path::new(name).parent().unwrap().join(relative);
                assert!(
                    embedded.contains(&imported),
                    "built-in plugin {plugin} file {name} imports missing {}",
                    imported.display()
                );
            }
        }
    }
}

#[test]
fn incomplete_install_repairs_on_next_startup() {
    let root = tempfile::tempdir().unwrap();
    let plugin = root.path().join("codex-auth");
    std::fs::create_dir_all(&plugin).unwrap();
    std::fs::write(plugin.join("plugin.json"), CODEX_AUTH[0].1).unwrap();

    install(root.path()).unwrap();

    assert_eq!(
        std::fs::read_to_string(plugin.join("main.ts")).unwrap(),
        embedded_main()
    );
    assert!(plugin.join(COMPLETE_FILE).exists());
}

#[test]
fn complete_staging_directory_is_published_after_interruption() {
    let root = tempfile::tempdir().unwrap();
    let staging = root.path().join(".codex-auth.staging");
    let fingerprint = bundle_fingerprint(CODEX_AUTH).unwrap();
    write_bundle(&staging, CODEX_AUTH, &fingerprint).unwrap();

    install(root.path()).unwrap();

    assert!(root.path().join("codex-auth").join(COMPLETE_FILE).exists());
    assert!(!staging.exists());
}
