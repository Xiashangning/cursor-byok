use super::*;

// Inject paths only. Runtime start, settings maintenance, enable's running
// branch, disable, and preference writes all use production implementations.
async fn running_fixture() -> (tempfile::TempDir, CursorHarness, PathBuf) {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let data = directory.path().join("data");
    let path = directory.path().join("settings.json");
    let mut harness = CursorHarness::at(store.clone(), data);
    Arc::get_mut(&mut harness.inner).unwrap().settings_path = Some(path.clone());
    let manager = CaManager::at(directory.path().join("proxy-ca"));
    manager.initialize_local().unwrap();
    let remote_sync = remote_ssh::RemoteSyncServer::at(directory.path().join("skills"), "token");
    let (url, port) = harness
        .inner
        .proxy
        .lock()
        .await
        .start(
            SocketAddr::from(([127, 0, 0, 1], 1)),
            manager.load().unwrap(),
            0,
            harness.inner.tab_mode.clone(),
            remote_sync.clone(),
        )
        .await
        .unwrap();
    store.set_proxy_port(port).await.unwrap();
    store.set_cursor_takeover_enabled(true).await.unwrap();
    std::fs::create_dir_all(&harness.inner.remote_ssh_dir).unwrap();
    let ssh_config = harness.inner.remote_ssh_dir.join("ssh-config");
    std::fs::write(&ssh_config, "# isolated managed SSH fixture\n").unwrap();
    std::fs::write(
        &path,
        "{\n  // user comment\n  \"editor.fontSize\": 14,\n}\n",
    )
    .unwrap();
    remote_ssh::enable(
        &path,
        &harness.inner.remote_ssh_dir,
        &url,
        port,
        &remote_sync,
    )
    .unwrap();
    harness.start_settings_maintenance();
    (directory, harness, path)
}

#[tokio::test]
async fn production_disable_cancels_live_connect_in_both_directions() {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
    };

    let (directory, harness, path) = running_fixture().await;
    let upstream_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr = upstream_listener.local_addr().unwrap();
    let port = harness.proxy_port().await.unwrap();
    let mut client = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    client
        .write_all(
            format!("CONNECT {upstream_addr} HTTP/1.1\r\nHost: {upstream_addr}\r\n\r\n").as_bytes(),
        )
        .await
        .unwrap();
    let headers = tokio::time::timeout(Duration::from_secs(2), async {
        let mut headers = Vec::new();
        while !headers.ends_with(b"\r\n\r\n") {
            headers.push(client.read_u8().await.unwrap());
        }
        headers
    })
    .await
    .unwrap();
    assert!(headers.starts_with(b"HTTP/1.1 200"));
    client.write_all(b"ping").await.unwrap();
    let (mut upstream, _) =
        tokio::time::timeout(Duration::from_secs(2), upstream_listener.accept())
            .await
            .unwrap()
            .unwrap();
    let mut data = [0; 4];
    upstream.read_exact(&mut data).await.unwrap();
    assert_eq!(&data, b"ping");
    upstream.write_all(b"pong").await.unwrap();
    client.read_exact(&mut data).await.unwrap();
    assert_eq!(&data, b"pong");

    let status = tokio::time::timeout(Duration::from_secs(2), harness.set_enabled(false))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(status.integration, IntegrationState::Disabled);
    assert!(harness.proxy_port().await.is_none());
    assert!(!harness.inner.store.cursor_takeover_enabled().await.unwrap());
    assert!(!settings::read_at(&path).unwrap().contains_key("http.proxy"));
    for stream in [&mut client, &mut upstream] {
        let result = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut data))
            .await
            .expect("disable left a live tunnel");
        match result {
            Ok(0) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
                ) => {}
            other => panic!("unexpected post-disable tunnel data: {other:?}"),
        }
    }
    harness.set_enabled(false).await.unwrap();
    harness.inner.store.pool().close().await;
    drop(directory);
}

#[tokio::test]
async fn production_shutdown_residue_clears_cache_and_preserves_account() {
    use sqlx::Connection as _;

    let (directory, harness, path) = running_fixture().await;
    let state_path = harness.account_state_db_path_for_test();
    assert_eq!(
        state_path,
        directory.path().join("data").join("cursor-state.vscdb"),
        "tests must never fall back to the real Cursor account DB"
    );
    account::ensure_local_account_at(&state_path).await.unwrap();
    let options = sqlx::sqlite::SqliteConnectOptions::new().filename(&state_path);
    let mut connection = sqlx::SqliteConnection::connect_with(&options)
        .await
        .unwrap();
    sqlx::query("INSERT OR REPLACE INTO ItemTable(key, value) VALUES('cursorai/serverConfig', ?)")
        .bind(br#"{"http2Config":1,"configVersion":"cursor_byok_local_agent_v1"}"#.as_slice())
        .execute(&mut connection)
        .await
        .unwrap();
    drop(connection);
    // Model an interrupted previous lifecycle: only managed settings/backup
    // remain, and the preference row was never persisted.
    harness.inner.proxy.lock().await.stop().await;
    sqlx::query("DELETE FROM service_settings WHERE setting_key = 'cursor_takeover_enabled'")
        .execute(harness.inner.store.pool())
        .await
        .unwrap();

    harness.disable().await.unwrap();

    assert!(!settings::read_at(&path).unwrap().contains_key("http.proxy"));
    let mut connection = sqlx::SqliteConnection::connect_with(&options)
        .await
        .unwrap();
    let cached: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT value FROM ItemTable WHERE key = 'cursorai/serverConfig'")
            .fetch_optional(&mut connection)
            .await
            .unwrap();
    assert_eq!(cached, None);
    let marker: String = sqlx::query_scalar(
        "SELECT CAST(value AS TEXT) FROM ItemTable WHERE key = 'cursorAuth/byokLocalAccount'",
    )
    .fetch_one(&mut connection)
    .await
    .unwrap();
    assert_eq!(marker, "local-mock");
    drop(connection);
    harness.inner.store.pool().close().await;
}

#[tokio::test]
async fn production_disable_without_takeover_does_not_create_account_state_db() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect("sqlite::memory:").await.unwrap();
    store.set_cursor_takeover_enabled(false).await.unwrap();
    let settings_path = directory.path().join("settings.json");
    std::fs::write(&settings_path, "{}\n").unwrap();
    let harness = CursorHarness::at(store.clone(), directory.path().join("data"))
        .with_settings_path(settings_path);
    let state_path = harness.account_state_db_path().unwrap();

    // App shutdown uses this same disable entry point. With no prior takeover
    // it must not open/create either the real home DB or the isolated test DB.
    harness.disable().await.unwrap();
    assert!(!state_path.exists());
    assert!(!store.cursor_takeover_enabled().await.unwrap());
    store.pool().close().await;
}

