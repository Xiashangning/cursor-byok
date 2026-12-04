// Process-isolated tests of App's real serve/serve_on boundaries. The plugin
// cases use production Deno resolution and actual HTTP requests, not an
// alternate App; the bind cases only need the real App wiring.
use std::{
    future::Future,
    net::SocketAddr,
    os::unix::process::CommandExt,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use axum::{routing::get, Router};
use futures_util::FutureExt as _;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

use crate::{
    lease::DatabaseLease,
    store::{NewWorktree, Store, WorktreeState},
    worktree::{ChildIdentity, PrepareChild, WorkspaceKind, WorktreeManager, BEST_OF_N_SUBAGENT},
    App, Config,
};

use crate::plugin::PluginRegistry;

use super::bind_service_listener;

const CHILD_CASE: &str = "BYOK_LIFECYCLE_CHILD";
const ISOLATED_ROOT: &str = "BYOK_ISOLATED_ROOT";

fn assert_isolated_paths() {
    let root = std::path::PathBuf::from(std::env::var(ISOLATED_ROOT).expect("isolated root env"));
    let cache = dirs::cache_dir().expect("cache dir");
    assert!(
        cache.starts_with(&root),
        "cache dir {} escaped isolated root {}",
        cache.display(),
        root.display()
    );
    let data = std::path::PathBuf::from(
        std::env::var(crate::config::DATA_DIR_ENV).expect("isolated data dir env"),
    );
    assert!(
        data.starts_with(&root),
        "data dir {} escaped isolated root {}",
        data.display(),
        root.display()
    );
    let xdg_data =
        std::path::PathBuf::from(std::env::var("XDG_DATA_HOME").expect("isolated XDG_DATA_HOME"));
    assert!(
        xdg_data.starts_with(&root),
        "XDG data dir {} escaped isolated root {}",
        xdg_data.display(),
        root.display()
    );
}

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

fn log_has_summary(path: &std::path::Path) -> bool {
    std::fs::read_to_string(path)
        .map(|output| {
            output
                .lines()
                .any(|line| line.trim_start().starts_with("test result:"))
        })
        .unwrap_or(false)
}

struct ManagedChild {
    child: std::process::Child,
    reaped: bool,
}

impl ManagedChild {
    fn new(child: std::process::Child) -> Self {
        Self {
            child,
            reaped: false,
        }
    }

    /// Never signal a process group after its leader has been reaped.
    fn kill_group(&mut self) {
        assert!(
            !self.reaped,
            "refusing to signal a reaped child's process group"
        );
        let _ = Command::new("kill")
            .args(["-KILL", "--", &format!("-{}", self.child.id())])
            .stderr(Stdio::null())
            .status();
    }

    fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        assert!(!self.reaped, "child waited twice");
        let status = self.child.wait()?;
        self.reaped = true;
        Ok(status)
    }
}

fn listener_config(address: SocketAddr, use_persisted_ports: bool) -> Config {
    Config {
        listen_addr: address,
        database_url: "sqlite::memory:".into(),
        provider_request_timeout: Duration::from_secs(1),
        provider_stream_idle_timeout: Duration::from_secs(1),
        console: None,
        use_persisted_ports,
        access_token: None,
        app_version: "test".into(),
    }
}

#[tokio::test]
async fn occupied_fixed_port_reports_the_port_and_environment() {
    let occupied = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = occupied.local_addr().unwrap();
    let config = listener_config(address, false);
    let error = match bind_service_listener(&config).await {
        Ok(_) => panic!("an occupied fixed port must not fall back to another port"),
        Err(error) => error,
    };
    let message = error.to_string();
    assert!(message.contains(&address.port().to_string()), "{message}");
    assert!(message.contains("CURSOR_LISTEN_ADDR"), "{message}");
    assert!(message.contains("does not fall back"), "{message}");
}

#[tokio::test]
async fn occupied_saved_port_reports_the_port_and_settings_location() {
    let occupied = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = occupied.local_addr().unwrap();
    let config = listener_config(address, true);
    let error = match bind_service_listener(&config).await {
        Ok(_) => panic!("an occupied saved port must not fall back to another port"),
        Err(error) => error,
    };
    let message = error.to_string();
    assert!(message.contains(&address.port().to_string()), "{message}");
    assert!(message.contains("/settings/ports"), "{message}");
    assert!(message.contains("service_port"), "{message}");
    assert!(message.contains("does not fall back"), "{message}");
}

#[tokio::test]
async fn zero_port_still_uses_os_assignment() {
    let config = listener_config("127.0.0.1:0".parse().unwrap(), true);
    let listener = bind_service_listener(&config).await.unwrap();
    assert_ne!(listener.local_addr().unwrap().port(), 0);
}

/// App-level proof that binding never writes the actual port back to the
/// saved setting. The desktop config binds `127.0.0.1:0` when no saved port
/// exists, so the OS-assigned port must stay local to the listener.
#[test]
fn binding_an_os_assigned_port_does_not_write_it_back() {
    isolated_without_deno(
        "binding_an_os_assigned_port_does_not_write_it_back",
        async {
            let config = Config::desktop().unwrap();
            let store = crate::store::Store::connect(&config.database_url)
                .await
                .unwrap();
            store.set_service_port(0).await.unwrap();
            store.pool().close().await;

            let app = App::new(config).await.unwrap();
            let listener = app.bind().await.unwrap();
            assert_ne!(listener.local_addr().unwrap().port(), 0);
            assert_eq!(
                app.store().port_settings().await.unwrap().service_port,
                0,
                "the OS-assigned port must not be persisted"
            );
        },
    );
}

#[test]
fn an_occupied_saved_port_stops_startup_and_keeps_the_setting() {
    isolated_without_deno(
        "an_occupied_saved_port_stops_startup_and_keeps_the_setting",
        async {
            let occupied = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = occupied.local_addr().unwrap().port();
            let config = Config::desktop().unwrap();
            let store = crate::store::Store::connect(&config.database_url)
                .await
                .unwrap();
            store.set_service_port(port).await.unwrap();
            store.pool().close().await;

            let app = App::new(config).await.unwrap();
            let error = match app.bind().await {
                Ok(_) => panic!("an occupied saved port must fail startup"),
                Err(error) => error,
            };
            let message = error.to_string();
            assert!(message.contains(&port.to_string()), "{message}");
            assert!(message.contains("/settings/ports"), "{message}");
            assert_eq!(
                app.store().port_settings().await.unwrap().service_port,
                port,
                "a failed bind must not overwrite the user's saved port"
            );
        },
    );
}

