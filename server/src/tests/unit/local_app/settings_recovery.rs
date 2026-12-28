use super::*;

#[tokio::test]
async fn unreadable_settings_keep_valid_backup_evidence_until_safe_restore() {
    for directory_instead_of_file in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let store = Store::connect("sqlite::memory:").await.unwrap();
        let mut harness = CursorHarness::at(store.clone(), root.path().join("data"));
        let path = root.path().join("settings.json");
        Arc::get_mut(&mut harness.inner).unwrap().settings_path = Some(path.clone());
        let original = std::collections::BTreeMap::from([
            (
                "http.proxy".into(),
                serde_json::json!("http://user.example:8080"),
            ),
            (
                "remote.SSH.configFile".into(),
                serde_json::json!(root.path().join("user-ssh")),
            ),
            ("editor.fontSize".into(), serde_json::json!(14)),
        ]);
        settings::write_at(&path, &original).unwrap();
        remote_ssh::enable(
            &path,
            &harness.inner.remote_ssh_dir,
            "http://127.0.0.1:32123",
            32123,
            &remote_ssh::RemoteSyncServer::at(root.path().join("skills"), "token"),
        )
        .unwrap();
        let managed_text = std::fs::read(&path).unwrap();
        let backup_path = harness
            .inner
            .remote_ssh_dir
            .join("cursor-settings-backup.json");
        let backup = std::fs::read(&backup_path).unwrap();
        store.set_cursor_takeover_enabled(true).await.unwrap();
        if directory_instead_of_file {
            std::fs::remove_file(&path).unwrap();
            std::fs::create_dir(&path).unwrap();
        } else {
            std::fs::write(&path, b"{invalid JSONC, keep these bytes").unwrap();
        }
        let status = harness.status().await.unwrap();
        assert_eq!(status.integration, IntegrationState::Degraded);
        assert!(status.managed_residue, "valid backup evidence was hidden");
        assert!(status.backup_error.is_none());
        assert!(!status.settings_applied);
        let error = status.settings_error.unwrap();
        assert!(error.contains(&path.display().to_string()));
        assert!(error.contains(&backup_path.display().to_string()));
        assert!(error.contains("repair"));
        assert!(store.cursor_takeover_enabled().await.unwrap());
        assert_eq!(std::fs::read(&backup_path).unwrap(), backup);
        if directory_instead_of_file {
            assert!(path.is_dir());
            assert_eq!(std::fs::read_dir(&path).unwrap().count(), 0);
            std::fs::remove_dir(&path).unwrap();
        } else {
            assert_eq!(
                std::fs::read(&path).unwrap(),
                b"{invalid JSONC, keep these bytes"
            );
        }
        // The user repairs the file before any restore can write it. The normal
        // disable path can then restore recorded originals, not guessed defaults.
        std::fs::write(&path, managed_text).unwrap();
        let repaired = harness.status().await.unwrap();
        assert!(repaired.settings_error.is_none());
        harness.disable().await.unwrap();
        assert_eq!(settings::read_at(&path).unwrap(), original);
        assert!(!backup_path.exists());
        store.pool().close().await;
    }
}

#[tokio::test]
async fn unreadable_settings_and_invalid_backup_require_manual_repair_without_guessing_values() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let mut harness = CursorHarness::at(store.clone(), root.path().join("data"));
    let path = root.path().join("settings.json");
    Arc::get_mut(&mut harness.inner).unwrap().settings_path = Some(path.clone());
    std::fs::write(&path, b"{broken settings").unwrap();
    std::fs::create_dir_all(&harness.inner.remote_ssh_dir).unwrap();
    let backup_path = harness
        .inner
        .remote_ssh_dir
        .join("cursor-settings-backup.json");
    std::fs::write(&backup_path, b"{broken backup").unwrap();
    let status = harness.status().await.unwrap();
    assert_eq!(status.integration, IntegrationState::Degraded);
    assert!(status.managed_residue);
    let backup_error = status.backup_error.unwrap();
    assert!(backup_error.contains("invalid integration backup"));
    assert!(backup_error.contains("manually repair"));
    assert!(status.settings_error.is_some());
    assert_eq!(std::fs::read(&path).unwrap(), b"{broken settings");
    assert_eq!(std::fs::read(&backup_path).unwrap(), b"{broken backup");
    store.pool().close().await;
}

#[tokio::test]
async fn status_reports_residue_and_parse_errors_without_failing_the_dashboard() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let mut harness = CursorHarness::at(store.clone(), directory.path().join("data"));
    let path = directory.path().join("settings.json");
    Arc::get_mut(&mut harness.inner).unwrap().settings_path = Some(path.clone());
    settings::update_at(&path, |values| {
        settings::set_managed_integration(
            values,
            "http://127.0.0.1:32123",
            &harness.inner.remote_ssh_dir.join("ssh-config"),
        )
    })
    .unwrap();
    let status = harness.status().await.unwrap();
    assert_eq!(status.integration, IntegrationState::Degraded);
    assert!(status.managed_residue);
    assert!(status.settings_error.is_none());
    std::fs::write(&path, "{invalid settings").unwrap();
    let status = harness.status().await.unwrap();
    assert_eq!(status.integration, IntegrationState::Degraded);
    assert!(status.settings_error.unwrap().contains("JSONC"));
    assert!(!status.settings_applied);
    store.pool().close().await;
}