#[tokio::test]
async fn production_fresh_shutdown_with_default_preference_does_not_create_account_state_db() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect("sqlite::memory:").await.unwrap();
    assert!(store.cursor_takeover_enabled().await.unwrap());
    let settings_path = directory.path().join("settings.json");
    std::fs::write(&settings_path, "{}\n").unwrap();
    let harness = CursorHarness::at(store.clone(), directory.path().join("data"))
        .with_settings_path(settings_path);
    let state_path = harness.account_state_db_path_for_test();

    // A missing preference row keeps the product default but is not takeover
    // ownership evidence, so abort_startup/shutdown must leave the DB untouched.
    harness.disable().await.unwrap();

    assert!(!state_path.exists());
    let preference_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM service_settings WHERE setting_key = 'cursor_takeover_enabled'",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(preference_rows, 0);
    assert!(store.cursor_takeover_enabled().await.unwrap());
    store.pool().close().await;
}

#[tokio::test]
async fn production_disable_with_residue_and_missing_account_db_does_not_recreate_it() {
    let (_directory, harness, path) = running_fixture().await;
    let state_path = harness.account_state_db_path_for_test();
    assert!(!state_path.exists());
    // Keep only on-disk ownership evidence, as after an interrupted shutdown.
    harness.inner.proxy.lock().await.stop().await;

    harness.disable().await.unwrap();

    assert!(!state_path.exists());
    assert!(!settings::read_at(&path).unwrap().contains_key("http.proxy"));
    harness.inner.store.pool().close().await;
}

#[tokio::test]
async fn production_disable_cache_failure_is_best_effort() {
    let (directory, harness, path) = running_fixture().await;
    let state_path = harness.account_state_db_path().unwrap();
    // A directory at the SQLite filename makes cache cleanup fail without
    // locking or touching any real Cursor database.
    std::fs::create_dir_all(&state_path).unwrap();
    assert!(harness.inner.store.cursor_takeover_enabled().await.unwrap());

    let status = harness.set_enabled(false).await.unwrap();
    assert_eq!(status.integration, IntegrationState::Disabled);
    assert!(harness.proxy_port().await.is_none());
    assert!(!settings::read_at(&path).unwrap().contains_key("http.proxy"));
    assert!(!harness.inner.store.cursor_takeover_enabled().await.unwrap());
    assert!(state_path.is_dir());
    assert!(state_path.starts_with(directory.path()));
    harness.inner.store.pool().close().await;
}