#[test]
fn startup_keeps_paused_and_completed_worktree_ownership() {
    isolated_without_deno(
        "startup_keeps_paused_and_completed_worktree_ownership",
        async {
            let config = Config::desktop().unwrap();
            let store = Store::connect(&config.database_url).await.unwrap();
            let row = |conversation: &str, tool: &str, path: &str| crate::store::NewWorktree {
                conversation_id: conversation.into(),
                parent_conversation_id: "parent".into(),
                parent_tool_call_id: tool.into(),
                current_parent_tool_call_id: tool.into(),
                repo_root: "/repo".into(),
                worktree_path: path.into(),
                branch: format!("cursor/best-of-n/{conversation}"),
                base_commit: "0123456789012345678901234567890123456789".into(),
                remote: false,
                active_request_id: None,
                created_at_ms: 1,
            };
            store
                .insert_worktree(&row("paused", "tool-1", "/repo/wt-paused"))
                .await
                .unwrap();
            store
                .pause_worktree("paused", "paused-request")
                .await
                .unwrap();
            store
                .insert_worktree(&row("completed", "tool-2", "/repo/wt-completed"))
                .await
                .unwrap();
            store
                .complete_worktree("completed", "completed-request", 9)
                .await
                .unwrap();
            store.pool().close().await;

            let app = App::new(config).await.unwrap();
            let store = app.store();
            assert_eq!(
                store.worktree("paused").await.unwrap().unwrap().state(),
                crate::store::WorktreeState::Paused
            );
            assert_eq!(
                store.worktree("completed").await.unwrap().unwrap().state(),
                crate::store::WorktreeState::Completed
            );
        },
    );
}

#[test]
fn startup_reconciles_valid_active_and_keeps_unverifiable_rows() {
    isolated_without_deno(
        "startup_reconciles_valid_active_and_keeps_unverifiable_rows",
        async {
            let config = Config::desktop().unwrap();
            let data_dir = crate::config::managed_data_dir().unwrap();
            let repo = data_dir.join("repo");
            std::fs::create_dir(&repo).unwrap();
            for args in [
                vec!["init", "-q"],
                vec!["config", "user.email", "worktree@example.invalid"],
                vec!["config", "user.name", "Worktree Tests"],
            ] {
                assert!(Command::new("git")
                    .arg("-C")
                    .arg(&repo)
                    .args(args)
                    .status()
                    .unwrap()
                    .success());
            }
            std::fs::write(repo.join("README.md"), "base\n").unwrap();
            for args in [vec!["add", "README.md"], vec!["commit", "-q", "-m", "base"]] {
                assert!(Command::new("git")
                    .arg("-C")
                    .arg(&repo)
                    .args(args)
                    .status()
                    .unwrap()
                    .success());
            }
            let store = Store::connect(&config.database_url).await.unwrap();
            let manager = WorktreeManager::new(store.clone(), data_dir.clone(), None);
            manager
                .prepare_child(PrepareChild {
                    remote_handle: None,
                    conversation_id: "valid".into(),
                    request_id: "r1".into(),
                    identity: ChildIdentity {
                        subagent_kind: BEST_OF_N_SUBAGENT.into(),
                        parent_conversation_id: "parent".into(),
                        parent_tool_call_id: "tool-1".into(),
                    },
                    workspace: WorkspaceKind::Local(repo.canonicalize().unwrap()),
                })
                .await
                .unwrap();
            store
                .insert_worktree(&NewWorktree {
                    conversation_id: "unverifiable".into(),
                    parent_conversation_id: "parent".into(),
                    parent_tool_call_id: "tool-2".into(),
                    current_parent_tool_call_id: "tool-2".into(),
                    repo_root: data_dir.join("gone-repo").to_string_lossy().into_owned(),
                    worktree_path: data_dir
                        .join("gone-repo/.cursor-worktrees/unverifiable")
                        .to_string_lossy()
                        .into_owned(),
                    branch: "cursor/best-of-n/unverifiable".into(),
                    base_commit: "0123456789012345678901234567890123456789".into(),
                    remote: false,
                    active_request_id: Some("r2".into()),
                    created_at_ms: 1,
                })
                .await
                .unwrap();
            store.pool().close().await;

            let app = App::new(config).await.unwrap();
            let store = app.store();
            let valid = store.worktree("valid").await.unwrap().unwrap();
            assert_eq!(valid.state(), WorktreeState::Incomplete);
            assert!(valid.active_request_id.is_none());
            assert!(std::path::Path::new(&valid.worktree_path).is_dir());
            let unverifiable = store.worktree("unverifiable").await.unwrap().unwrap();
            assert_eq!(unverifiable.state(), WorktreeState::Active);
            assert_eq!(unverifiable.active_request_id.as_deref(), Some("r2"));
        },
    );
}

