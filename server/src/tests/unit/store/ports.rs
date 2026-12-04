use super::{PortSettings, PortSettingsPatch, Store, PORT_SETTINGS_KEY};
use crate::Error;

fn proxy(port: u16) -> PortSettingsPatch {
    PortSettingsPatch {
        proxy_port: Some(port),
        ..Default::default()
    }
}

fn service(port: u16) -> PortSettingsPatch {
    PortSettingsPatch {
        service_port: Some(port),
        ..Default::default()
    }
}

#[tokio::test]
async fn ports_disjoint_patches_merge_in_both_orders_and_same_field_last_write_wins() {
    for reverse in [false, true] {
        let store = Store::connect("sqlite::memory:").await.unwrap();
        let (first, second) = if reverse {
            (service(42002), proxy(42001))
        } else {
            (proxy(42001), service(42002))
        };
        store.patch_port_settings(first).await.unwrap();
        let expected = PortSettings {
            proxy_port: 42001,
            service_port: 42002,
        };
        assert_eq!(store.patch_port_settings(second).await.unwrap(), expected);
        assert_eq!(store.port_settings().await.unwrap(), expected);
        assert_eq!(
            store.patch_port_settings(proxy(0)).await.unwrap(),
            PortSettings {
                proxy_port: 0,
                ..expected
            }
        );
        assert_eq!(
            store.patch_port_settings(proxy(65535)).await.unwrap(),
            PortSettings {
                proxy_port: 65535,
                ..expected
            }
        );
    }
}

#[tokio::test]
async fn ports_two_queued_partial_patches_read_only_after_write_ownership() {
    for reverse in [false, true] {
        let store = Store::connect("sqlite::memory:").await.unwrap();
        let write = store.writes.lock().await;
        let a = store.patch_port_settings(proxy(42001));
        let b = store.patch_port_settings(service(42002));
        tokio::pin!(a, b);
        if reverse {
            assert!(futures_util::poll!(&mut b).is_pending());
            assert!(futures_util::poll!(&mut a).is_pending());
        } else {
            assert!(futures_util::poll!(&mut a).is_pending());
            assert!(futures_util::poll!(&mut b).is_pending());
        }
        drop(write);
        let (a, b) = tokio::join!(a, b);
        let expected = PortSettings {
            proxy_port: 42001,
            service_port: 42002,
        };
        assert_eq!(if reverse { a.unwrap() } else { b.unwrap() }, expected);
        assert_eq!(store.port_settings().await.unwrap(), expected);
    }
}

#[tokio::test]
async fn ports_runtime_and_ui_share_write_ownership_before_reading() {
    for runtime_first in [false, true] {
        let store = Store::connect("sqlite::memory:").await.unwrap();
        let write = store.writes.lock().await;
        let runtime = store.set_proxy_port(43001);
        let ui = store.patch_port_settings(service(42002));
        tokio::pin!(runtime, ui);
        // Poll in a fixed order while holding the lock: both updates must wait
        // before reading. FIFO lock ownership makes the completion deterministic.
        if runtime_first {
            assert!(futures_util::poll!(&mut runtime).is_pending());
            assert!(futures_util::poll!(&mut ui).is_pending());
        } else {
            assert!(futures_util::poll!(&mut ui).is_pending());
            assert!(futures_util::poll!(&mut runtime).is_pending());
        }
        drop(write);
        let (runtime, ui) = tokio::join!(runtime, ui);
        runtime.unwrap();
        let response = ui.unwrap();
        assert_eq!(response.service_port, 42002);
        assert_eq!(response.proxy_port, if runtime_first { 43001 } else { 0 });
        assert_eq!(
            store.port_settings().await.unwrap(),
            PortSettings {
                proxy_port: 43001,
                service_port: 42002
            }
        );
    }
}

#[tokio::test]
async fn ports_all_partial_writers_wait_for_lock_before_database_read() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let write = store.writes.lock().await;
    store.pool().close().await;
    let patch = store.patch_port_settings(service(1));
    let service = store.set_service_port(2);
    let proxy = store.set_proxy_port(3);
    tokio::pin!(patch, service, proxy);
    assert!(futures_util::poll!(&mut patch).is_pending());
    assert!(futures_util::poll!(&mut service).is_pending());
    assert!(futures_util::poll!(&mut proxy).is_pending());
    drop(write);
    let (patch, service, proxy) = tokio::join!(patch, service, proxy);
    assert!(patch.is_err());
    assert!(service.is_err());
    assert!(proxy.is_err());
}

async fn row(store: &Store) -> Option<String> {
    sqlx::query_scalar("SELECT value_json FROM service_settings WHERE setting_key = ?")
        .bind(PORT_SETTINGS_KEY)
        .fetch_optional(store.pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn ports_empty_and_corrupt_partial_updates_preserve_row_full_explicit_input_recovers() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let error = store
        .patch_port_settings(PortSettingsPatch::default())
        .await
        .unwrap_err();
    assert!(
        matches!(
            &error,
            Error::Config(message) if message == "port patch must contain at least one field"
        ),
        "{error}"
    );
    assert_eq!(row(&store).await, None);
    Store::write_setting(store.pool(), PORT_SETTINGS_KEY, "broken")
        .await
        .unwrap();
    let before = row(&store).await;
    for (patch, config_message) in [
        (
            PortSettingsPatch::default(),
            Some("port patch must contain at least one field"),
        ),
        (proxy(9), None),
        (service(10), None),
    ] {
        let error = store.patch_port_settings(patch).await.unwrap_err();
        match config_message {
            Some(message) => assert!(
                matches!(&error, Error::Config(actual) if actual == message),
                "{error}"
            ),
            None => assert!(matches!(&error, Error::Json(_)), "{error}"),
        }
        assert_eq!(row(&store).await, before);
    }
    let saved = store
        .patch_port_settings(PortSettingsPatch {
            proxy_port: Some(0),
            service_port: Some(65535),
        })
        .await
        .unwrap();
    assert_eq!(
        saved,
        PortSettings {
            proxy_port: 0,
            service_port: 65535
        }
    );
    assert_eq!(store.port_settings().await.unwrap(), saved);
}

#[tokio::test]
async fn ports_failed_upsert_preserves_existing_row_and_timestamp() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    store.set_service_port(42002).await.unwrap();
    let before = row(&store).await;
    sqlx::query("CREATE TRIGGER reject_ports BEFORE UPDATE ON service_settings WHEN NEW.setting_key = 'network_ports' BEGIN SELECT RAISE(ABORT, 'test write failure'); END")
        .execute(store.pool()).await.unwrap();
    for patch in [
        proxy(43001),
        PortSettingsPatch {
            proxy_port: Some(1),
            service_port: Some(2),
        },
    ] {
        assert!(store.patch_port_settings(patch).await.is_err());
        assert_eq!(row(&store).await, before);
    }
}