#[tokio::test]
async fn production_first_proxy_start_applies_configuration_and_clears_cached_server_config() {
    use sqlx::Connection as _;

    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect("sqlite::memory:").await.unwrap();
    store.set_proxy_port(0).await.unwrap();
    let settings_path = directory.path().join("settings.json");
    std::fs::write(&settings_path, "{\"editor.fontSize\":14}\n").unwrap();
    let harness = CursorHarness::at(store.clone(), directory.path().join("data"))
        .with_settings_path(settings_path.clone());
    harness.inner.ca.initialize_local().unwrap();
    let state_path = harness.account_state_db_path_for_test();
    account::ensure_local_account_at(&state_path).await.unwrap();
    let options = sqlx::sqlite::SqliteConnectOptions::new().filename(&state_path);
    let mut connection = sqlx::SqliteConnection::connect_with(&options)
        .await
        .unwrap();
    sqlx::query("INSERT INTO ItemTable(key, value) VALUES('cursorai/serverConfig', ?)")
        .bind(br#"{"http2Config":4}"#.as_slice())
        .execute(&mut connection)
        .await
        .unwrap();
    drop(connection);
    let backend = SocketAddr::from(([127, 0, 0, 1], 1));
    harness.set_backend_addr(backend);

    // Enter the production start path with a stopped proxy. This covers the
    // real apply_cursor_configuration call rather than invoking it directly.
    let mut proxy = harness.inner.proxy.lock().await;
    assert!(!proxy.running());
    harness
        .start_proxy_locked(&mut proxy, backend, None)
        .await
        .unwrap();
    assert!(proxy.running());
    drop(proxy);

    let values = settings::read_at(&settings_path).unwrap();
    assert!(settings::managed_proxy_values(&values));
    assert!(settings::http_transport_matches(&values));
    assert_eq!(values["editor.fontSize"], 14);
    let mut connection = sqlx::SqliteConnection::connect_with(&options)
        .await
        .unwrap();
    let cached: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT value FROM ItemTable WHERE key = 'cursorai/serverConfig'")
            .fetch_optional(&mut connection)
            .await
            .unwrap();
    assert_eq!(cached, None);
    let marker: String = sqlx::query_scalar(
        "SELECT CAST(value AS TEXT) FROM ItemTable WHERE key = 'cursorAuth/byokLocalAccount'",
    )
    .fetch_one(&mut connection)
    .await
    .unwrap();
    assert_eq!(marker, "local-mock");
    drop(connection);
    harness.disable().await.unwrap();
    store.pool().close().await;
}

#[tokio::test]
async fn production_startup_cleanup_preserves_user_transport_when_takeover_is_off() {
    for (http2, sse) in [(true, false), (true, true), (false, false)] {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect("sqlite::memory:").await.unwrap();
        store.set_cursor_takeover_enabled(false).await.unwrap();
        let path = directory.path().join("settings.json");
        let text = format!(
            "{{\n // user-controlled transport, not a managed proxy\n \"cursor.general.disableHttp2\": {http2},\n \"cursor.general.disableHttp1SSE\": {sse},\n}}\n"
        );
        std::fs::write(&path, &text).unwrap();
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        let mut harness = CursorHarness::at(store.clone(), directory.path().join("data"));
        Arc::get_mut(&mut harness.inner).unwrap().settings_path = Some(path.clone());
        for _ in 0..2 {
            harness.cleanup_stale_settings().await.unwrap();
        }
        harness.restore_on_startup().await.unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        assert_eq!(
            std::fs::metadata(&path).unwrap().modified().unwrap(),
            modified
        );
        assert!(!store.cursor_takeover_enabled().await.unwrap());
        assert!(!harness.inner.remote_ssh_dir.exists());
        assert!(harness.proxy_port().await.is_none());
        store.pool().close().await;
    }
}

#[tokio::test]
async fn production_startup_cleanup_preserves_non_loopback_user_proxy_and_its_transport() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect("sqlite::memory:").await.unwrap();
    store.set_cursor_takeover_enabled(false).await.unwrap();
    store.set_proxy_port(31245).await.unwrap();
    let path = directory.path().join("settings.json");
    let text = "{\n // another user-owned local proxy\n \"http.proxy\": \"http://user-proxy:8080\",\n \"http.proxyKerberosServicePrincipal\": \"http://user-proxy:8080\",\n \"http.proxySupport\": \"on\",\n \"http.experimental.systemCertificatesV2\": true,\n \"cursor.general.disableHttp2\": true,\n \"cursor.general.disableHttp1SSE\": false,\n}\n";
    std::fs::write(&path, text).unwrap();
    let mut harness = CursorHarness::at(store.clone(), directory.path().join("data"));
    Arc::get_mut(&mut harness.inner).unwrap().settings_path = Some(path.clone());
    harness.cleanup_stale_settings().await.unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    assert!(!harness.inner.remote_ssh_dir.exists());
    // The same file is changed only when the user explicitly requests off.
    harness.set_enabled(false).await.unwrap();
    let values = settings::read_at(&path).unwrap();
    assert_eq!(values["http.proxy"], "http://user-proxy:8080");
    assert_eq!(
        values["http.proxyKerberosServicePrincipal"],
        "http://user-proxy:8080"
    );
    assert_eq!(values["cursor.general.disableHttp2"], true);
    assert_eq!(values["cursor.general.disableHttp1SSE"], false);
    store.pool().close().await;
}

#[tokio::test]
async fn production_startup_cleanup_preserves_user_proxy_port_edits() {
    let (_directory, harness, path) = running_fixture().await;
    harness
        .inner
        .store
        .set_cursor_takeover_enabled(false)
        .await
        .unwrap();
    // The persisted port and the URL written before an interrupted startup
    // differ; the managed signature alone must still authorize cleanup.
    settings::update_at(&path, |values| {
        for key in ["http.proxy", "http.proxyKerberosServicePrincipal"] {
            values.insert(key.into(), serde_json::json!("http://127.0.0.1:55555"));
        }
    })
    .unwrap();
    harness.inner.proxy.lock().await.stop().await;
    harness.cleanup_stale_settings().await.unwrap();
    let values = settings::read_at(&path).unwrap();
    assert_eq!(values["http.proxy"], "http://127.0.0.1:55555");
    assert_eq!(
        values["http.proxyKerberosServicePrincipal"],
        "http://127.0.0.1:55555"
    );
    for key in [
        "http.proxySupport",
        "http.experimental.systemCertificatesV2",
        "cursor.general.disableHttp2",
        "cursor.general.disableHttp1SSE",
        "remote.SSH.configFile",
        "remote.SSH.enableRemoteCommand",
    ] {
        assert!(!values.contains_key(key), "left managed setting: {key}");
    }
    assert_eq!(values["editor.fontSize"], 14);
    assert!(!harness.inner.remote_ssh_dir.join("ssh-config").exists());
    harness.inner.store.pool().close().await;
}