#[test]
fn stale_service_runtime_discovery_is_removed_on_startup() {
    isolated_without_deno(
        "stale_service_runtime_discovery_is_removed_on_startup",
        async {
            let data_dir = crate::config::managed_data_dir().unwrap();
            let file = data_dir.join("service.runtime.json");
            std::fs::write(&file, r#"{"pid":1,"port":1,"started_at_ms":1}"#).unwrap();

            let app = App::new(Config::desktop().unwrap()).await.unwrap();
            assert!(
                !file.exists(),
                "startup must remove stale runtime discovery"
            );
            drop(app);
        },
    );
}

#[test]
fn service_runtime_discovery_tracks_the_bound_port_and_is_removed() {
    isolated_without_deno(
        "service_runtime_discovery_tracks_the_bound_port_and_is_removed",
        async {
            let data_dir = crate::config::managed_data_dir().unwrap();
            let file = data_dir.join("service.runtime.json");
            let config = Config::desktop().unwrap();
            let seeded = crate::store::Store::connect(&config.database_url)
                .await
                .unwrap();
            seeded.set_service_port(0).await.unwrap();
            seeded.pool().close().await;

            let app = App::new(config).await.unwrap();
            let store = app.store();
            let listener = app.bind().await.unwrap();
            let address = listener.local_addr().unwrap();
            let shutdown = CancellationToken::new();
            let serving = tokio::spawn(app.serve_on(listener, shutdown.clone()));
            let record = tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    if let Ok(text) = std::fs::read_to_string(&file) {
                        if let Ok(record) = serde_json::from_str::<serde_json::Value>(&text) {
                            break record;
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("runtime discovery file was never published");

            assert_eq!(record["pid"].as_u64(), Some(u64::from(std::process::id())));
            assert_eq!(
                record["port"].as_u64(),
                Some(u64::from(address.port())),
                "runtime discovery must carry the actual bound port"
            );
            assert_eq!(
                store.port_settings().await.unwrap().service_port,
                0,
                "publishing the runtime port must not write the setting"
            );

            shutdown.cancel();
            serving.await.unwrap().unwrap();
            assert!(
                !file.exists(),
                "serve_on must remove its runtime discovery file"
            );
        },
    );
}

/// `serve_on` must close the local loop before returning. The node process is
/// not started here because the shutdown contract does not require a running bridge;
/// itself is observable through the facade's final-shutdown gate.
#[test]
fn serve_on_shuts_down_the_local_loop_before_returning() {
    isolated_without_deno(
        "serve_on_shuts_down_the_local_loop_before_returning",
        async {
            let config = Config::desktop().unwrap();
            let store = crate::store::Store::connect(&config.database_url)
                .await
                .unwrap();
            store.set_service_port(0).await.unwrap();
            store.pool().close().await;

            let app = App::new(config).await.unwrap();
            let local_loop = app.local_loop().clone();
            let listener = app.bind().await.unwrap();
            let shutdown = CancellationToken::new();
            let serving = tokio::spawn(app.serve_on(listener, shutdown.clone()));
            shutdown.cancel();
            serving.await.unwrap().unwrap();

            let error = match local_loop.ensure_running("test").await {
                Ok(_) => panic!("serve_on must finalize the local loop"),
                Err(error) => error,
            };
            assert_eq!(error.code(), "shutdown-in-progress");
        },
    );
}

/// `serve_on` must close the local loop before plugin settlement and keep the
/// database lease until the App is dropped at return.
#[test]
fn serve_on_orders_local_loop_before_plugin_settlement_and_lease_last() {
    isolated_without_deno(
        "serve_on_orders_local_loop_before_plugin_settlement_and_lease_last",
        async {
            let config = Config::desktop().unwrap();
            let database = config.database_url.clone();
            let store = Store::connect(&database).await.unwrap();
            store.set_service_port(0).await.unwrap();
            store.pool().close().await;

            let app = App::new(config).await.unwrap();
            let local_loop = app.local_loop().clone();
            let listener = app.bind().await.unwrap();
            let shutdown = CancellationToken::new();
            // Hold plugin settlement so the completed earlier steps are observable.
            let settlement = crate::app::settlement_gate().lock().await;
            let serving = tokio::spawn(app.serve_on(listener, shutdown.clone()));
            shutdown.cancel();

            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Err(error) = local_loop.ensure_running("test").await {
                    if error.code() == "shutdown-in-progress" {
                        break;
                    }
                }
                assert!(
                    Instant::now() < deadline,
                    "the local loop must be finalized before plugin settlement"
                );
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert!(
                DatabaseLease::acquire(&database).is_err(),
                "the database lease must stay owned through plugin settlement"
            );

            drop(settlement);
            serving.await.unwrap().unwrap();
            assert!(
                DatabaseLease::acquire(&database).is_ok(),
                "the database lease must be released when serve_on returns"
            );
        },
    );
}

#[test]
#[ignore = "requires Deno and Unix process signals"]
fn serve_on_stops_plugin_workers_before_the_registry_is_dropped() {
    isolated(
        "serve_on_stops_plugin_workers_before_the_registry_is_dropped",
        async {
            let root = tempfile::tempdir().unwrap();
            let app = app(config("plugin-stop")).await;
            // Keep the registry (and its Store/runtime) alive after serve_on
            // returns. If shutdown relied on Drop, the worker map in this clone
            // would still own a live child.
            let plugins = app.plugins.clone();
            let marker = plugins
                .attach_fake_worker_for_test(root.path(), "com.n1.lifecycle")
                .await;
            let pid = plugin_pid(&marker);
            assert!(alive(pid), "fake plugin child must be live before serve_on");
            let listener = app.bind().await.unwrap();
            let stop = CancellationToken::new();
            let serving = tokio::spawn(app.serve_on(listener, stop.clone()));
            stop.cancel();
            serving.await.unwrap().unwrap();
            assert!(
                !alive(pid),
                "serve_on returned with live plugin child {pid} while the test still owns the registry"
            );
            assert!(
                !PluginRegistry::has_process_owner_for_test(),
                "a normal serve_on completion must clear the process owner"
            );
            drop(plugins);
        },
    );
}

/// An abort can interrupt `serve_on` while another task still holds the App's
/// registry (and with it a live worker). Returning from process shutdown must
/// first stop that worker; relying on registry/worker Drop is not enough.
#[test]
#[ignore = "requires Deno and Unix process signals"]
fn process_shutdown_stops_an_app_worker_after_aborting_a_stuck_server() {
    isolated(
        "process_shutdown_stops_an_app_worker_after_aborting_a_stuck_server",
        async {
            let root = tempfile::tempdir().unwrap();
            let app = app(config("plugin-abort")).await;
            let plugins = app.plugins.clone();
            let marker = plugins
                .attach_fake_worker_for_test(root.path(), "com.n2.abort")
                .await;
            let pid = plugin_pid(&marker);
            assert!(alive(pid), "fake plugin child must be live before abort");
            // Keep the App alive: the process endpoint owns its live registry.
            // Stand-in for an in-flight task that outlives the aborted
            // serve_on; without an explicit owner it can never be stopped.
            let held = plugins.clone();
            let (ready, started) = tokio::sync::oneshot::channel();
            let server = tokio::spawn(async move {
                let _held = plugins;
                ready.send(()).unwrap();
                std::future::pending::<crate::Result<()>>().await
            });
            started.await.unwrap();
            let result = crate::app::shutdown_process_with_grace(
                server,
                CancellationToken::new(),
                Duration::ZERO,
            )
            .await;
            assert!(matches!(result, Err(crate::Error::Io(ref error))
                if error.kind() == std::io::ErrorKind::TimedOut));
            assert!(
                !alive(pid),
                "process shutdown returned with live plugin child {pid}"
            );
            drop(held);
        },
    );
}

/// A failed bind is a startup failure, not a running App: the owner and every
/// worker spawned before bind (including quota refresh) must be stopped and
/// the process owner cleared.
#[test]
#[ignore = "requires Deno and Unix process signals"]
fn bind_failure_stops_workers_and_clears_the_process_owner() {
    isolated(
        "bind_failure_stops_workers_and_clears_the_process_owner",
        async {
            let root = tempfile::tempdir().unwrap();
            let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let address = occupied.local_addr().unwrap();
            let mut config = config("plugin-bind-failure");
            config.listen_addr = address;
            let app = app(config).await;
            let plugins = app.plugins.clone();
            let marker = plugins
                .attach_fake_worker_for_test(root.path(), "com.b51.bind-failure")
                .await;
            let pid = plugin_pid(&marker);
            assert!(PluginRegistry::is_process_owner_for_test(&plugins));
            let error = app.bind().await.expect_err("occupied port must fail bind");
            assert!(
                error.to_string().contains(&address.port().to_string()),
                "{error}"
            );
            assert!(
                !alive(pid),
                "bind failure returned with live plugin child {pid}"
            );
            assert!(
                !PluginRegistry::has_process_owner_for_test(),
                "a failed startup must not leave a process owner"
            );
            drop(occupied);
        },
    );
}

/// A failed startup cleanup must survive the App Drop that every host performs
/// after `?`: the owner stays registered and the stop error is delivered once
/// by the process endpoint's next complete settlement.
#[test]
#[ignore = "requires Deno and Unix process signals"]
fn startup_cleanup_failure_keeps_the_process_owner_for_retry() {
    isolated(
        "startup_cleanup_failure_keeps_the_process_owner_for_retry",
        async {
            let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let address = occupied.local_addr().unwrap();
            let mut config = config("plugin-startup-cleanup-failure");
            config.listen_addr = address;
            let app = app(config).await;
            let plugins = app.plugins.clone();
            assert!(PluginRegistry::is_process_owner_for_test(&plugins));
            PluginRegistry::fail_next_shutdown_for_test();

            let error = app.bind().await.expect_err("occupied port must fail bind");
            assert!(
                error.to_string().contains(&address.port().to_string()),
                "{error}"
            );
            // A host returns the bind error with `?`, dropping the App. That
            // Drop must not undo the retained owner.
            drop(app);
            assert!(
                PluginRegistry::is_process_owner_for_test(&plugins),
                "a failed startup cleanup must keep the owner for the process endpoint"
            );

            let server = tokio::spawn(async { Ok::<(), crate::Error>(()) });
            let retry = crate::app::shutdown_process_with_grace(
                server,
                CancellationToken::new(),
                Duration::ZERO,
            )
            .await;
            assert!(
                matches!(retry, Err(crate::Error::Config(ref message))
                    if message.contains("injected plugin shutdown failure")),
                "the retry must deliver the startup stop error once: {retry:?}"
            );
            assert!(
                PluginRegistry::is_process_owner_for_test(&plugins),
                "reporting the startup stop error must not clear the owner"
            );

            let server = tokio::spawn(async { Ok::<(), crate::Error>(()) });
            let third = crate::app::shutdown_process_with_grace(
                server,
                CancellationToken::new(),
                Duration::ZERO,
            )
            .await;
            assert!(third.is_ok(), "unexpected third result: {third:?}");
            assert!(
                !PluginRegistry::has_process_owner_for_test(),
                "a clean settlement after the startup error clears the owner"
            );
            drop(occupied);
        },
    );
}

/// A cleanup panic, not just an Err, must leave the owner registered: hosts
/// drop the App with `?`, and panic unwinding used to skip the disarm.
#[test]
#[ignore = "requires Deno and Unix process signals"]
fn startup_cleanup_panic_keeps_the_process_owner_for_retry() {
    isolated(
        "startup_cleanup_panic_keeps_the_process_owner_for_retry",
        async {
            let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let address = occupied.local_addr().unwrap();
            let mut config = config("plugin-startup-cleanup-panic");
            config.listen_addr = address;
            let app = app(config).await;
            let plugins = app.plugins.clone();
            assert!(PluginRegistry::is_process_owner_for_test(&plugins));
            PluginRegistry::panic_next_shutdown_for_test();

            let result = std::panic::AssertUnwindSafe(app.bind())
                .catch_unwind()
                .await;
            assert!(result.is_err(), "the injected cleanup panic must propagate");
            drop(app);
            assert!(
                PluginRegistry::is_process_owner_for_test(&plugins),
                "a panicking startup cleanup must keep the owner for retry"
            );

            let server = tokio::spawn(async { Ok::<(), crate::Error>(()) });
            let retry = crate::app::shutdown_process_with_grace(
                server,
                CancellationToken::new(),
                Duration::ZERO,
            )
            .await;
            assert!(retry.is_ok(), "unexpected retry result: {retry:?}");
            assert!(
                !PluginRegistry::has_process_owner_for_test(),
                "a successful retry must clear the owner"
            );
            drop(occupied);
        },
    );
}

/// A second App must not silently replace a live process owner. The endpoint
/// stops the registered owner, not whichever App was constructed last.
#[test]
#[ignore = "requires Deno and Unix process signals"]
fn a_second_app_does_not_replace_a_live_process_owner() {
    isolated(
        "a_second_app_does_not_replace_a_live_process_owner",
        async {
            let root_a = tempfile::tempdir().unwrap();
            let root_b = tempfile::tempdir().unwrap();
            let app_a = app(config("plugin-owner-a")).await;
            let plugins_a = app_a.plugins.clone();
            let marker_a = plugins_a
                .attach_fake_worker_for_test(root_a.path(), "com.b51.owner-a")
                .await;
            let pid_a = plugin_pid(&marker_a);
            let app_b = app(config("plugin-owner-b")).await;
            let plugins_b = app_b.plugins.clone();
            let marker_b = plugins_b
                .attach_fake_worker_for_test(root_b.path(), "com.b51.owner-b")
                .await;
            let pid_b = plugin_pid(&marker_b);

            assert!(
                PluginRegistry::is_process_owner_for_test(&plugins_a),
                "the first App must remain the process owner"
            );
            assert!(
                !PluginRegistry::is_process_owner_for_test(&plugins_b),
                "a live owner must not be silently replaced"
            );

            let server = tokio::spawn(std::future::pending::<crate::Result<()>>());
            let result = crate::app::shutdown_process_with_grace(
                server,
                CancellationToken::new(),
                Duration::ZERO,
            )
            .await;
            assert!(matches!(result, Err(crate::Error::Io(ref error))
                if error.kind() == std::io::ErrorKind::TimedOut));
            assert!(
                !alive(pid_a),
                "the registered owner's child must be stopped"
            );
            assert!(
                alive(pid_b),
                "the process endpoint must not stop a non-owner App's child"
            );
            assert!(!PluginRegistry::has_process_owner_for_test());

            plugins_b.shutdown().await.unwrap();
            crate::plugin::finish_reaps().await.unwrap();
            assert!(!alive(pid_b));
        },
    );
}

/// Dropping an App that never started serving releases the process owner; the
/// global slot must not retain the registry for the rest of the process.
#[test]
#[ignore = "requires Deno and Unix process signals"]
fn dropping_an_unserved_app_clears_the_process_owner() {
    isolated("dropping_an_unserved_app_clears_the_process_owner", async {
        let app = app(config("plugin-owner-drop")).await;
        assert!(PluginRegistry::has_process_owner_for_test());
        drop(app);
        assert!(
            !PluginRegistry::has_process_owner_for_test(),
            "an App that never served must not retain the process owner"
        );
    });
}

/// The process owner is cleared only after stop-all and final reap complete.
/// A cancelled shutdown must leave it registered so the next endpoint call can
/// resume instead of skipping plugin cleanup.
#[test]
#[ignore = "requires Deno and Unix process signals"]
fn cancelling_process_shutdown_keeps_the_owner_for_retry() {
    isolated(
        "cancelling_process_shutdown_keeps_the_owner_for_retry",
        async {
            let root = tempfile::tempdir().unwrap();
            let app = app(config("plugin-owner-cancel")).await;
            let plugins = app.plugins.clone();
            let marker = plugins
                .attach_fake_worker_for_test(root.path(), "com.b51.owner-cancel")
                .await;
            let pid = plugin_pid(&marker);
            let gate = plugins
                .gate_next_stop_for_test("com.b51.owner-cancel")
                .await
                .expect("fake worker is in the registry table");

            let server = tokio::spawn(std::future::pending::<crate::Result<()>>());
            let first = tokio::spawn(crate::app::shutdown_process_with_grace(
                server,
                CancellationToken::new(),
                Duration::ZERO,
            ));
            gate.entered.notified().await;
            first.abort();
            let _ = first.await;
            assert!(
                PluginRegistry::is_process_owner_for_test(&plugins),
                "a cancelled process shutdown must keep the owner for retry"
            );

            let server = tokio::spawn(std::future::pending::<crate::Result<()>>());
            let retry = crate::app::shutdown_process_with_grace(
                server,
                CancellationToken::new(),
                Duration::ZERO,
            )
            .await;
            assert!(matches!(retry, Err(crate::Error::Io(ref error))
                if error.kind() == std::io::ErrorKind::TimedOut));
            assert!(!alive(pid), "the retried shutdown must stop the worker");
            assert!(!PluginRegistry::has_process_owner_for_test());
        },
    );
}

/// Dropping an App that never served must not leave a worker held by the
/// background quota refresh. With a weak quota owner the registry/worker are
/// released and the fake child is reaped.
#[test]
#[ignore = "requires Deno and Unix process signals"]
fn dropping_an_unserved_app_stops_its_worker() {
    isolated("dropping_an_unserved_app_stops_its_worker", async {
        let root = tempfile::tempdir().unwrap();
        let app = app(config("plugin-drop-worker")).await;
        let marker = app
            .plugins
            .attach_fake_worker_for_test(root.path(), "com.b51.drop-worker")
            .await;
        let pid = plugin_pid(&marker);
        assert!(alive(pid));
        drop(app);
        wait_until_reaped(pid);
    });
}

/// A plugin stop error must be returned by registry shutdown, and the process
/// owner must survive the failed cleanup so a retry can complete it.
#[test]
#[ignore = "requires Deno and Unix process signals"]
fn shutdown_stop_error_keeps_owner_for_retry() {
    isolated("shutdown_stop_error_keeps_owner_for_retry", async {
        let root = tempfile::tempdir().unwrap();
        let app = app(config("plugin-stop-error")).await;
        let plugins = app.plugins.clone();
        let marker = plugins
            .attach_fake_worker_for_test(root.path(), "com.b51.stop-error")
            .await;
        let pid = plugin_pid(&marker);
        PluginRegistry::fail_next_shutdown_for_test();

        let server = tokio::spawn(async { Ok::<(), crate::Error>(()) });
        let result = crate::app::shutdown_process_with_grace(
            server,
            CancellationToken::new(),
            Duration::ZERO,
        )
        .await;
        assert!(
            matches!(result, Err(crate::Error::Config(ref message))
                    if message.contains("injected plugin shutdown failure")),
            "unexpected result: {result:?}"
        );
        assert!(!alive(pid), "the stop must still run");
        assert!(
            PluginRegistry::is_process_owner_for_test(&plugins),
            "a failed cleanup must keep the owner for retry"
        );

        let server = tokio::spawn(async { Ok::<(), crate::Error>(()) });
        let retry = crate::app::shutdown_process_with_grace(
            server,
            CancellationToken::new(),
            Duration::ZERO,
        )
        .await;
        assert!(retry.is_ok(), "unexpected retry result: {retry:?}");
        assert!(
            !PluginRegistry::has_process_owner_for_test(),
            "a successful retry must clear the owner"
        );
    });
}

/// Two complete process shutdowns are one process-wide settlement. The
/// successful call must not clear the owner while the failing call is still
/// returning its Err; cancelling the waiter must not drop the owner either,
/// and only a later complete retry that really succeeds may clear it.
#[test]
#[ignore = "requires Deno and Unix process signals"]
fn concurrent_process_shutdown_cannot_clear_a_failed_owner() {
    isolated(
        "concurrent_process_shutdown_cannot_clear_a_failed_owner",
        async {
            let app = app(config("plugin-concurrent-owner")).await;
            let plugins = app.plugins.clone();
            assert!(PluginRegistry::is_process_owner_for_test(&plugins));

            super::hold_next_failed_settlement();
            PluginRegistry::fail_next_shutdown_for_test();
            let first_server = tokio::spawn(async { Ok::<(), crate::Error>(()) });
            let first = tokio::spawn(crate::app::shutdown_process_with_grace(
                first_server,
                CancellationToken::new(),
                Duration::ZERO,
            ));
            super::FAILED_SETTLEMENT_ENTERED.notified().await;

            let second_server = tokio::spawn(async { Ok::<(), crate::Error>(()) });
            let mut second = tokio::spawn(crate::app::shutdown_process_with_grace(
                second_server,
                CancellationToken::new(),
                Duration::ZERO,
            ));
            assert!(
                tokio::time::timeout(Duration::from_millis(300), &mut second)
                    .await
                    .is_err(),
                "a successful concurrent shutdown completed inside the failed settlement"
            );
            assert!(
                PluginRegistry::is_process_owner_for_test(&plugins),
                "the owner must survive while the failing settlement is in flight"
            );

            second.abort();
            let _ = second.await;
            assert!(
                PluginRegistry::is_process_owner_for_test(&plugins),
                "cancelling the waiting settlement must not clear the owner"
            );

            super::FAILED_SETTLEMENT_RELEASE.notify_one();
            let error = first
                .await
                .unwrap()
                .expect_err("the injected stop failure must be returned");
            assert!(
                error
                    .to_string()
                    .contains("injected plugin shutdown failure"),
                "unexpected error: {error}"
            );
            assert!(
                PluginRegistry::is_process_owner_for_test(&plugins),
                "a failed complete shutdown must keep the owner for retry"
            );

            let retry_server = tokio::spawn(async { Ok::<(), crate::Error>(()) });
            let retry = crate::app::shutdown_process_with_grace(
                retry_server,
                CancellationToken::new(),
                Duration::ZERO,
            )
            .await;
            assert!(retry.is_ok(), "unexpected retry result: {retry:?}");
            assert!(
                !PluginRegistry::has_process_owner_for_test(),
                "a complete successful retry clears the owner"
            );
        },
    );
}

/// A failed settlement that is cancelled after `plugins.shutdown` returned its
/// error must leave that error for the next complete settlement. The retry
/// reports it exactly once and does not clear the owner; only a further clean
/// settlement clears it.
#[test]
#[ignore = "requires Deno and Unix process signals"]
fn cancelled_failed_settlement_reports_the_stop_error_once() {
    isolated(
        "cancelled_failed_settlement_reports_the_stop_error_once",
        async {
            let app = app(config("plugin-settlement-carry")).await;
            let plugins = app.plugins.clone();
            assert!(PluginRegistry::is_process_owner_for_test(&plugins));

            super::hold_next_failed_settlement();
            PluginRegistry::fail_next_shutdown_for_test();
            let server = tokio::spawn(async { Ok::<(), crate::Error>(()) });
            let first = tokio::spawn(crate::app::shutdown_process_with_grace(
                server,
                CancellationToken::new(),
                Duration::ZERO,
            ));
            super::FAILED_SETTLEMENT_ENTERED.notified().await;
            first.abort();
            let _ = first.await;
            assert!(
                PluginRegistry::is_process_owner_for_test(&plugins),
                "an aborted settlement must keep the owner"
            );

            let server = tokio::spawn(async { Ok::<(), crate::Error>(()) });
            let retry = crate::app::shutdown_process_with_grace(
                server,
                CancellationToken::new(),
                Duration::ZERO,
            )
            .await;
            assert!(
                matches!(retry, Err(crate::Error::Config(ref message))
                    if message.contains("injected plugin shutdown failure")),
                "the retry must report the stop error the aborted settlement already saw: {retry:?}"
            );
            assert!(
                PluginRegistry::is_process_owner_for_test(&plugins),
                "reporting the carried error must not clear the owner"
            );

            let server = tokio::spawn(async { Ok::<(), crate::Error>(()) });
            let third = crate::app::shutdown_process_with_grace(
                server,
                CancellationToken::new(),
                Duration::ZERO,
            )
            .await;
            assert!(third.is_ok(), "unexpected third result: {third:?}");
            assert!(
                !PluginRegistry::has_process_owner_for_test(),
                "a clean settlement after the carried error clears the owner"
            );
        },
    );
}

/// The serving task's own complete settlement must still clear the owner when
/// no plugin worker was ever started; this exercises the settlement lock on
/// the `serve_on` path without any process enumeration.
#[test]
#[ignore = "requires Deno and Unix process signals"]
fn serve_on_completion_clears_the_owner_through_the_settlement() {
    isolated(
        "serve_on_completion_clears_the_owner_through_the_settlement",
        async {
            let app = app(config("plugin-serve-owner")).await;
            assert!(PluginRegistry::has_process_owner_for_test());
            let listener = app.bind().await.unwrap();
            let stop = CancellationToken::new();
            let serving = tokio::spawn(app.serve_on(listener, stop.clone()));
            stop.cancel();
            serving.await.unwrap().unwrap();
            assert!(
                !PluginRegistry::has_process_owner_for_test(),
                "a successful serve_on settlement must clear the process owner"
            );
        },
    );
}

/// Aborting `serve_on` while it is really awaiting its 10s graceful server
/// drain must leave both the published failure and the owner for the process
/// endpoint's retry. The handshake is deterministic: a real held request keeps
/// the production server future pending, and acquiring the settlement lock
/// after the stop error has been published proves `serve_on` has left the
/// settlement and can only be in the real server await.
#[test]
#[ignore = "requires Deno and Unix process signals"]
fn serve_on_abort_at_the_server_await_keeps_the_settlement_error() {
    isolated(
        "serve_on_abort_at_the_server_await_keeps_the_settlement_error",
        async {
            use tokio::io::AsyncWriteExt as _;
            use tokio::sync::Notify;

            let entered = std::sync::Arc::new(Notify::new());
            let release = std::sync::Arc::new(Notify::new());
            let hold_entered = entered.clone();
            let hold_release = release.clone();
            let app = app(config("plugin-serve-abort"))
                .await
                .merge_router(Router::new().route(
                    "/lifecycle-hold",
                    get(move || {
                        let entered = hold_entered.clone();
                        let release = hold_release.clone();
                        async move {
                            entered.notify_one();
                            release.notified().await;
                            "released"
                        }
                    }),
                ));
            let plugins = app.plugins.clone();
            assert!(PluginRegistry::is_process_owner_for_test(&plugins));
            let listener = app.bind().await.unwrap();
            let address = listener.local_addr().unwrap();
            let stop = CancellationToken::new();
            PluginRegistry::fail_next_shutdown_for_test();
            let serving = tokio::spawn(app.serve_on(listener, stop.clone()));

            // A real request keeps one connection active inside the
            // production server future; its handler stays held, so graceful
            // shutdown cannot complete on its own.
            let mut connection = tokio::net::TcpStream::connect(address).await.unwrap();
            connection
                .write_all(b"GET /lifecycle-hold HTTP/1.1\r\nHost: b51\r\n\r\n")
                .await
                .unwrap();
            tokio::time::timeout(Duration::from_secs(5), entered.notified())
                .await
                .expect("the held request must reach its handler");

            stop.cancel();
            tokio::time::timeout(Duration::from_secs(5), async {
                while !super::settlement_failure_pending() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("serve_on must publish the injected stop failure");

            // The failure is published while the settlement lock is held.
            // Acquiring it means `serve_on` has released settlement; the held
            // request keeps it inside the real 10s server await.
            let settlement = super::PROCESS_SETTLEMENT.lock().await;
            assert!(
                !serving.is_finished(),
                "the held request must keep serve_on inside the server await"
            );
            assert!(
                super::settlement_failure_pending(),
                "the settled stop error must be published before the server await"
            );

            serving.abort();
            let aborted = serving.await;
            assert!(
                aborted
                    .expect_err("an aborted serve_on task must not complete")
                    .is_cancelled(),
                "the owned serving task must be joined as cancelled"
            );
            drop(settlement);
            drop(connection);

            assert!(
                PluginRegistry::is_process_owner_for_test(&plugins),
                "an abort inside the server await must keep the owner"
            );
            assert!(
                super::settlement_failure_pending(),
                "the settled stop error must survive the abort"
            );

            let server = tokio::spawn(async { Ok::<(), crate::Error>(()) });
            let retry = crate::app::shutdown_process_with_grace(
                server,
                CancellationToken::new(),
                Duration::ZERO,
            )
            .await;
            assert!(
                matches!(retry, Err(crate::Error::Config(ref message))
                    if message.contains("injected plugin shutdown failure")),
                "the retry must deliver the settled stop error once: {retry:?}"
            );

            let server = tokio::spawn(async { Ok::<(), crate::Error>(()) });
            let third = crate::app::shutdown_process_with_grace(
                server,
                CancellationToken::new(),
                Duration::ZERO,
            )
            .await;
            assert!(third.is_ok(), "unexpected third result: {third:?}");
            assert!(
                !PluginRegistry::has_process_owner_for_test(),
                "a clean settlement after the abort clears the owner"
            );
        },
    );
}

/// `ProcessOwnerGuard::Drop` cannot await the settlement lock. While a
/// settlement is in flight it must leave the owner registered (fail-closed)
/// instead of clearing the slot outside that settlement.
#[test]
#[ignore = "requires Deno and Unix process signals"]
fn dropping_an_unserved_app_cannot_clear_the_owner_during_a_settlement() {
    isolated(
        "dropping_an_unserved_app_cannot_clear_the_owner_during_a_settlement",
        async {
            let app = app(config("plugin-owner-settlement-drop")).await;
            assert!(PluginRegistry::has_process_owner_for_test());
            let settlement = super::PROCESS_SETTLEMENT.lock().await;
            drop(app);
            drop(settlement);
            assert!(
                PluginRegistry::has_process_owner_for_test(),
                "Drop must not clear the owner while a settlement holds the lock"
            );

            let server = tokio::spawn(async { Ok::<(), crate::Error>(()) });
            // The zero-grace check requires the synthetic server to be finished.
            while !server.is_finished() {
                tokio::task::yield_now().await;
            }
            crate::app::shutdown_process_with_grace(
                server,
                CancellationToken::new(),
                Duration::ZERO,
            )
            .await
            .expect("the process endpoint completes the retained owner");
            assert!(!PluginRegistry::has_process_owner_for_test());
        },
    );
}

fn isolated(name: &str, scenario: impl Future<Output = ()>) {
    isolated_with_deno(name, true, scenario);
}

fn isolated_without_deno(name: &str, scenario: impl Future<Output = ()>) {
    isolated_with_deno(name, false, scenario);
}

fn isolated_with_deno(name: &str, require_deno: bool, scenario: impl Future<Output = ()>) {
    let name = format!("app::lifecycle_tests::{name}");
    if std::env::var(CHILD_CASE).as_deref() == Ok(name.as_str()) {
        assert_isolated_paths();
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap()
            .block_on(scenario);
        return;
    }
    run_isolated_child(&name, require_deno).unwrap_or_else(|error| panic!("{error}"));
}

fn run_isolated_child(name: &str, require_deno: bool) -> Result<(), String> {
    let directory = tempfile::tempdir().map_err(|error| format!("temp dir: {error}"))?;
    run_isolated_child_in(directory.path(), name, require_deno)
}

fn run_isolated_child_in(
    directory: &std::path::Path,
    name: &str,
    require_deno: bool,
) -> Result<(), String> {
    let output_path = directory.join("child.log");
    let output =
        std::fs::File::create(&output_path).map_err(|error| format!("child log: {error}"))?;
    let mut command =
        Command::new(std::env::current_exe().map_err(|error| format!("current exe: {error}"))?);
    command
        .args(["--exact", name, "--include-ignored", "--nocapture"])
        .env(CHILD_CASE, name)
        .env(ISOLATED_ROOT, directory)
        .env(crate::config::DATA_DIR_ENV, directory.join("data"))
        .env("HOME", directory)
        .env("XDG_CONFIG_HOME", directory.join("config"))
        .env("XDG_CACHE_HOME", directory.join("cache"))
        .env("XDG_DATA_HOME", directory.join("xdg-data"))
        .env_remove("CURSOR_DATABASE_URL")
        .env_remove("CURSOR_LISTEN_ADDR")
        .env_remove("CURSOR_CONSOLE_DIR")
        .env_remove("CURSOR_CONSOLE_PROXY")
        .process_group(0)
        .stdout(Stdio::from(output.try_clone().unwrap()))
        .stderr(Stdio::from(output));
    if require_deno {
        command.env("BYOK_REQUIRE_DENO", "1");
    } else {
        command.env_remove("BYOK_REQUIRE_DENO");
    }
    let mut child = ManagedChild::new(
        command
            .spawn()
            .map_err(|error| format!("spawn {name}: {error}"))?,
    );
    let deadline = Instant::now() + Duration::from_secs(45);
    // Observe completion from the child log, not try_wait: the latter reaps
    // the leader, after which its PGID must never be signalled.
    let timed_out = loop {
        if log_has_summary(&output_path) {
            break false;
        }
        if Instant::now() >= deadline {
            break true;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let output = std::fs::read_to_string(&output_path).unwrap_or_default();
    let summary_ok = exactly_one_passed(&output);
    if timed_out || !summary_ok {
        // Still unreaped: safe to signal this group, including descendants.
        child.kill_group();
    }
    if timed_out {
        let status = child
            .wait()
            .map_err(|error| format!("wait {name}: {error}"))?;
        return Err(format!("{name}: timed out ({status:?})\n{output}"));
    }
    if !summary_ok {
        let status = child
            .wait()
            .map_err(|error| format!("wait {name}: {error}"))?;
        return Err(format!(
            "{name}: child did not run exactly one passing test ({status:?})\n{output}"
        ));
    }
    // A passing summary is the libtest terminal line. Kill this driver-owned
    // process group before reaping the leader: only an unreaped leader still
    // owns the PGID, so reaping first could leave descendants behind a reused
    // id. The group is created by this driver, never discovered by scanning.
    child.kill_group();
    let status = child
        .wait()
        .map_err(|error| format!("wait {name}: {error}"))?;
    use std::os::unix::process::ExitStatusExt;
    if !status.success() && status.signal() != Some(9) {
        return Err(format!("{name}: {status:?}\n{output}"));
    }
    Ok(())
}

/// A reaped leader no longer owns its PGID; the app cleanup guard must refuse
/// to signal it.
#[test]
fn managed_child_refuses_a_group_signal_after_reap() {
    let mut command = Command::new("/bin/sh");
    command
        .args(["-c", "exit 0"])
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = ManagedChild::new(command.spawn().unwrap());
    assert!(child.wait().unwrap().success());
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| child.kill_group()));
    assert!(
        result.is_err(),
        "a reaped child's process group must not be signalled"
    );
}

/// The app driver must reject a real child that runs zero tests.
#[test]
fn app_isolated_driver_rejects_a_zero_match_child() {
    let error =
        run_isolated_child("app::lifecycle_tests::definitely_missing_case", false).unwrap_err();
    assert!(
        error.contains("did not run exactly one passing test"),
        "{error}"
    );
    assert!(error.contains("0 passed"), "{error}");
}

/// The probe passes (a real libtest summary) but leaves a detached descendant
/// in the process group created by the driver.
#[test]
#[ignore = "executed only by the isolation driver test"]
// The driver test kills this process group and reaps the descendant; the probe
// must leave the child running so that path can be observed.
#[allow(clippy::zombie_processes)]
fn isolated_driver_summary_with_a_descendant_probe() {
    if let Ok(root) = std::env::var(ISOLATED_ROOT) {
        let descendant = Command::new("/bin/sleep").arg("60").spawn().unwrap();
        std::fs::write(
            std::path::Path::new(&root).join("descendant.pid"),
            descendant.id().to_string(),
        )
        .unwrap();
    }
}

/// A successful summary is not proof that the child tree is gone. The driver
/// must kill its own process group before reaping the leader; the pid checked
/// here is the probe child created by this test, never a discovered process.
#[test]
fn app_isolated_driver_reaps_descendants_after_a_successful_summary() {
    let directory = tempfile::tempdir().unwrap();
    run_isolated_child_in(
        directory.path(),
        "app::lifecycle_tests::isolated_driver_summary_with_a_descendant_probe",
        false,
    )
    .unwrap();
    let pid = std::fs::read_to_string(directory.path().join("descendant.pid")).unwrap();
    let pid: u32 = pid.trim().parse().unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while alive(pid) {
        assert!(
            Instant::now() < deadline,
            "descendant {pid} survived a successful child summary"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn config(label: &str) -> Config {
    let mut config = Config::from_env().unwrap();
    config.listen_addr = "127.0.0.1:0".parse().unwrap();
    config.database_url = format!(
        "sqlite://{}",
        crate::config::managed_data_dir()
            .unwrap()
            .join(format!("{label}.db"))
            .display()
    );
    config.console = None;
    config.access_token = Some("lifecycle-lifecycle-only".into());
    config
}

async fn app(config: Config) -> App {
    App::new(config).await.unwrap()
}

fn plugin_pid(marker: &std::path::Path) -> u32 {
    let marker = marker.to_string_lossy();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let output = Command::new("ps")
            .args(["-axo", "pid=,ppid=,command="])
            .output()
            .unwrap();
        let output = String::from_utf8(output.stdout).unwrap();
        if let Some(pid) = output.lines().find_map(|line| {
            let mut fields = line.split_whitespace();
            let pid = fields.next()?.parse::<u32>().ok()?;
            let parent = fields.next()?.parse::<u32>().ok()?;
            (parent == std::process::id() && line.contains(marker.as_ref())).then_some(pid)
        }) {
            return pid;
        }
        assert!(
            Instant::now() < deadline,
            "fake plugin worker '{}' never appeared",
            marker
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success()
}

fn wait_until_reaped(pid: u32) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while alive(pid) {
        assert!(
            Instant::now() < deadline,
            "plugin child {pid} was not reaped within the deadline"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}
