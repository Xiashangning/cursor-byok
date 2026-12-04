//! Isolated App startup regressions.
use std::{
    future::Future,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use crate::{config, App, Config};

use super::RUNTIME_DISCOVERY_FILE;

const CHILD_CASE: &str = "BYOK_CACHE_INIT_CHILD";

/// libtest exits 0 when `--exact` matches nothing, so a renamed or moved test
/// must fail here instead of reporting a green no-op. Mirrors the guard in
/// `app_lifecycle.rs`.
fn exactly_one_passed(output: &str) -> bool {
    let summaries = output
        .lines()
        .filter(|line| line.trim_start().starts_with("test result:"))
        .count();
    summaries == 1
        && output
            .lines()
            .any(|line| line.contains("test result: ok. 1 passed; 0 failed; 0 ignored;"))
}

fn isolated_outside_database(name: &str, scenario: impl Future<Output = ()>) {
    isolated_inner(name, true, scenario);
}

fn isolated_inner(name: &str, outside_database: bool, scenario: impl Future<Output = ()>) {
    let test_name = format!("app::cache_init_tests::{name}");
    if std::env::var(CHILD_CASE).as_deref() == Ok(test_name.as_str()) {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap()
            .block_on(scenario);
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let data_dir = directory.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::write(data_dir.join("cache"), "not a directory").unwrap();
    let reserved = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = reserved.local_addr().unwrap().port();
    drop(reserved);
    let output_path = directory.path().join("child.log");
    let output = std::fs::File::create(&output_path).unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", &test_name, "--nocapture"])
        .env(CHILD_CASE, &test_name)
        .env(config::DATA_DIR_ENV, &data_dir)
        .env("HOME", directory.path())
        .env("XDG_CONFIG_HOME", directory.path().join("config"))
        .env("XDG_CACHE_HOME", directory.path().join("cache"))
        .env("CURSOR_LISTEN_ADDR", format!("127.0.0.1:{port}"))
        .env_remove("BYOK_REQUIRE_DENO")
        .env_remove("CURSOR_DATABASE_URL")
        .env_remove("CURSOR_CONSOLE_DIR")
        .env_remove("CURSOR_CONSOLE_PROXY")
        .stdout(Stdio::from(output.try_clone().unwrap()))
        .stderr(Stdio::from(output));
    if outside_database {
        let outside = directory.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        command.env(
            "CURSOR_DATABASE_URL",
            format!("sqlite://{}", outside.join("instance.db").display()),
        );
    }
    let mut child = command.spawn().unwrap();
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
    let output = std::fs::read_to_string(&output_path).unwrap();
    let ran_one = exactly_one_passed(&output);
    assert!(
        status.is_some_and(|status| status.success()) && ran_one,
        "{name}: child did not run exactly one passing test ({status:?})\n{output}"
    );
}

/// A database outside the instance root must fail before the lease, discovery
/// cleanup, or database creation. The child process keeps HOME/data/DB in a
/// temporary directory; the stale discovery file is the observable side effect.
#[test]
fn app_rejects_a_database_outside_the_instance_root_before_side_effects() {
    isolated_outside_database(
        "app_rejects_a_database_outside_the_instance_root_before_side_effects",
        async {
            let data_dir = config::managed_data_dir().unwrap();
            let discovery = data_dir.join(RUNTIME_DISCOVERY_FILE);
            std::fs::write(&discovery, r#"{"pid":1,"port":1,"started_at_ms":1}"#).unwrap();

            let config = Config::from_env().unwrap();
            let outside = config
                .database_url
                .strip_prefix("sqlite://")
                .map(std::path::PathBuf::from)
                .expect("fixture uses a file database URL");
            assert!(!outside.exists());

            let error = App::new(config)
                .await
                .err()
                .expect("a database outside the instance root must be rejected")
                .to_string();
            assert!(error.contains("direct child"), "{error}");
            assert!(
                discovery.is_file(),
                "runtime discovery cleanup must not run before validation"
            );
            assert!(!outside.exists(), "the database must not be created");
            assert!(
                !outside.with_extension("db.lock").exists(),
                "the lease lock must not be created"
            );
            assert!(!data_dir.join("cursor-byok.db").exists());
        },
    );
}