#[tokio::test]
async fn production_startup_cleanup_removes_owned_residue_even_with_transport_drift() {
    let (_directory, harness, path) = running_fixture().await;
    harness
        .inner
        .store
        .set_cursor_takeover_enabled(false)
        .await
        .unwrap();
    settings::update_at(&path, |values| {
        values.insert(
            "cursor.general.disableHttp2".into(),
            serde_json::json!(false),
        );
        values.insert(
            "cursor.general.disableHttp1SSE".into(),
            serde_json::json!(true),
        );
    })
    .unwrap();
    // A stopped runtime with its on-disk settings models a previous interrupted shutdown.
    harness.inner.proxy.lock().await.stop().await;
    harness.cleanup_stale_settings().await.unwrap();
    let values = settings::read_at(&path).unwrap();
    assert_eq!(values["cursor.general.disableHttp2"], false);
    assert_eq!(values["cursor.general.disableHttp1SSE"], true);
    for key in [
        "http.proxy",
        "http.proxyKerberosServicePrincipal",
        "http.proxySupport",
        "http.experimental.systemCertificatesV2",
    ] {
        assert!(!values.contains_key(key), "left owned setting: {key}");
    }
    assert_eq!(values["editor.fontSize"], 14);
    assert!(!harness.inner.remote_ssh_dir.join("ssh-config").exists());
    assert!(harness.inner.settings_maintenance.lock().is_none());
    assert!(!harness.inner.store.cursor_takeover_enabled().await.unwrap());
    harness.inner.store.pool().close().await;
}

#[tokio::test]
async fn production_startup_cleanup_clears_cache_without_reenabling_takeover() {
    use sqlx::Connection as _;

    let (_directory, harness, path) = running_fixture().await;
    harness
        .inner
        .store
        .set_cursor_takeover_enabled(false)
        .await
        .unwrap();
    let state_path = harness.account_state_db_path_for_test();
    account::ensure_local_account_at(&state_path).await.unwrap();
    let options = sqlx::sqlite::SqliteConnectOptions::new().filename(&state_path);
    let mut connection = sqlx::SqliteConnection::connect_with(&options)
        .await
        .unwrap();
    sqlx::query("INSERT INTO ItemTable(key, value) VALUES('cursorai/serverConfig', ?)")
        .bind(br#"{"http2Config":1,"configVersion":"cursor_byok_local_agent_v1"}"#.as_slice())
        .execute(&mut connection)
        .await
        .unwrap();
    drop(connection);
    // Leave only the previous lifecycle's settings/backup and disable startup
    // restoration so the test cannot be satisfied by a fresh account injection.
    harness.inner.proxy.lock().await.stop().await;

    harness.restore_on_startup().await.unwrap();

    assert!(harness.proxy_port().await.is_none());
    assert!(!harness.inner.store.cursor_takeover_enabled().await.unwrap());
    assert!(!settings::read_at(&path).unwrap().contains_key("http.proxy"));
    assert!(!harness
        .inner
        .remote_ssh_dir
        .join("cursor-settings-backup.json")
        .exists());
    let mut connection = sqlx::SqliteConnection::connect_with(&options)
        .await
        .unwrap();
    let cached: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT value FROM ItemTable WHERE key = 'cursorai/serverConfig'")
            .fetch_optional(&mut connection)
            .await
            .unwrap();
    assert_eq!(cached, None);
    let marker: String = sqlx::query_scalar(
        "SELECT CAST(value AS TEXT) FROM ItemTable WHERE key = 'cursorAuth/byokLocalAccount'",
    )
    .fetch_one(&mut connection)
    .await
    .unwrap();
    assert_eq!(marker, "local-mock");
    drop(connection);
    harness.inner.store.pool().close().await;
}

#[tokio::test]
async fn production_startup_cleanup_tolerates_unreadable_settings() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let path = directory.path().join("settings.json");
    let text = "{\n // truncated\n \"remote.SSH.configFile\": \"managed\"";
    std::fs::write(&path, text).unwrap();
    let mut harness = CursorHarness::at(store.clone(), directory.path().join("data"));
    Arc::get_mut(&mut harness.inner).unwrap().settings_path = Some(path.clone());
    harness.cleanup_stale_settings().await.unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    assert!(!harness.inner.remote_ssh_dir.exists());
    store.pool().close().await;
}

#[tokio::test]
async fn production_startup_cleanup_preserves_user_transport_when_only_ssh_is_managed() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let data = directory.path().join("data");
    let remote_dir = data.join(remote_ssh::DIRECTORY_NAME);
    let path = directory.path().join("settings.json");
    settings::update_at(&path, |values| {
        values.insert(
            "remote.SSH.configFile".into(),
            serde_json::json!("/user/ssh-config"),
        );
        values.insert(
            "cursor.general.disableHttp2".into(),
            serde_json::json!(false),
        );
        values.insert(
            "cursor.general.disableHttp1SSE".into(),
            serde_json::json!(true),
        );
        values.insert("editor.fontSize".into(), serde_json::json!(14));
    })
    .unwrap();
    remote_ssh::enable(
        &path,
        &remote_dir,
        "http://127.0.0.1:32123",
        32123,
        &remote_ssh::RemoteSyncServer::at(directory.path().join("skills"), "token"),
    )
    .unwrap();
    let mut harness = CursorHarness::at(store.clone(), data);
    Arc::get_mut(&mut harness.inner).unwrap().settings_path = Some(path.clone());
    harness.cleanup_stale_settings().await.unwrap();
    let values = settings::read_at(&path).unwrap();
    assert_eq!(values["remote.SSH.configFile"], "/user/ssh-config");
    assert!(!values.contains_key("remote.SSH.enableRemoteCommand"));
    assert_eq!(values["cursor.general.disableHttp2"], false);
    assert_eq!(values["cursor.general.disableHttp1SSE"], true);
    assert_eq!(values["editor.fontSize"], 14);
    assert!(!remote_dir.join("ssh-config").exists());
    assert!(!remote_dir.join("cursor-settings-backup.json").exists());
    store.pool().close().await;
}