const SELF_PROXY_REJECTION: &str =
    "configuration error: proxy address cannot point to the Cursor BYOK local proxy";

#[tokio::test]
async fn startup_revalidates_stored_outbound_and_tab_targets_against_actual_port() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let harness = CursorHarness::at(store.clone(), directory.path().join("data"));

    store
        .set_proxy_settings(ProxySettingsInput {
            mode: crate::store::ProxyMode::Custom,
            address: "http://127.0.0.1:32123".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let error = harness.validate_proxy_targets(32123).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        SELF_PROXY_REJECTION,
        "the stored outbound proxy points at the local proxy"
    );
    harness
        .validate_proxy_targets(32124)
        .await
        .expect("no stored target uses the actual port 32124");

    store
        .set_proxy_settings(ProxySettingsInput::default())
        .await
        .unwrap();
    store
        .set_tab_settings(TabSettings {
            mode: TabMode::Custom,
            address: "http://localhost:32123".into(),
        })
        .await
        .unwrap();
    let error = harness.validate_proxy_targets(32123).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        SELF_PROXY_REJECTION,
        "the stored TAB target points at the local proxy"
    );
    harness
        .validate_proxy_targets(32124)
        .await
        .expect("no stored target uses the actual port 32124");

    harness.set_backend_addr("127.0.0.1:32123".parse().unwrap());
    let error = harness.validate_proxy_targets(32124).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        SELF_PROXY_REJECTION,
        "the backend port makes the stored TAB target loop back"
    );
    store.pool().close().await;
}

#[tokio::test]
async fn standalone_restore_cleans_the_valid_backup_after_restoring_recorded_originals() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let mut harness = CursorHarness::at(store.clone(), root.path().join("data"));
    let path = root.path().join("settings.json");
    Arc::get_mut(&mut harness.inner).unwrap().settings_path = Some(path.clone());
    settings::update_at(&path, |values| {
        values.insert(
            "http.proxy".into(),
            serde_json::json!("http://user.example:8080"),
        );
    })
    .unwrap();
    remote_ssh::enable(
        &path,
        &harness.inner.remote_ssh_dir,
        "http://127.0.0.1:32123",
        32123,
        &remote_ssh::RemoteSyncServer::at(root.path().join("skills"), "token"),
    )
    .unwrap();
    store.set_cursor_takeover_enabled(false).await.unwrap();

    harness.restore_on_startup().await.unwrap();

    assert_eq!(
        settings::read_at(&path).unwrap(),
        std::collections::BTreeMap::from([(
            "http.proxy".into(),
            serde_json::json!("http://user.example:8080")
        )])
    );
    assert!(!remote_ssh::has_backup(&harness.inner.remote_ssh_dir));
    store.pool().close().await;
}

#[tokio::test]
async fn ca_io_error_degrades_status_and_a_fresh_observation_clears_it() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let mut harness = CursorHarness::at(store.clone(), root.path().join("data"));
    let path = root.path().join("settings.json");
    std::fs::write(&path, "{}\n").unwrap();
    Arc::get_mut(&mut harness.inner).unwrap().settings_path = Some(path);
    std::fs::create_dir(root.path().join("data")).unwrap();
    std::fs::write(root.path().join("data/ca"), "not a directory").unwrap();

    let status = harness.status().await.unwrap();
    assert!(matches!(status.ca, CaState::Error));
    let message = status.ca_error.as_ref().unwrap();
    assert!(message.contains("read CA file"));
    assert!(message.contains("data/ca/ca.crt"));
    let json = serde_json::to_value(&status).unwrap();
    assert_eq!(json["ca"], "error");
    assert_eq!(json["ca_error"], *message);
    assert!(json.get("ca_state_error").is_none());
    assert_eq!(status.integration, IntegrationState::Degraded);
    assert!(harness.rebuild_ca(false).await.is_err());
    assert!(harness
        .rebuild_ca(true)
        .await
        .unwrap_err()
        .to_string()
        .contains("read CA file"));
    assert_eq!(
        std::fs::read_to_string(root.path().join("data/ca")).unwrap(),
        "not a directory"
    );
    assert!(!std::fs::read_dir(root.path().join("data"))
        .unwrap()
        .any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("ca.previous-")
        }));

    // A fresh observation clears the error; no second status flag is retained.
    std::fs::remove_file(root.path().join("data/ca")).unwrap();
    let status = harness.status().await.unwrap();
    assert!(matches!(status.ca, CaState::Missing));
    assert!(status.ca_error.is_none());
    assert_eq!(status.integration, IntegrationState::Disabled);
    std::fs::create_dir(root.path().join("data/ca")).unwrap();
    std::fs::write(root.path().join("data/ca/ca.key"), b"damaged key").unwrap();
    let status = harness.status().await.unwrap();
    assert!(matches!(status.ca, CaState::Invalid));
    assert!(status.ca_error.is_none());
    assert_eq!(serde_json::to_value(&status).unwrap()["ca"], "invalid");
    assert_eq!(status.integration, IntegrationState::Degraded);
    store.pool().close().await;
}
