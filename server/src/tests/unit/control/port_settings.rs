use std::{
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use axum::http::StatusCode;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use super::*;
use crate::store::PortSettingsPatch;

const CHILD_ENV: &str = "BYOK_FIXED_PORT_CHILD";
const CHILD_CASE: &str =
    "control::settings::port_settings_tests::fixed_service_port_uses_app_new_over_http";

async fn service() -> (crate::store::Store, ControlService, tempfile::TempDir) {
    let directory = tempfile::tempdir().unwrap();
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    let service = crate::control::test_support::service_for(store.clone(), directory.path());
    (store, service, directory)
}

#[tokio::test]
async fn fixed_service_port_is_effective_and_rejects_saved_overrides() {
    let (store, mut service, _directory) = service().await;
    service.set_fixed_service_port(4321);

    let ports = service.ports().await.unwrap();
    assert_eq!(ports.service_port, 4321);
    assert!(ports.service_port_fixed);

    let error = service
        .patch_ports(PortSettingsPatch {
            service_port: Some(5000),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert!(error.to_string().contains("CURSOR_LISTEN_ADDR"), "{error}");

    let saved = service
        .patch_ports(PortSettingsPatch {
            proxy_port: Some(5000),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(saved.proxy_port, 5000);
    assert_eq!(saved.service_port, 4321);
    assert!(saved.service_port_fixed);
    store.pool().close().await;
}

#[tokio::test]
async fn zero_service_port_preserves_saved_ports_while_zero_proxy_port_is_allowed() {
    let (store, service, _directory) = service().await;
    service
        .patch_ports(PortSettingsPatch {
            service_port: Some(40001),
            proxy_port: Some(40002),
        })
        .await
        .unwrap();
    let error = service
        .patch_ports(PortSettingsPatch {
            service_port: Some(0),
            proxy_port: Some(0),
        })
        .await
        .unwrap_err();
    assert!(error.to_string().contains("service_port"), "{error}");
    let stored = store.port_settings().await.unwrap();
    assert_eq!((stored.service_port, stored.proxy_port), (40001, 40002));

    let saved = service
        .patch_ports(PortSettingsPatch {
            proxy_port: Some(0),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(saved.proxy_port, 0);
    assert!(!saved.service_port_fixed);
    let json = serde_json::to_value(&saved).unwrap();
    assert!(json.get("service_port_fixed").is_none());
    store.pool().close().await;
}

/// Runs the production `Config::from_env` → `App::new` → `App::bind` wiring in
/// an isolated child process, then talks to the real HTTP router. A test-only
/// setter or a directly built `ControlService` cannot prove this wiring.
#[test]
fn fixed_service_port_uses_app_new_over_http() {
    if std::env::var(CHILD_ENV).as_deref() == Ok(CHILD_CASE) {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap()
            .block_on(fixed_port_app_scenario());
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let output_path = directory.path().join("child.log");
    let output = std::fs::File::create(&output_path).unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", CHILD_CASE, "--nocapture"])
        .env(CHILD_ENV, CHILD_CASE)
        .env(crate::config::DATA_DIR_ENV, directory.path().join("data"))
        .env("HOME", directory.path())
        .env("XDG_CONFIG_HOME", directory.path().join("config"))
        .env("XDG_CACHE_HOME", directory.path().join("cache"))
        .env_remove("CURSOR_LISTEN_ADDR")
        .env_remove("CURSOR_DATABASE_URL")
        .env_remove("CURSOR_CONSOLE_DIR")
        .env_remove("CURSOR_CONSOLE_PROXY")
        .env_remove("BYOK_REQUIRE_DENO")
        .stdout(Stdio::from(output.try_clone().unwrap()))
        .stderr(Stdio::from(output))
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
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
        "fixed-port child did not pass: {status:?}\n{output}"
    );
    // libtest exits 0 when `--exact` matches nothing, so the exit status alone
    // cannot prove the child ran this test: a rename would turn the whole
    // end-to-end scenario into a green no-op.
    if let Err(reason) = crate::test_support::single_test_report(&output, CHILD_CASE) {
        panic!("fixed-port child did not execute exactly {CHILD_CASE}: {reason}\n{output}");
    }
}

async fn fixed_port_app_scenario() {
    // Seed a different saved service port so the HTTP view proves the explicit
    // environment port wins instead of the persisted value. Startup requires the
    // database to be a direct child of the managed data root, so the fixture
    // seeds it there through the same resolver the app uses.
    let data_dir = crate::config::managed_data_dir().unwrap();
    let database_url = format!("sqlite://{}", data_dir.join("seeded.db").display());
    let seeded = crate::store::Store::connect(&database_url).await.unwrap();
    seeded.set_service_port(41000).await.unwrap();
    seeded.pool().close().await;
    std::env::set_var("CURSOR_DATABASE_URL", database_url);

    let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let expected = probe.local_addr().unwrap();
    drop(probe);
    std::env::set_var("CURSOR_LISTEN_ADDR", expected.to_string());

    let config = crate::Config::from_env().unwrap();
    assert_eq!(config.listen_addr, expected);
    assert!(!config.use_persisted_ports);

    let app = crate::App::new(config).await.unwrap();
    let store = app.store();
    let listener = app.bind().await.unwrap();
    assert_eq!(listener.local_addr().unwrap(), expected);
    let shutdown = CancellationToken::new();
    let serving = tokio::spawn(app.serve_on(listener, shutdown.clone()));

    let url = format!("http://{expected}/__byok-api__/api/settings/ports");
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    let ports: Value = client
        .get(&url)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        ports,
        json!({
            "proxy_port": 0,
            "service_port": expected.port(),
            "service_port_fixed": true,
        })
    );

    let response = client
        .patch(&url)
        .json(&json!({"service_port": 40001}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let error: Value = response.json().await.unwrap();
    assert_eq!(error["code"], "invalid_argument");
    assert!(
        error["message"]
            .as_str()
            .unwrap_or_default()
            .contains("CURSOR_LISTEN_ADDR"),
        "{error}"
    );

    let saved: Value = client
        .patch(&url)
        .json(&json!({"proxy_port": 40002}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        saved,
        json!({
            "proxy_port": 40002,
            "service_port": expected.port(),
            "service_port_fixed": true,
        })
    );
    let stored = store.port_settings().await.unwrap();
    assert_eq!(stored.proxy_port, 40002);
    assert_eq!(
        stored.service_port, 41000,
        "explicit CURSOR_LISTEN_ADDR must not overwrite the saved service port"
    );

    shutdown.cancel();
    serving.await.unwrap().unwrap();
}
