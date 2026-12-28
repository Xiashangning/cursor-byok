//! Self-target aliases and actual-port revalidation for Cursor takeover.
use super::*;
use crate::store::{ProxyMode, ProxySettingsInput, TabMode, TabSettings};

#[test]
fn self_target_aliases_are_canonicalized_without_touching_other_hosts() {
    for (input, expected) in [
        ("http://localhost:3000", "http://127.0.0.1:3000/"),
        ("http://LOCALHOST.:3000", "http://127.0.0.1:3000/"),
        (
            "http://foo.localhost:3000/path",
            "http://127.0.0.1:3000/path",
        ),
        ("http://0.0.0.0:3000", "http://127.0.0.1:3000/"),
        ("http://0.0.0.0.:3000", "http://127.0.0.1:3000/"),
        ("http://127.0.0.1.:3000", "http://127.0.0.1:3000/"),
        ("http://[::]:3000", "http://[::1]:3000/"),
        ("http://[::ffff:127.0.0.1]:3000", "http://127.0.0.1:3000/"),
    ] {
        assert_eq!(canonical_self_target(input), expected, "{input}");
    }
    for input in [
        "http://192.0.2.10:3000",
        "https://proxy.example:8443",
        "http://[2001:db8::1]:3000",
        "not a url",
    ] {
        assert_eq!(canonical_self_target(input), input, "{input}");
    }
}

#[tokio::test]
async fn setters_reject_loopback_aliases_at_the_backend_port() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let harness = CursorHarness::at(store.clone(), directory.path().join("data"));
    harness.set_backend_addr("127.0.0.1:41000".parse().unwrap());

    for address in [
        "http://0.0.0.0:41000",
        "http://[::]:41000",
        "http://[::ffff:127.0.0.1]:41000",
        "http://app.localhost:41000",
        "http://LOCALHOST.:41000",
    ] {
        let before = store.proxy_settings().await.unwrap();
        let result = harness
            .set_proxy_settings(ProxySettingsInput {
                mode: ProxyMode::Custom,
                address: address.into(),
                ..Default::default()
            })
            .await;
        assert!(result.is_err(), "outbound proxy accepted {address}");
        assert_eq!(store.proxy_settings().await.unwrap(), before, "{address}");

        let before = store.tab_settings().await.unwrap();
        let result = harness
            .set_tab_settings(TabSettings {
                mode: TabMode::Custom,
                address: address.into(),
            })
            .await;
        assert!(result.is_err(), "TAB address accepted {address}");
        assert_eq!(store.tab_settings().await.unwrap(), before, "{address}");
    }

    // Non-local targets with the same port remain valid.
    harness
        .set_proxy_settings(ProxySettingsInput {
            mode: ProxyMode::Custom,
            address: "http://192.0.2.10:41000".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    harness
        .set_tab_settings(TabSettings {
            mode: TabMode::Custom,
            address: "http://192.0.2.10:41000".into(),
        })
        .await
        .unwrap();
    store.pool().close().await;
}

#[tokio::test]
async fn setters_and_startup_validation_reject_aliases_at_the_actual_proxy_port() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let harness = CursorHarness::at(store.clone(), directory.path().join("data"));
    let manager = CaManager::at(directory.path().join("ca"));
    manager.initialize_local().unwrap();
    let (_url, port) = harness
        .inner
        .proxy
        .lock()
        .await
        .start(
            "127.0.0.1:9".parse().unwrap(),
            manager.load().unwrap(),
            0,
            Arc::new(RwLock::new(TabMode::Direct)),
            remote_ssh::RemoteSyncServer::at(directory.path().join("skills"), "token"),
        )
        .await
        .unwrap();

    for address in [
        format!("http://0.0.0.0:{port}"),
        format!("http://[::]:{port}"),
        format!("http://[::ffff:127.0.0.1]:{port}"),
        format!("http://proxy.localhost:{port}"),
    ] {
        let before = store.proxy_settings().await.unwrap();
        assert!(
            harness
                .set_proxy_settings(ProxySettingsInput {
                    mode: ProxyMode::Custom,
                    address: address.clone(),
                    ..Default::default()
                })
                .await
                .is_err(),
            "running proxy accepted {address}"
        );
        assert_eq!(store.proxy_settings().await.unwrap(), before);

        let before = store.tab_settings().await.unwrap();
        assert!(
            harness
                .set_tab_settings(TabSettings {
                    mode: TabMode::Custom,
                    address: address.clone(),
                })
                .await
                .is_err(),
            "running proxy accepted TAB {address}"
        );
        assert_eq!(store.tab_settings().await.unwrap(), before);

        // Startup restore uses this helper after the proxy binds its actual port.
        store
            .set_proxy_settings(ProxySettingsInput {
                mode: ProxyMode::Custom,
                address,
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(harness.validate_proxy_targets(port).await.is_err());
        store
            .set_proxy_settings(ProxySettingsInput::default())
            .await
            .unwrap();
    }

    harness.inner.proxy.lock().await.stop().await;
    assert!(harness.proxy_port().await.is_none());
    store.pool().close().await;
}
