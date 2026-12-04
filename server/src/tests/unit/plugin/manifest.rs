use super::*;

#[test]
fn rejects_urls_in_network_host_allowlist() {
    assert!(validate_network_host("https://example.com").is_err());
    assert!(validate_network_host("example.com:443").is_err());
    assert!(validate_network_host("example.com").is_ok());
}

#[test]
fn allows_only_hostname_and_os_release_system_permissions() {
    let manifest = |system: &[&str]| {
        let system = system
            .iter()
            .map(|name| serde_json::Value::String((*name).into()))
            .collect::<Vec<_>>();
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("main.ts"), "").unwrap();
        std::fs::write(directory.path().join("icon.svg"), "<svg/>").unwrap();
        let manifest: PluginManifest = serde_json::from_value(serde_json::json!({
            "apiVersion": 1, "id": "dev.example", "name": "Example", "version": "1.0.0",
            "icon": "icon.svg", "entry": "main.ts", "permissions": {"system": system}
        }))
        .unwrap();
        manifest.validate(directory.path())
    };
    manifest(&["hostname", "osRelease"]).unwrap();
    assert!(manifest(&["env"]).is_err());
    assert!(manifest(&["hostname", "hostname"]).is_err());
}

#[test]
fn compares_semver_cores_and_ignores_prerelease_suffixes() {
    assert_eq!(parse_version("0.1.5-beta.1"), Some((0, 1, 5)));
    assert_eq!(parse_version("1.2"), None);
    assert!(version_at_least("0.1.5-beta.1", "0.1.5"));
    assert!(version_at_least("0.2.0", "0.1.9"));
    assert!(!version_at_least("0.1.4", "0.1.5"));
    assert!(!version_at_least("bogus", "0.1.0"));
}