#[tokio::test]
async fn production_maintenance_retries_errors_and_repeated_enable_restores_immediately() {
    let (_directory, harness, path) = running_fixture().await;
    let first_task = harness
        .inner
        .settings_maintenance
        .lock()
        .as_ref()
        .unwrap()
        .id();
    settings::update_at(&path, |values| {
        values.insert(
            "cursor.general.disableHttp2".into(),
            serde_json::json!(false),
        );
        values.insert(
            "cursor.general.disableHttp1SSE".into(),
            serde_json::json!(true),
        );
    })
    .unwrap();
    let status = harness.set_enabled(true).await.unwrap();
    assert!(status.settings_applied);
    assert!(settings::http_transport_matches(
        &settings::read_at(&path).unwrap()
    ));
    assert_eq!(
        harness
            .inner
            .settings_maintenance
            .lock()
            .as_ref()
            .unwrap()
            .id(),
        first_task
    );
    assert!(!harness.maintenance_tick().await.unwrap().unwrap());
    std::fs::write(&path, "broken JSONC").unwrap();
    assert!(harness.maintenance_tick().await.unwrap().is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "broken JSONC");
    std::fs::write(
        &path,
        "{\n // kept during restore\n \"editor.fontSize\": 14,\n}",
    )
    .unwrap();
    assert!(harness.maintenance_tick().await.unwrap().unwrap());
    assert!(std::fs::read_to_string(&path)
        .unwrap()
        .contains("// kept during restore"));
    harness.disable().await.unwrap();
    assert!(harness.inner.store.cursor_takeover_enabled().await.unwrap());
    harness.inner.store.pool().close().await;
}

#[tokio::test]
async fn production_disable_cleans_proxy_despite_transport_drift() {
    let (_directory, harness, path) = running_fixture().await;
    settings::update_at(&path, |values| {
        values.insert(
            "cursor.general.disableHttp2".into(),
            serde_json::json!(false),
        );
        values.insert(
            "cursor.general.disableHttp1SSE".into(),
            serde_json::json!(true),
        );
    })
    .unwrap();
    let status = harness.set_enabled(false).await.unwrap();
    assert_eq!(status.integration, IntegrationState::Disabled);
    let values = settings::read_at(&path).unwrap();
    assert_eq!(values["cursor.general.disableHttp2"], false);
    assert_eq!(values["cursor.general.disableHttp1SSE"], true);
    for key in [
        "http.proxy",
        "http.proxyKerberosServicePrincipal",
        "http.proxySupport",
        "http.experimental.systemCertificatesV2",
    ] {
        assert!(!values.contains_key(key), "left managed key: {key}");
    }
    assert_eq!(values["editor.fontSize"], 14);
    assert!(std::fs::read_to_string(&path)
        .unwrap()
        .contains("// user comment"));
    assert!(!harness.inner.store.cursor_takeover_enabled().await.unwrap());
    assert!(harness.proxy_port().await.is_none());
    assert!(harness.inner.settings_maintenance.lock().is_none());
    harness.inner.store.pool().close().await;
}

#[tokio::test]
async fn production_disable_preserves_non_loopback_user_proxy() {
    for target in ["http://user-proxy:8080", "https://user-proxy:8443"] {
        let (_directory, harness, path) = running_fixture().await;
        settings::update_at(&path, |values| {
            values.insert("http.proxy".into(), serde_json::json!(target));
            values.insert(
                "http.proxyKerberosServicePrincipal".into(),
                serde_json::json!(target),
            );
        })
        .unwrap();
        harness.set_enabled(false).await.unwrap();
        let values = settings::read_at(&path).unwrap();
        assert_eq!(values["http.proxy"], target);
        assert_eq!(values["http.proxyKerberosServicePrincipal"], target);
        assert!(!values.contains_key("http.proxySupport"));
        assert!(!values.contains_key("http.experimental.systemCertificatesV2"));
        assert!(!values.contains_key("cursor.general.disableHttp2"));
        assert!(!values.contains_key("cursor.general.disableHttp1SSE"));
        harness.inner.store.pool().close().await;
    }
}

#[tokio::test]
async fn production_disable_preserves_loopback_user_proxy_edits() {
    let (_directory, harness, path) = running_fixture().await;
    settings::update_at(&path, |values| {
        for key in ["http.proxy", "http.proxyKerberosServicePrincipal"] {
            values.insert(key.into(), serde_json::json!("http://127.0.0.1:55555"));
        }
    })
    .unwrap();
    harness.set_enabled(false).await.unwrap();
    let values = settings::read_at(&path).unwrap();
    assert_eq!(values["http.proxy"], "http://127.0.0.1:55555");
    assert_eq!(
        values["http.proxyKerberosServicePrincipal"],
        "http://127.0.0.1:55555"
    );
    for key in [
        "http.proxySupport",
        "http.experimental.systemCertificatesV2",
    ] {
        assert!(!values.contains_key(key), "left managed key: {key}");
    }
    assert_eq!(values["editor.fontSize"], 14);
    harness.inner.store.pool().close().await;
}

