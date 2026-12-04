//! The Cursor proxy port fails fast and never overwrites the saved value.
use std::{
    future::Future,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use super::*;

const CHILD_CASE: &str = "BYOK_PROXY_PORT_CHILD";

async fn harness() -> (tempfile::TempDir, Store, CursorHarness) {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let path = directory.path().join("settings.json");
    std::fs::write(&path, "{}\n").unwrap();
    let mut harness = CursorHarness::at(store.clone(), directory.path().join("data"));
    Arc::get_mut(&mut harness.inner).unwrap().settings_path = Some(path);
    harness.inner.ca.initialize_local().unwrap();
    (directory, store, harness)
}

#[test]
fn zero_proxy_port_keeps_the_saved_zero_and_uses_a_runtime_port() {
    isolated(
        "zero_proxy_port_keeps_the_saved_zero_and_uses_a_runtime_port",
        async {
            let (_directory, store, harness) = harness().await;
            store.set_proxy_port(0).await.unwrap();

            let mut proxy = harness.inner.proxy.lock().await;
            harness
                .start_proxy_locked(&mut proxy, "127.0.0.1:1".parse().unwrap(), None)
                .await
                .unwrap();
            let runtime_port = proxy.port().unwrap();
            drop(proxy);

            assert!(runtime_port > 0);
            assert_eq!(
                store.port_settings().await.unwrap().proxy_port,
                0,
                "the OS-assigned proxy port must not be persisted"
            );

            harness.inner.proxy.lock().await.stop().await;
            harness.stop_settings_maintenance();
            store.pool().close().await;
        },
    );
}

#[test]
fn occupied_proxy_port_fails_with_the_port_and_setting_location() {
    isolated(
        "occupied_proxy_port_fails_with_the_port_and_setting_location",
        async {
            let (_directory, store, harness) = harness().await;
            let occupied = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = occupied.local_addr().unwrap().port();
            store.set_proxy_port(port).await.unwrap();

            let mut proxy = harness.inner.proxy.lock().await;
            let error = harness
                .start_proxy_locked(&mut proxy, "127.0.0.1:1".parse().unwrap(), None)
                .await
                .unwrap_err();
            let message = error.to_string();

            assert!(message.contains(&port.to_string()), "{message}");
            assert!(message.contains("/settings/ports"), "{message}");
            assert!(message.contains("proxy_port"), "{message}");
            assert!(message.contains("does not fall back"), "{message}");
            assert!(!proxy.running());
            drop(proxy);
            assert_eq!(store.port_settings().await.unwrap().proxy_port, port);
            store.pool().close().await;
        },
    );
}

fn isolated(name: &str, scenario: impl Future<Output = ()>) {
    let name = format!("local_app::port_allocation_tests::{name}");
    if std::env::var(CHILD_CASE).as_deref() == Ok(name.as_str()) {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap()
            .block_on(scenario);
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let output_path = directory.path().join("child.log");
    let output = std::fs::File::create(&output_path).unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &name, "--nocapture"])
        .env(CHILD_CASE, &name)
        .env("HOME", directory.path())
        .env("XDG_CONFIG_HOME", directory.path().join("config"))
        .env("XDG_CACHE_HOME", directory.path().join("cache"))
        .env_remove("BYOK_REQUIRE_DENO")
        .stdout(Stdio::from(output.try_clone().unwrap()))
        .stderr(Stdio::from(output))
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(45);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break Some(status);
        }
        if Instant::now() >= deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    if !status.is_some_and(|status| status.success()) {
        let _ = child.kill();
    }
    let _ = child.wait();
    let output = std::fs::read_to_string(output_path).unwrap();
    assert!(
        status.is_some_and(|status| status.success()),
        "{name}: {status:?}\n{output}"
    );
    // The child name is a string parameter duplicating each `#[test]` function,
    // and libtest exits 0 for a zero-match `--exact` filter. Only the child's
    // own report can prove this scenario actually ran.
    if let Err(reason) = crate::test_support::single_test_report(&output, &name) {
        panic!("{name}: the child did not execute exactly this test: {reason}\n{output}");
    }
}
