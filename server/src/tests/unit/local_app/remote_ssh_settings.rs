use super::*;

fn enable_at(path: &Path, directory: &Path, port: u16) {
    enable(
        path,
        directory,
        &format!("http://127.0.0.1:{port}"),
        port,
        &SkillSyncServer::at(directory.join("skills"), "test-token"),
    )
    .unwrap();
}

#[test]
fn enable_writes_skill_sync_only_and_disable_removes_all_managed_files() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("settings.json");
    let directory = root.path().join("remote-ssh");
    enable_at(&path, &directory, 32123);

    let config = fs::read_to_string(directory.join(CONFIG_FILE_NAME)).unwrap();
    assert!(!config.contains("RemoteForward"));
    assert!(!config.contains("RemoteCommand"));
    assert!(config.contains("PermitLocalCommand yes"));
    let helper = fs::read_to_string(directory.join(SKILL_HELPER_UNIX)).unwrap();
    assert!(helper.contains("BatchMode=yes"));
    assert!(helper.contains("127.0.0.1:32123"));
    let values = settings::read_at(&path).unwrap();
    assert!(!values.contains_key("remote.SSH.enableRemoteCommand"));
    assert_eq!(values["cursorAgentHost.remoteInferenceRoute"], "always");
    assert_eq!(values["cursor.desktopBridge.enabled"], true);

    disable(&path, &directory).unwrap();
    assert!(!directory.join(CONFIG_FILE_NAME).exists());
    assert!(!directory.join(SKILL_HELPER_UNIX).exists());
    assert!(!directory.join(BACKUP_FILE_NAME).exists());
}

#[test]
fn disable_restores_all_previous_proxy_bypass_and_transport_values() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("settings.json");
    let directory = root.path().join("remote-ssh");
    let original = BTreeMap::from([
        (
            "http.proxy".into(),
            serde_json::json!("http://user-proxy:8080"),
        ),
        (
            "http.proxyKerberosServicePrincipal".into(),
            serde_json::json!("user/service"),
        ),
        (
            "http.experimental.systemCertificatesV2".into(),
            serde_json::json!(false),
        ),
        ("http.proxySupport".into(), serde_json::json!("override")),
        ("http.noProxy".into(), serde_json::json!(["example.com"])),
        (
            "cursor.general.disableHttp2".into(),
            serde_json::json!(false),
        ),
        (
            "cursor.general.disableHttp1SSE".into(),
            serde_json::json!(true),
        ),
        (
            "cursorAgentHost.remoteInferenceRoute".into(),
            serde_json::json!("never"),
        ),
        (
            "cursor.desktopBridge.enabled".into(),
            serde_json::json!(false),
        ),
        (CONFIG_KEY.into(), serde_json::json!("/user/ssh-config")),
        (
            "remote.SSH.enableRemoteCommand".into(),
            serde_json::json!(false),
        ),
        ("editor.fontSize".into(), serde_json::json!(15)),
    ]);
    settings::write_at(&path, &original).unwrap();
    enable_at(&path, &directory, 32123);
    enable_at(&path, &directory, 32124);
    disable(&path, &directory).unwrap();
    assert_eq!(settings::read_at(&path).unwrap(), original);
    assert!(!directory.join(BACKUP_FILE_NAME).exists());
}

#[test]
fn disable_keeps_user_edits_and_restores_transport_edits_observed_by_maintenance() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("settings.json");
    let directory = root.path().join("remote-ssh");
    enable_at(&path, &directory, 32123);
    settings::update_at(&path, |values| {
        values.insert(
            "http.proxy".into(),
            serde_json::json!("http://new-user-proxy:8080"),
        );
        values.insert("http.noProxy".into(), serde_json::json!(["new.example"]));
        values.insert(
            "cursor.general.disableHttp2".into(),
            serde_json::json!(false),
        );
        values.insert(
            "remote.SSH.enableRemoteCommand".into(),
            serde_json::json!(false),
        );
    })
    .unwrap();
    assert!(maintain_transport(&path, &directory).unwrap());
    disable(&path, &directory).unwrap();
    let values = settings::read_at(&path).unwrap();
    assert_eq!(values["http.proxy"], "http://new-user-proxy:8080");
    assert_eq!(values["http.noProxy"], serde_json::json!(["new.example"]));
    assert_eq!(values["cursor.general.disableHttp2"], false);
    assert_eq!(values["remote.SSH.enableRemoteCommand"], false);
    assert!(!values.contains_key("http.proxySupport"));
    assert!(!values.contains_key("http.proxyKerberosServicePrincipal"));
}

#[test]
fn unreadable_backup_keeps_recoverable_settings_instead_of_deleting_user_values() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("settings.json");
    let directory = root.path().join("remote-ssh");
    enable_at(&path, &directory, 32123);
    let before = fs::read_to_string(&path).unwrap();
    fs::write(directory.join(BACKUP_FILE_NAME), "broken").unwrap();
    assert!(disable(&path, &directory).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), before);
}

#[test]
fn ssh_user_edits_survive_reenable_and_independent_condition_restoration() {
    for reenable in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("settings.json");
        let directory = root.path().join("remote-ssh");
        settings::update_at(&path, |values| {
            values.insert("remote.SSH.enableRemoteCommand".into(), Value::Bool(false));
        })
        .unwrap();
        enable_at(&path, &directory, 32123);
        settings::update_at(&path, |values| {
            values.insert(CONFIG_KEY.into(), serde_json::json!("/user/edited-config"));
            if reenable {
                values.insert("remote.SSH.enableRemoteCommand".into(), Value::Bool(false));
            }
        })
        .unwrap();
        if reenable {
            enable_at(&path, &directory, 32124);
        }
        disable(&path, &directory).unwrap();
        let values = settings::read_at(&path).unwrap();
        assert_eq!(values[CONFIG_KEY], "/user/edited-config");
        assert_eq!(values["remote.SSH.enableRemoteCommand"], false);
    }
}

#[test]
fn incompatible_backup_requires_manual_repair_without_migration() {
    for damaged in [
        r#"{"config_file":"/old/user","enable_remote_command":false}"#,
        "broken",
    ] {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("settings.json");
        let directory = root.path().join("remote-ssh");
        enable_at(&path, &directory, 32123);
        settings::update_at(&path, |values| {
            values.insert("editor.fontSize".into(), serde_json::json!(19));
        })
        .unwrap();
        let backup_path = directory.join(BACKUP_FILE_NAME);
        fs::write(&backup_path, damaged).unwrap();
        let before = fs::read_to_string(&path).unwrap();
        let error = disable(&path, &directory).unwrap_err().to_string();
        assert!(error.contains("manually repair"), "{error}");
        let error = enable(
            &path,
            &directory,
            "http://127.0.0.1:32124",
            32124,
            &SkillSyncServer::at(root.path().to_path_buf(), "token"),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("manually repair"), "{error}");
        assert_eq!(fs::read_to_string(&path).unwrap(), before);
        assert_eq!(fs::read_to_string(backup_path).unwrap(), damaged);
        assert!(directory.join(CONFIG_FILE_NAME).is_file());
    }
}