#[tokio::test]
async fn production_failed_disable_stops_runtime_saves_off_and_attempts_other_cleanup() {
    let (_directory, harness, path) = running_fixture().await;
    let port = harness.proxy_port().await.unwrap();
    let config = harness.inner.remote_ssh_dir.join("ssh-config");
    std::fs::remove_file(&config).unwrap();
    std::fs::create_dir(&config).unwrap();
    std::fs::write(config.join("blocks-cleanup"), "fixture").unwrap();
    let task = harness
        .inner
        .settings_maintenance
        .lock()
        .as_ref()
        .unwrap()
        .abort_handle();
    let error = harness.set_enabled(false).await.unwrap_err().to_string();
    assert!(error.contains("remove managed SSH config"), "{error}");
    // Rebinding proves the real production proxy listener stopped, not merely
    // that its status fields were cleared after a failed cleanup.
    let listener = tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], port)))
        .await
        .unwrap();
    drop(listener);
    assert!(harness.proxy_port().await.is_none());
    assert!(harness.inner.settings_maintenance.lock().is_none());
    assert!(!harness.inner.store.cursor_takeover_enabled().await.unwrap());
    let after = std::fs::read_to_string(&path).unwrap();
    let values = settings::read_at(&path).unwrap();
    assert!(!values.contains_key("http.proxy"));
    assert!(!values.contains_key("cursor.general.disableHttp2"));
    assert!(!values.contains_key("cursor.general.disableHttp1SSE"));
    assert!(harness.maintenance_tick().await.is_none());
    tokio::time::timeout(Duration::from_secs(1), async {
        while !task.is_finished() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("aborted maintenance task did not finish after the failed disable");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), after);
    harness.inner.store.pool().close().await;
}

#[tokio::test]
async fn production_malformed_settings_disable_still_stops_and_records_off() {
    let (_directory, harness, path) = running_fixture().await;
    std::fs::write(&path, "{ malformed JSONC").unwrap();
    let error = harness.set_enabled(false).await.unwrap_err().to_string();
    assert!(error.contains("parse Cursor settings JSONC"), "{error}");
    assert!(harness.proxy_port().await.is_none());
    assert!(harness.inner.settings_maintenance.lock().is_none());
    assert!(!harness.inner.store.cursor_takeover_enabled().await.unwrap());
    // Without readable settings the managed SSH file may still be referenced;
    // keep it instead of leaving Cursor pointed at a deleted file.
    assert!(harness.inner.remote_ssh_dir.join("ssh-config").is_file());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ malformed JSONC");
    assert!(harness.maintenance_tick().await.is_none());
    harness.inner.store.pool().close().await;
}

#[tokio::test]
async fn production_broken_ssh_backup_preserves_settings_and_backup_for_repair() {
    let (_directory, harness, path) = running_fixture().await;
    let backup = harness
        .inner
        .remote_ssh_dir
        .join("cursor-settings-backup.json");
    let config = harness.inner.remote_ssh_dir.join("ssh-config");
    std::fs::write(&backup, "invalid SSH backup").unwrap();
    let error = harness.set_enabled(false).await.unwrap_err().to_string();
    assert!(error.contains("integration backup"), "{error}");
    assert!(harness.proxy_port().await.is_none());
    assert!(harness.inner.settings_maintenance.lock().is_none());
    assert!(!harness.inner.store.cursor_takeover_enabled().await.unwrap());
    let values = settings::read_at(&path).unwrap();
    assert!(values.contains_key("http.proxy"));
    assert_eq!(values["cursor.general.disableHttp2"], true);
    assert_eq!(values["cursor.general.disableHttp1SSE"], false);
    assert_eq!(
        values["remote.SSH.configFile"],
        serde_json::json!(config.to_string_lossy())
    );
    assert!(!values.contains_key("remote.SSH.enableRemoteCommand"));
    assert_eq!(
        std::fs::read_to_string(&backup).unwrap(),
        "invalid SSH backup"
    );
    assert!(config.is_file());
    assert!(harness.maintenance_tick().await.is_none());
    harness.inner.store.pool().close().await;
}

#[tokio::test]
async fn production_startup_cleanup_preserves_damaged_backup_for_manual_repair() {
    let (_directory, harness, path) = running_fixture().await;
    let backup = harness
        .inner
        .remote_ssh_dir
        .join("cursor-settings-backup.json");
    let config = harness.inner.remote_ssh_dir.join("ssh-config");
    std::fs::write(&backup, "invalid SSH backup").unwrap();
    harness.set_enabled(false).await.unwrap_err();
    // A broken backup keeps the managed settings for explicit repair; startup
    // retries restoration without discarding the original user's settings.
    assert!(settings::read_at(&path).unwrap().contains_key("http.proxy"));
    harness.inner.proxy.lock().await.stop().await;
    for _ in 0..2 {
        // A broken backup must not fail desktop startup; the marker survives.
        harness.cleanup_stale_settings().await.unwrap();
        assert!(config.is_file());
        let values = settings::read_at(&path).unwrap();
        assert!(values.contains_key("remote.SSH.configFile"));
        assert!(!values.contains_key("remote.SSH.enableRemoteCommand"));
    }
    let status = harness.status().await.unwrap();
    assert_eq!(status.integration, IntegrationState::Degraded);
    let error = status.backup_error.unwrap();
    assert!(error.contains("manually repair"), "{error}");
    assert_eq!(
        std::fs::read_to_string(&backup).unwrap(),
        "invalid SSH backup"
    );
    assert!(config.is_file());
    let values = settings::read_at(&path).unwrap();
    assert!(values.contains_key("http.proxy"));
    assert!(values.contains_key("remote.SSH.configFile"));
    assert!(!values.contains_key("remote.SSH.enableRemoteCommand"));
    harness.inner.store.pool().close().await;
}

#[tokio::test]
async fn production_preference_write_failure_is_reported_after_runtime_stops() {
    let (_directory, harness, path) = running_fixture().await;
    sqlx::query("CREATE TRIGGER reject_disabled_preference BEFORE INSERT ON service_settings WHEN NEW.setting_key = 'cursor_takeover_enabled' BEGIN SELECT RAISE(FAIL, 'fixture preference write denied'); END")
            .execute(harness.inner.store.pool()).await.unwrap();
    let error = harness.set_enabled(false).await.unwrap_err().to_string();
    assert!(error.contains("save disabled preference"), "{error}");
    assert!(harness.proxy_port().await.is_none());
    assert!(harness.inner.settings_maintenance.lock().is_none());
    assert!(!settings::read_at(&path)
        .unwrap()
        .contains_key("cursor.general.disableHttp2"));
    // Persistence failure is surfaced, rather than pretending the off choice was saved.
    assert!(harness.inner.store.cursor_takeover_enabled().await.unwrap());
    harness.inner.store.pool().close().await;
}

#[tokio::test]
async fn production_shutdown_does_not_discard_enabled_preference_on_cleanup_failure() {
    let (_directory, harness, path) = running_fixture().await;
    std::fs::write(&path, "broken JSONC").unwrap();
    assert!(harness.disable().await.is_err());
    assert!(harness.proxy_port().await.is_none());
    assert!(harness.inner.settings_maintenance.lock().is_none());
    assert!(harness.inner.store.cursor_takeover_enabled().await.unwrap());
    harness.inner.store.pool().close().await;
}

#[tokio::test]
async fn production_pending_tick_cannot_rewrite_after_disable() {
    let (_directory, harness, path) = running_fixture().await;
    let guard = harness.inner.lifecycle.lock().await;

    let closing = harness.clone();
    let checking = harness.clone();
    let mut close = Box::pin(closing.set_enabled(false));
    let mut tick = Box::pin(checking.maintenance_tick());
    // Both futures queue on the lifecycle mutex in this poll order; tokio's
    // mutex is FIFO, so the disable owns the lock ahead of the tick.
    assert!(futures_util::poll!(close.as_mut()).is_pending());
    assert!(futures_util::poll!(tick.as_mut()).is_pending());

    drop(guard);
    // The disabled state is then established by construction, not by scheduler
    // order: awaiting the disable to completion releases the lock to the tick.
    let status = close.await.unwrap();
    assert_eq!(status.integration, IntegrationState::Disabled);
    assert!(tick.await.is_none());
    let values = settings::read_at(&path).unwrap();
    assert!(!values.contains_key("cursor.general.disableHttp2"));
    assert!(!values.contains_key("cursor.general.disableHttp1SSE"));
    harness.inner.store.pool().close().await;
}

/// The maintenance loop checks the transport settings on a 60-second timer, not
/// on startup. Virtual time exercises the boundary without a wall-clock wait:
/// the 1 ms sleep parks this task so the spawned loop arms its interval first.
#[tokio::test]
async fn production_timer_waits_sixty_seconds_before_first_check() {
    let (_directory, harness, path) = running_fixture().await;
    tokio::time::pause();
    tokio::time::sleep(Duration::from_millis(1)).await;

    settings::update_at(&path, |values| {
        values.insert(
            "cursor.general.disableHttp2".into(),
            serde_json::json!(false),
        );
        values.insert(
            "cursor.general.disableHttp1SSE".into(),
            serde_json::json!(true),
        );
    })
    .unwrap();
    let drift = std::fs::read_to_string(&path).unwrap();

    tokio::time::advance(Duration::from_secs(59)).await;
    tokio::task::yield_now().await;
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        drift,
        "the first maintenance check must not run before 60 seconds"
    );

    tokio::time::advance(Duration::from_secs(1)).await;
    for _ in 0..100 {
        if settings::http_transport_matches(&settings::read_at(&path).unwrap()) {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert!(
        settings::http_transport_matches(&settings::read_at(&path).unwrap()),
        "the first maintenance check at 60 seconds must repair the transport settings"
    );

    tokio::time::resume();
    harness.set_enabled(false).await.unwrap();
    harness.inner.store.pool().close().await;
}

#[tokio::test]
async fn maintenance_task_is_unique_stops_and_is_replaced_on_restart() {
    let (_directory, harness, _path) = running_fixture().await;
    let first_task = harness
        .inner
        .settings_maintenance
        .lock()
        .as_ref()
        .unwrap()
        .id();
    harness.set_enabled(true).await.unwrap();
    assert_eq!(
        harness
            .inner
            .settings_maintenance
            .lock()
            .as_ref()
            .unwrap()
            .id(),
        first_task
    );
    harness.stop_settings_maintenance();
    harness.set_enabled(true).await.unwrap();
    let task = harness
        .inner
        .settings_maintenance
        .lock()
        .as_ref()
        .unwrap()
        .abort_handle();
    assert_ne!(
        harness
            .inner
            .settings_maintenance
            .lock()
            .as_ref()
            .unwrap()
            .id(),
        first_task
    );
    let weak = Arc::downgrade(&harness.inner);
    let store = harness.inner.store.clone();
    drop(harness);
    assert!(weak.upgrade().is_none());
    tokio::time::timeout(Duration::from_secs(1), async {
        while !task.is_finished() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("maintenance task did not stop after the harness was dropped");
    store.pool().close().await;
}

#[tokio::test]
async fn status_does_not_write_settings_start_proxy_or_create_ca() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect("sqlite::memory:").await.unwrap();
    store.set_cursor_takeover_enabled(false).await.unwrap();
    let mut harness = CursorHarness::at(store.clone(), directory.path().to_path_buf());
    let settings_path = directory.path().join("settings.json");
    let original_settings = b"{\"editor.fontSize\": 14}\n";
    std::fs::write(&settings_path, original_settings).unwrap();
    Arc::get_mut(&mut harness.inner).unwrap().settings_path = Some(settings_path.clone());
    let before: Vec<(String, String)> =
        sqlx::query_as("SELECT setting_key, value_json FROM service_settings ORDER BY setting_key")
            .fetch_all(store.pool())
            .await
            .unwrap();
    for _ in 0..2 {
        let status = harness.status().await.unwrap();
        assert_eq!(status.integration, IntegrationState::Disabled);
        assert!(!status.settings_applied);
        assert!(status.proxy_url.is_none());
    }
    harness.restore_on_startup().await.unwrap();
    let after: Vec<(String, String)> =
        sqlx::query_as("SELECT setting_key, value_json FROM service_settings ORDER BY setting_key")
            .fetch_all(store.pool())
            .await
            .unwrap();
    assert_eq!(before, after);
    assert_eq!(std::fs::read(&settings_path).unwrap(), original_settings);
    assert!(!directory.path().join("ca").exists());
    assert!(harness.proxy_port().await.is_none());
    assert!(matches!(
        harness.status().await.unwrap().ca,
        CaState::Missing
    ));
    // Invalid files at the injected root prove status reads that CA directory
    // without initializing a CA or consulting the system trust store.
    let ca_directory = directory.path().join("ca");
    std::fs::create_dir_all(&ca_directory).unwrap();
    std::fs::write(ca_directory.join("ca.crt"), "invalid certificate").unwrap();
    std::fs::write(ca_directory.join("ca.key"), "invalid key").unwrap();
    assert!(matches!(
        harness.status().await.unwrap().ca,
        CaState::Invalid
    ));
    store.pool().close().await;
}

#[test]
fn cursor_termination_only_precedes_explicit_configuration_changes() {
    assert!(should_terminate_cursor(true, false));
    assert!(!should_terminate_cursor(true, true));
    assert!(!should_terminate_cursor(false, false));
    assert!(!should_terminate_cursor(false, true));
}

#[test]
fn status_classifies_integration_without_changing_it() {
    assert_eq!(integration_state(false, false), IntegrationState::Disabled);
    assert_eq!(integration_state(true, true), IntegrationState::Enabled);
    assert_eq!(integration_state(true, false), IntegrationState::Degraded);
    assert_eq!(integration_state(false, true), IntegrationState::Degraded);
}

#[test]
fn startup_restore_requires_both_ca_and_backend() {
    assert!(integration_prerequisites_ready(&CaState::Ready, true));
    assert!(!integration_prerequisites_ready(&CaState::Ready, false));
    assert!(!integration_prerequisites_ready(&CaState::Missing, true));
    assert!(!integration_prerequisites_ready(&CaState::Untrusted, true));
    assert!(!integration_prerequisites_ready(&CaState::Invalid, true));
}

/// harness 实际监听的端口参与自环判定,
/// 与持久化端口是否已同步无关。
#[tokio::test]
async fn self_loop_check_uses_the_running_proxy_port() {
    use crate::network::reject_self_proxy;

    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let harness = CursorHarness::at(store.clone(), directory.path().to_path_buf());
    let manager = CaManager::at(directory.path().join("ca"));
    manager.initialize_local().unwrap();
    let ca = manager.load().unwrap();
    let backend = std::net::SocketAddr::from(([127, 0, 0, 1], 1));
    let remote_sync = remote_ssh::RemoteSyncServer::at(directory.path().join("skills"), "token");
    harness
        .inner
        .proxy
        .lock()
        .await
        .start(
            backend,
            ca,
            40721,
            Arc::new(RwLock::new(TabMode::Direct)),
            remote_sync,
        )
        .await
        .unwrap();
    let port = harness.proxy_port().await.unwrap();

    // 自环判定只信实际监听端口;持久化端口故意写成不同的值,
    // 证明判定不依赖它。
    store.set_proxy_port(port.wrapping_add(1)).await.unwrap();
    let address = format!("http://127.0.0.1:{port}");
    assert!(reject_self_proxy(&address, port).is_err());
}
