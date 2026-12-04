use crate::{
    model::{NewLlmCall, ProviderType},
    provider::{CallRecorder, FinishReason},
    store::Store,
};

use super::*;
#[path = "logging_deno.rs"]
mod logging_deno;
#[path = "worker_deno.rs"]
mod worker_deno;
#[path = "worker_recovery.rs"]
mod worker_recovery;
#[path = "worker_streams.rs"]
mod worker_streams;

const ISOLATED_CHILD: &str = "BYOK_PLUGIN_WORKER_CHILD";
const ISOLATED_ROOT: &str = "BYOK_ISOLATED_ROOT";

// Reap a test-owned child outside tokio, so the next `try_wait`
// deterministically observes an identity/wait failure. Only the pid this test
// spawned is passed.
#[cfg(unix)]
unsafe extern "C" {
    fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
}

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

#[cfg(unix)]
fn set_process_group(command: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;
    command.process_group(0);
}

#[cfg(not(unix))]
fn set_process_group(_: &mut std::process::Command) {}

struct ChildProcess {
    child: std::process::Child,
    reaped: bool,
}

impl ChildProcess {
    fn new(child: std::process::Child) -> Self {
        Self {
            child,
            reaped: false,
        }
    }

    /// Never signal a process group after its leader has been reaped: the
    /// PGID may already have been reused. Every cleanup kill happens while
    /// this owner is still unreaped.
    fn kill_group(&mut self) {
        assert!(
            !self.reaped,
            "refusing to signal a reaped child's process group"
        );
        #[cfg(unix)]
        {
            let _ = std::process::Command::new("kill")
                .args(["-KILL", "--", &format!("-{}", self.child.id())])
                .stderr(std::process::Stdio::null())
                .status();
        }
        #[cfg(not(unix))]
        {
            let _ = self.child.kill();
        }
    }

    fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        assert!(!self.reaped, "child waited twice");
        let status = self.child.wait()?;
        self.reaped = true;
        Ok(status)
    }

    #[cfg(not(unix))]
    fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        assert!(!self.reaped, "reaped child polled again");
        let status = self.child.try_wait()?;
        if status.is_some() {
            self.reaped = true;
        }
        Ok(status)
    }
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

fn run_child_exact_in(
    directory: &std::path::Path,
    name: &str,
    timeout: Duration,
) -> Result<String, String> {
    let log_path = directory.join("child.log");
    let log = std::fs::File::create(&log_path).map_err(|error| format!("child log: {error}"))?;
    let stderr = log
        .try_clone()
        .map_err(|error| format!("child log clone: {error}"))?;
    let mut command = std::process::Command::new(
        std::env::current_exe().map_err(|error| format!("current exe: {error}"))?,
    );
    command
        .args(["--exact", name, "--include-ignored", "--nocapture"])
        .env(ISOLATED_CHILD, name)
        .env(ISOLATED_ROOT, directory)
        .env(crate::config::DATA_DIR_ENV, directory.join("data"))
        .env("HOME", directory)
        .env("XDG_CONFIG_HOME", directory.join("config"))
        .env("XDG_CACHE_HOME", directory.join("cache"))
        .env("XDG_DATA_HOME", directory.join("xdg-data"))
        .env("BYOK_REQUIRE_DENO", "0")
        .env_remove("CURSOR_DATABASE_URL")
        .env_remove("CURSOR_LISTEN_ADDR")
        .env_remove("CURSOR_CONSOLE_DIR")
        .env_remove("CURSOR_CONSOLE_PROXY")
        .stdout(std::process::Stdio::from(log))
        .stderr(std::process::Stdio::from(stderr));
    set_process_group(&mut command);
    let mut child = ChildProcess::new(
        command
            .spawn()
            .map_err(|error| format!("spawn {name}: {error}"))?,
    );
    let deadline = Instant::now() + timeout;
    // Observe completion from the child log, not try_wait: the latter reaps
    // the leader, after which its PGID must never be signalled.
    let timed_out = loop {
        if log_has_summary(&log_path) {
            break false;
        }
        if Instant::now() >= deadline {
            break true;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let output = std::fs::read_to_string(&log_path).unwrap_or_default();
    let summary_ok = exactly_one_passed(&output);
    if timed_out || !summary_ok {
        // Still unreaped: safe to signal this group, including descendants.
        child.kill_group();
    }
    if timed_out {
        let status = child
            .wait()
            .map_err(|error| format!("wait {name}: {error}"))?;
        return Err(format!(
            "child {name} timed out after {timeout:?} ({status:?}):\n{output}"
        ));
    }
    if !summary_ok {
        let status = child
            .wait()
            .map_err(|error| format!("wait {name}: {error}"))?;
        return Err(format!(
            "child {name} did not run exactly one passing test ({status:?}):\n{output}"
        ));
    }
    // A passing summary is the libtest terminal line. Kill this driver-owned
    // process group before reaping the leader: only an unreaped leader still
    // owns the PGID, so reaping first could leave descendants behind a
    // reusable id. The group is created by this driver, never discovered by a
    // system-wide process scan.
    #[cfg(unix)]
    {
        child.kill_group();
        let status = child
            .wait()
            .map_err(|error| format!("wait {name}: {error}"))?;
        use std::os::unix::process::ExitStatusExt;
        if !status.success() && status.signal() != Some(9) {
            return Err(format!("child {name} exited with {status}:\n{output}"));
        }
        Ok(output)
    }
    // Windows has no owned POSIX process group here; keep the natural-exit
    // behavior and do not claim descendant cleanup.
    #[cfg(not(unix))]
    {
        let exit_deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match child
                .try_wait()
                .map_err(|error| format!("wait {name}: {error}"))?
            {
                Some(status) if status.success() => return Ok(output),
                Some(status) => {
                    return Err(format!("child {name} exited with {status}:\n{output}"))
                }
                None if Instant::now() >= exit_deadline => {
                    child.kill_group();
                    let status = child
                        .wait()
                        .map_err(|error| format!("wait {name}: {error}"))?;
                    return Err(format!(
                        "child {name} did not exit after its summary ({status:?}):\n{output}"
                    ));
                }
                None => std::thread::sleep(Duration::from_millis(20)),
            }
        }
    }
}

fn run_child_exact(name: &str, timeout: Duration) -> Result<String, String> {
    let directory = tempfile::tempdir().map_err(|error| format!("temp dir: {error}"))?;
    run_child_exact_in(directory.path(), name, timeout)
}

/// Runs a reaper-global test in its own process. The worker tests exercise the
/// process-wide reaper table, stop counter, and one-shot faults; libtest's
/// default parallel mode would let unrelated tests drain or consume them.
fn isolated(name: &str, scenario: impl std::future::Future<Output = ()>) {
    let name = format!("plugin::worker::tests::{name}");
    if std::env::var(ISOLATED_CHILD).as_deref() == Ok(name.as_str()) {
        assert_isolated_paths();
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap()
            .block_on(scenario);
        return;
    }
    run_child_exact(&name, Duration::from_secs(45)).unwrap_or_else(|error| panic!("{error}"));
}

#[test]
fn isolated_driver_rejects_a_zero_match_child() {
    let error = run_child_exact(
        "plugin::worker::tests::definitely_missing_case",
        Duration::from_secs(10),
    )
    .unwrap_err();
    assert!(
        error.contains("did not run exactly one passing test") && error.contains("0 passed"),
        "{error}"
    );
}

#[test]
#[ignore = "executed only by the isolation driver test"]
fn isolated_driver_ignored_child_probe() {}

#[test]
fn isolated_driver_runs_an_ignored_child() {
    let output = run_child_exact(
        "plugin::worker::tests::isolated_driver_ignored_child_probe",
        Duration::from_secs(10),
    )
    .unwrap();
    assert!(output.contains("1 passed"), "{output}");
}

#[test]
#[ignore = "executed only by the isolation driver test"]
fn isolated_driver_eleven_passed_child_probe() {
    if std::env::var(ISOLATED_ROOT).is_ok() {
        use std::io::Write as _;
        println!(
            "test result: ok. 11 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s"
        );
        std::io::stdout().flush().unwrap();
        std::process::exit(0);
    }
}

#[test]
fn isolated_driver_rejects_an_eleven_passed_summary() {
    let error = run_child_exact(
        "plugin::worker::tests::isolated_driver_eleven_passed_child_probe",
        Duration::from_secs(10),
    )
    .unwrap_err();
    assert!(
        error.contains("did not run exactly one passing test"),
        "{error}"
    );
    assert!(error.contains("11 passed"), "{error}");
}

#[test]
#[ignore = "executed only by the isolation driver test"]
fn isolated_driver_paths_child_probe() {
    if std::env::var(ISOLATED_ROOT).is_ok() {
        assert_isolated_paths();
    }
}

#[test]
fn isolated_driver_asserts_temp_paths() {
    run_child_exact(
        "plugin::worker::tests::isolated_driver_paths_child_probe",
        Duration::from_secs(10),
    )
    .unwrap();
}

#[cfg(unix)]
fn process_running(pid: u32) -> bool {
    let output = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    let state = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    !state.is_empty() && !state.starts_with('Z')
}

#[cfg(unix)]
/// Targeted liveness probe for a pid this test created itself. This is not a
/// process enumeration and never inspects an unrelated process.
fn process_exists(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

#[cfg(unix)]
#[test]
#[ignore = "executed only by the isolation driver test"]
fn isolated_driver_timeout_child_probe() {
    if let Ok(root) = std::env::var(ISOLATED_ROOT) {
        std::fs::write(
            std::path::Path::new(&root).join("timeout.pid"),
            std::process::id().to_string(),
        )
        .unwrap();
        std::thread::sleep(Duration::from_secs(60));
    }
}

#[cfg(unix)]
#[test]
fn isolated_driver_times_out_and_kills_the_child_group() {
    let directory = tempfile::tempdir().unwrap();
    let error = run_child_exact_in(
        directory.path(),
        "plugin::worker::tests::isolated_driver_timeout_child_probe",
        Duration::from_millis(300),
    )
    .unwrap_err();
    assert!(error.contains("timed out"), "{error}");
    let pid = std::fs::read_to_string(directory.path().join("timeout.pid")).unwrap();
    let pid: u32 = pid.trim().parse().unwrap();
    assert!(!process_running(pid), "timed-out child {pid} survived");
}

#[cfg(unix)]
#[test]
#[ignore = "executed only by the isolation driver test"]
// The driver test kills this process group and reaps the child; the probe must
// leave it running so that failure path can be observed.
#[allow(clippy::zombie_processes)]
fn isolated_driver_failure_child_probe() {
    if let Ok(root) = std::env::var(ISOLATED_ROOT) {
        let child = std::process::Command::new("/bin/sleep")
            .arg("60")
            .spawn()
            .unwrap();
        std::fs::write(
            std::path::Path::new(&root).join("failure.pid"),
            child.id().to_string(),
        )
        .unwrap();
        panic!("injected isolated child failure");
    }
}

#[cfg(unix)]
#[test]
#[ignore = "executed only by the isolation driver test"]
// The driver test kills this process group and reaps the descendant; the probe
// must leave the child running so that path can be observed.
#[allow(clippy::zombie_processes)]
fn isolated_driver_summary_with_a_descendant_probe() {
    if let Ok(root) = std::env::var(ISOLATED_ROOT) {
        // This probe passes (libtest prints the summary) but leaves a detached
        // descendant in the driver-owned process group.
        let descendant = std::process::Command::new("/bin/sleep")
            .arg("60")
            .spawn()
            .unwrap();
        std::fs::write(
            std::path::Path::new(&root).join("descendant.pid"),
            descendant.id().to_string(),
        )
        .unwrap();
    }
}

/// A successful summary is not proof that the child tree is gone. The driver
/// must kill its own process group before reaping the leader; the descendant
/// pid here is our own probe child, never a discovered system process.
#[cfg(unix)]
#[test]
fn isolated_driver_reaps_descendants_after_a_successful_summary() {
    let directory = tempfile::tempdir().unwrap();
    run_child_exact_in(
        directory.path(),
        "plugin::worker::tests::isolated_driver_summary_with_a_descendant_probe",
        Duration::from_secs(10),
    )
    .unwrap();
    let pid = std::fs::read_to_string(directory.path().join("descendant.pid")).unwrap();
    let pid: u32 = pid.trim().parse().unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while process_exists(pid) {
        assert!(
            Instant::now() < deadline,
            "descendant {pid} survived a successful child summary"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(unix)]
#[test]
fn isolated_driver_kills_the_child_group_after_failure() {
    let directory = tempfile::tempdir().unwrap();
    let error = run_child_exact_in(
        directory.path(),
        "plugin::worker::tests::isolated_driver_failure_child_probe",
        Duration::from_secs(10),
    )
    .unwrap_err();
    assert!(
        error.contains("did not run exactly one passing test") || error.contains("exited with"),
        "{error}"
    );
    let pid = std::fs::read_to_string(directory.path().join("failure.pid")).unwrap();
    let pid: u32 = pid.trim().parse().unwrap();
    assert!(
        !process_running(pid),
        "failed child's daemon {pid} survived"
    );
}

/// A reaped leader no longer owns its PGID; the cleanup guard must refuse to
/// signal it. The zero-match driver above exercises the real cleanup path.
#[cfg(unix)]
#[test]
fn child_cleanup_refuses_a_group_signal_after_reap() {
    let mut command = std::process::Command::new("/bin/sh");
    command
        .args(["-c", "exit 0"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut child = ChildProcess::new(command.spawn().unwrap());
    let status = child.wait().unwrap();
    assert!(status.success());
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| child.kill_group()));
    assert!(
        result.is_err(),
        "a reaped child's process group must not be signalled"
    );
}

#[tokio::test]
#[ignore = "requires deno"]
async fn resource_actions_keep_worker_cancellation_isolated() {
    let executable = std::path::PathBuf::from("deno");
    let directory = tempfile::tempdir().unwrap();
    let entry_path = directory.path().join("main.ts");
    std::fs::write(
        &entry_path,
        include_str!("../../fixtures/plugin/resource_actions.ts"),
    )
    .unwrap();
    let loader =
        super::super::definition::PluginDefinitionLoader::for_test(directory.path()).unwrap();
    let definition = loader
        .load(&executable, directory.path(), &entry_path)
        .await
        .unwrap();
    assert_eq!(definition.resources[0].actions.len(), 3);
    let entry = PluginEntry {
            directory: directory.path().to_owned(), entry: entry_path,
            manifest: serde_json::from_value(serde_json::json!({
                "apiVersion": 1, "id": "dev.actions", "name": "Actions", "version": "1.0.0", "icon": "unused.svg", "entry": "main.ts"
            })).unwrap(), definition, icon: String::new(),
        };
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let id = "plugin:dev.actions/provider/model";
    let over = crate::store::PluginModelOverride {
        display_name: Some("Custom model".into()),
        ..Default::default()
    };
    store
        .set_plugin_model_override(id, over.clone())
        .await
        .unwrap();
    store
        .set_disabled_plugin_models(&std::collections::HashSet::from([id.to_owned()]))
        .await
        .unwrap();
    let worker = PluginWorker::new(&entry, executable, loader, store.clone());
    let params = serde_json::json!({"resourceType": "account", "actionId": "wait", "resource": {"id": "fixture", "type": "account", "key": "fixture", "privateData": {}, "state": {"status": "ready"}}});
    let cancellation = CancellationToken::new();
    let mut waiting = worker
        .invoke_streaming(
            "resource.action",
            params.clone(),
            cancellation.clone(),
            None,
        )
        .await
        .unwrap();
    let mut details = params;
    details["actionId"] = "details".into();
    let value = worker
        .invoke("resource.action", details.clone(), CancellationToken::new())
        .await
        .unwrap();
    let result: super::super::descriptor::ResourceActionResult =
        serde_json::from_value(value).unwrap();
    assert!(result.patch.is_some());
    let response = super::super::descriptor::ResourceActionResponse::from(result);
    assert!(!serde_json::to_string(&response).unwrap().contains("token"));
    cancellation.cancel();
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(5), waiting.recv())
            .await
            .unwrap(),
        Some(WorkerStreamItem::Result(Err(Error::Cancelled)))
    ));
    assert!(worker.inner.host.invocations.lock().await.is_empty());
    assert!(worker
        .invoke("resource.action", details.clone(), CancellationToken::new())
        .await
        .is_ok());
    let mut crashing = details.clone();
    crashing["actionId"] = "crash".into();
    assert!(worker
        .invoke("resource.action", crashing, CancellationToken::new())
        .await
        .is_err());
    {
        let mut process = worker.inner.process.lock().await;
        process.as_mut().unwrap().child.wait().await.unwrap();
    }
    assert!(
        worker
            .invoke("resource.action", details.clone(), CancellationToken::new())
            .await
            .is_ok(),
        "a new process generation must survive the old stdout EOF"
    );
    assert_eq!(
        store.plugin_model_overrides().await.unwrap().get(id),
        Some(&over)
    );
    assert!(store.disabled_plugin_models().await.unwrap().contains(id));
    let _ = worker.stop().await;
}

async fn recorder(detailed: bool, call_id: &str) -> (tempfile::TempDir, Store, CallRecorder) {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("test.db").display()
    ))
    .await
    .unwrap();
    store.set_detailed_logging(detailed).await.unwrap();
    let recorder = CallRecorder::start(
        store.clone(),
        NewLlmCall {
            call_id: call_id.into(),
            invocation_id: "invocation".into(),
            conversation_id: "conversation".into(),
            provider_call_index: 0,
            model_hash: Some("plugin:test/provider/model".into()),
            provider_type: ProviderType::Plugin,
            provider_url: "plugin://test/provider".into(),
            request_type: ProviderType::Plugin,
            request_url: "plugin://test/provider".into(),
            model_id: "model".into(),
            display_name: "Model".into(),
            reasoning_effort: None,
            context_window_tokens: None,
            fast: false,
            message_count: 1,
            tool_count: 0,
            detailed: false,
        },
    )
    .await
    .unwrap();
    (directory, store, recorder)
}

fn network_params() -> serde_json::Value {
    serde_json::json!({
        "purpose": "model",
        "url": "https://example.com/v1/responses",
        "method": "POST",
        "headers": {
            "Authorization": "Bearer secret",
            "X-Api-Key": "secret-key",
            "Cookie": "session=secret",
            "content-type": "application/json",
            "x-client-request-id": "request-1"
        },
        "body": "{\"model\":\"test\",\"stream\":true}"
    })
}

async fn host_with_recorder(store: Store, recorder: CallRecorder) -> HostContext {
    let invocations = Arc::new(Mutex::new(HashMap::new()));
    let (sender, _) = mpsc::unbounded_channel();
    invocations.lock().await.insert(
        "invocation".into(),
        Arc::new(InvocationState {
            method: "provider.invoke".into(),
            generation: "test".into(),
            sender,
            cancellation: CancellationToken::new(),
            network_cancellation: CancellationToken::new(),
            recorder: Some(recorder),
        }),
    );
    HostContext {
        plugin_id: "test".into(),
        network_hosts: Arc::new(HashSet::from(["example.com".into()])),
        store,
        invocations,
        streams: Arc::new(Mutex::new(HashMap::new())),
    }
}

#[test]
fn recorded_plugin_request_redacts_credentials_and_unrecognized_headers() {
    let mut params = network_params();
    params["headers"]["x-arbitrary-credential"] = "header-secret".into();
    params["body"] = r#"{"model":"test","access_token":"access-secret","nested":{"refreshToken":"refresh-secret","password":"password-secret"}}"#.into();
    let (headers, body) = recorded_network_request(&params).unwrap();
    let serialized = serde_json::to_string(&(headers, body.clone())).unwrap();
    for secret in [
        "header-secret",
        "access-secret",
        "refresh-secret",
        "password-secret",
    ] {
        assert!(!serialized.contains(secret), "leaked {secret}");
    }
    assert_eq!(body["model"], "test");
}

#[test]
fn recorded_plugin_request_omits_sensitive_headers() {
    let (headers, body) = recorded_network_request(&network_params()).unwrap();

    assert_eq!(
        headers,
        serde_json::json!({
            "content-type": "application/json",
            "x-client-request-id": "request-1"
        })
    );
    assert_eq!(body, serde_json::json!({ "model": "test", "stream": true }));
}

#[tokio::test]
async fn detailed_plugin_network_recording_persists_request_and_raw_response() {
    let (_directory, store, recorder) = recorder(true, "detailed-plugin").await;
    let host = host_with_recorder(store.clone(), recorder.clone()).await;
    let params = network_params();
    let (_, _, first_recorder) = host.request("invocation", &params).await.unwrap();
    let (_, _, second_recorder) = host.request("invocation", &params).await.unwrap();
    let (_, body) = recorded_network_request(&params).unwrap();

    assert!(first_recorder.is_some());
    assert!(
        second_recorder.is_some(),
        "a declared sequential model retry starts a fresh recorded attempt"
    );
    recorder.response_headers(200).await.unwrap();
    recorder
        .response_chunk(b"data: {\"type\":\"response.created\"}\n\n")
        .await
        .unwrap();
    recorder.response_chunk(b"data: [DONE]\n\n").await.unwrap();
    recorder.completed(FinishReason::Stop).await.unwrap();

    let request = store
        .llm_call_request("detailed-plugin")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        request.headers,
        serde_json::json!({
            "content-type": "application/json",
            "x-client-request-id": "request-1"
        })
    );
    assert_eq!(request.body, body);
    let chunks = store.llm_call_chunks("detailed-plugin").await.unwrap();
    let expected_response = "data: {\"type\":\"response.created\"}\n\ndata: [DONE]\n\n";
    assert_eq!(chunks.len(), 2);
    assert_eq!(
        chunks
            .iter()
            .map(|chunk| chunk.data.as_str())
            .collect::<String>(),
        expected_response
    );
    let summary = store.llm_call("detailed-plugin").await.unwrap().unwrap();
    assert_eq!(summary.http_status, Some(200));
    assert_eq!(summary.stream_event_count, 2);
    assert_eq!(summary.response_bytes, expected_response.len() as i64);
    assert!(summary.detailed);
}

#[tokio::test]
async fn detailed_failover_rewrites_the_attempt_without_primary_key_errors() {
    let (_directory, store, recorder) = recorder(true, "detailed-failover").await;
    let first = host_with_recorder(store.clone(), recorder.clone()).await;
    let mut first_params = network_params();
    first_params["body"] = "{\"attempt\":1}".into();
    assert!(first
        .request("invocation", &first_params)
        .await
        .unwrap()
        .2
        .is_some());
    recorder.response_headers(429).await.unwrap();
    recorder.response_chunk(b"first-attempt").await.unwrap();

    let second = host_with_recorder(store.clone(), recorder.clone()).await;
    let mut second_params = network_params();
    second_params["body"] = "{\"attempt\":2}".into();
    assert!(second
        .request("invocation", &second_params)
        .await
        .unwrap()
        .2
        .is_some());
    recorder.response_headers(200).await.unwrap();
    recorder.response_chunk(b"second-attempt").await.unwrap();
    recorder.completed(FinishReason::Stop).await.unwrap();

    let request = store
        .llm_call_request("detailed-failover")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(request.body, serde_json::json!({"attempt": 2}));
    let chunks = store.llm_call_chunks("detailed-failover").await.unwrap();
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].data, "second-attempt");
    assert_eq!(
        store
            .llm_call("detailed-failover")
            .await
            .unwrap()
            .unwrap()
            .http_status,
        Some(200)
    );
}

#[tokio::test]
async fn standard_plugin_network_recording_keeps_metrics_without_payloads() {
    let (_directory, store, recorder) = recorder(false, "standard-plugin").await;
    let host = host_with_recorder(store.clone(), recorder.clone()).await;
    let params = network_params();
    let (_, body) = recorded_network_request(&params).unwrap();
    let request_bytes = serde_json::to_string(&body).unwrap().len() as i64;
    let response = b"data: [DONE]\n\n";

    let (_, _, observed) = host.request("invocation", &params).await.unwrap();
    assert!(observed.is_some());
    recorder.response_headers(204).await.unwrap();
    recorder.response_chunk(response).await.unwrap();
    recorder.completed(FinishReason::Stop).await.unwrap();

    assert!(store
        .llm_call_request("standard-plugin")
        .await
        .unwrap()
        .is_none());
    assert!(store
        .llm_call_chunks("standard-plugin")
        .await
        .unwrap()
        .is_empty());
    let summary = store.llm_call("standard-plugin").await.unwrap().unwrap();
    assert_eq!(summary.http_status, Some(204));
    assert_eq!(summary.request_bytes, Some(request_bytes));
    assert_eq!(summary.response_bytes, response.len() as i64);
    assert_eq!(summary.stream_event_count, 1);
    assert!(!summary.detailed);
}

#[tokio::test]
async fn result_cleanup_cancels_network_tasks_and_preserves_new_generation() {
    let (_directory, store, recorder) = recorder(false, "cleanup").await;
    let host = host_with_recorder(store, recorder).await;
    let old = host.invocations.lock().await["invocation"].clone();
    let (sender, mut receiver) = mpsc::unbounded_channel();
    host.invocations.lock().await.insert(
        "new".into(),
        Arc::new(InvocationState {
            method: "provider.invoke".into(),
            generation: "new-process".into(),
            sender,
            cancellation: CancellationToken::new(),
            network_cancellation: CancellationToken::new(),
            recorder: None,
        }),
    );
    let (lines, _) = mpsc::channel::<Result<String>>(1);
    let task = tokio::spawn(async move {
        let _lines = lines;
        std::future::pending::<()>().await;
    });
    let aborted = task.abort_handle();
    let (_, receive) = mpsc::channel(1);
    host.streams.lock().await.insert(
        "old-stream".into(),
        HostStream {
            request_id: "invocation".into(),
            lines: Arc::new(Mutex::new(receive)),
            task,
        },
    );

    host.fail_generation(Some("test"), "old reader EOF").await;
    assert!(old.cancellation.is_cancelled());
    assert!(aborted.is_finished());
    assert!(host.streams.lock().await.is_empty());
    assert_eq!(host.invocations.lock().await.len(), 1);
    assert!(receiver.try_recv().is_err());
    let state = host.complete_invocation("new").await.unwrap();
    assert!(state.cancellation.is_cancelled());
    assert!(host.invocations.lock().await.is_empty());
}

#[tokio::test]
async fn auxiliary_fetch_cannot_claim_the_model_recorder() {
    let (_directory, store, recorder) = recorder(true, "auth-before-model").await;
    let host = host_with_recorder(store.clone(), recorder).await;
    let mut auth = network_params();
    auth["body"] = r#"{"refresh_token":"never-persist"}"#.into();
    auth["purpose"] = "auxiliary".into();
    assert!(host.request("invocation", &auth).await.unwrap().2.is_none());
    assert!(store
        .llm_call_request("auth-before-model")
        .await
        .unwrap()
        .is_none());
    assert!(host
        .request("invocation", &network_params())
        .await
        .unwrap()
        .2
        .is_some());
    let request = store
        .llm_call_request("auth-before-model")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        request.body,
        serde_json::json!({"model":"test", "stream":true})
    );
    assert!(!serde_json::to_string(&request.body)
        .unwrap()
        .contains("never-persist"));
}

/// A worker whose child never reads stdin and never exits on its own. Every
/// lifecycle test below observes the real OS process, not a fake handle.
#[cfg(unix)]
async fn sleeping_fake_worker(root: &std::path::Path, plugin_id: &str) -> PluginWorker {
    fake_worker(root, plugin_id, "#!/bin/sh\nexec /bin/sleep 60\n").await
}

/// The production spawn path runs this script. It records a descendant in the
/// group created by `PluginWorker::spawn`, then becomes the unreaped leader.
#[cfg(unix)]
async fn descendant_fake_worker(root: &std::path::Path, plugin_id: &str) -> PluginWorker {
    fake_worker(
        root,
        plugin_id,
        "#!/bin/sh\n/bin/sleep 60 &\necho $! > descendant.pid\nexec /bin/sleep 60\n",
    )
    .await
}

#[cfg(unix)]
async fn fake_worker(root: &std::path::Path, plugin_id: &str, script: &str) -> PluginWorker {
    use std::os::unix::fs::PermissionsExt;
    let executable = root.join("worker.sh");
    std::fs::write(&executable, script).unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(root.join("unused.ts"), "// unused\n").unwrap();
    let loader = super::super::definition::PluginDefinitionLoader::for_test(root).unwrap();
    let entry = PluginEntry {
        directory: root.to_owned(),
        entry: root.join("unused.ts"),
        manifest: serde_json::from_value(serde_json::json!({
            "apiVersion": 1,
            "id": plugin_id,
            "name": "Sleeping fake worker",
            "version": "1.0.0",
            "entry": "unused.ts",
            "icon": "unused.svg"
        }))
        .unwrap(),
        definition: serde_json::from_value(serde_json::json!({"providers": []})).unwrap(),
        icon: String::new(),
    };
    let store = Store::connect("sqlite::memory:").await.unwrap();
    PluginWorker::new(&entry, executable, loader, store)
}

#[cfg(unix)]
async fn worker_pid(worker: &PluginWorker) -> u32 {
    worker
        .inner
        .process
        .lock()
        .await
        .as_ref()
        .expect("worker process")
        .child
        .id()
        .expect("running worker child")
}

/// `None` means the child was reaped; a zombie would still be listed.
#[cfg(unix)]
fn process_state(pid: u32) -> Option<String> {
    let output = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .expect("ps");
    let state = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!state.is_empty()).then_some(state)
}

#[cfg(unix)]
async fn wait_until_reaped(pid: u32) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        match process_state(pid) {
            None => return,
            Some(state) => {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "plugin child {pid} still exists as '{state}' after 2s"
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    }
}

/// The process deadline covers the child, not pipe readers. A reader that
/// never reaches EOF must be aborted and joined, not waited on for the full
/// process deadline, and the child must still be reaped.
#[cfg(unix)]
#[tokio::test]
async fn blocked_stdout_and_stderr_readers_do_not_delay_process_stop() {
    let root = tempfile::tempdir().unwrap();
    let worker = sleeping_fake_worker(root.path(), "com.blocked-readers").await;
    let _items = worker
        .invoke_streaming(
            "test",
            serde_json::Value::Null,
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    let WorkerProcess {
        child,
        stdin,
        generation,
        reader,
        stderr,
        group,
    } = worker.inner.process.lock().await.take().unwrap();
    let pid = child.id().expect("running child");
    for task in [reader, stderr] {
        task.abort();
        let _ = task.await;
    }
    let reader = tokio::spawn(std::future::pending::<()>());
    let stderr = tokio::spawn(std::future::pending::<()>());
    let reader_done = reader.abort_handle();
    let stderr_done = stderr.abort_handle();
    let process = WorkerProcess {
        child,
        stdin,
        generation,
        reader,
        stderr,
        group,
    };

    tokio::time::timeout(
        Duration::from_secs(3),
        stop_process(process, Duration::from_secs(2)),
    )
    .await
    .expect("pipe readers must not extend the process stop deadline")
    .expect("the sleeping child must be reaped within the stop deadline");

    assert!(reader_done.is_finished(), "stdout reader must be joined");
    assert!(stderr_done.is_finished(), "stderr reader must be joined");
    wait_until_reaped(pid).await;
}

/// A wait that never returns and a wait that errors are different outcomes;
/// both must be explicit failures, never a successful reap.
#[tokio::test]
async fn reap_deadline_reports_timeout_and_wait_errors_without_claiming_reap() {
    let timed_out = wait_for_exit(Duration::ZERO, || Ok(false))
        .await
        .unwrap_err();
    assert_eq!(timed_out.kind(), std::io::ErrorKind::TimedOut);
    assert!(timed_out.to_string().contains("did not exit"));

    let failed = wait_for_exit(Duration::from_secs(1), || {
        Err(std::io::Error::other("fake wait failed"))
    })
    .await
    .unwrap_err();
    assert!(failed.to_string().contains("fake wait failed"));

    wait_for_exit(Duration::from_secs(1), || Ok(true))
        .await
        .expect("an exited child is a successful reap");
}

/// After a wait error the leader's exit cannot be proven. The owned group is
/// dropped before any deferral instead of signalling the old pgid.
#[cfg(unix)]
#[tokio::test]
async fn a_failed_wait_drops_the_group_identity_before_deferral() {
    let mut child = tokio::process::Command::new("/bin/sleep")
        .arg("60")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("sleep child");
    let pid = child.id().expect("running child");
    let _ = child.start_kill();
    let reaped = unsafe { waitpid(pid as i32, std::ptr::null_mut(), 0) };
    assert_eq!(reaped, pid as i32, "the test must reap its own child");

    let mut deferred = DeferredChild {
        child: Some(child),
        group: Some(pid),
    };
    let observed = deferred.try_wait();
    // Disarm before asserting: an old implementation leaving the group in
    // place must not be allowed to signal the already-reaped pgid on drop.
    let group = deferred.group.take();
    let child = deferred.child.take();
    drop(child);

    assert!(
        observed.is_err(),
        "an externally reaped child must report a wait error"
    );
    assert_eq!(
        group, None,
        "a failed wait must not leave a signallable process group"
    );
}

/// A final reaper whose wait fails must return the only child to the
/// application's bounded poll, not drop it to tokio's orphan queue.
#[cfg(unix)]
#[test]
fn a_reaper_wait_failure_keeps_the_child_in_the_bounded_poll() {
    isolated(
        "a_reaper_wait_failure_keeps_the_child_in_the_bounded_poll",
        async {
            let mut child = tokio::process::Command::new("/bin/sleep")
                .arg("60")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("sleep child");
            let pid = child.id().expect("running child");
            let _ = child.start_kill();
            FAIL_NEXT_REAPER_WAIT.store(true, Ordering::Release);
            assert_eq!(defer_reap(child, None, false), Some(pid));

            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let (task_owned, child_owned) = {
                    let state = reaps().lock().expect("plugin reaper table");
                    (!state.tasks.is_empty(), !state.unreaped.is_empty())
                };
                if task_owned && child_owned {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "a failed reaper wait did not transfer the child to the bounded poll"
                );
                tokio::time::sleep(PROCESS_REAP_POLL).await;
            }

            let unreaped = reaps()
                .lock()
                .expect("plugin reaper table")
                .unreaped
                .pop()
                .expect("transferred child");
            assert_eq!(unreaped.pid, Some(pid));
            let mut child = unreaped.child;
            child.wait().await.expect("the killed child is waitable");

            let tasks = std::mem::take(&mut reaps().lock().expect("plugin reaper table").tasks);
            for task in tasks {
                assert!(task.failed.load(Ordering::Acquire));
                task.thread.join().expect("reaper thread");
            }
        },
    );
}

/// The normal deadline owns the kill; an unreaped child moves to the final
/// process-level owner and is still reaped before that owner returns.
#[cfg(unix)]
#[test]
fn expired_reap_deadline_defers_the_child_to_the_final_owner() {
    isolated(
        "expired_reap_deadline_defers_the_child_to_the_final_owner",
        async {
            let root = tempfile::tempdir().unwrap();
            let worker = sleeping_fake_worker(root.path(), "com.deferred-reap").await;
            let _items = worker
                .invoke_streaming(
                    "test",
                    serde_json::Value::Null,
                    CancellationToken::new(),
                    None,
                )
                .await
                .unwrap();
            let process = worker.inner.process.lock().await.take().unwrap();
            let pid = process.child.id().expect("running child");

            let error = stop_process(process, Duration::ZERO).await.unwrap_err();
            assert!(
                error.to_string().contains("did not exit"),
                "unexpected stop error: {error}"
            );
            assert!(
                !reaps()
                    .lock()
                    .expect("plugin reaper table")
                    .tasks
                    .is_empty(),
                "the unreaped child must remain owned by the final reaper"
            );

            let error = finish_reaps()
                .await
                .expect_err("exceeding the deadline is never reported as success");
            assert!(
                error.to_string().contains("deadline exceeded"),
                "unexpected final owner error: {error}"
            );
            wait_until_reaped(pid).await;
        },
    );
}

/// Aborting the serving task runs its Drop guards after the process endpoint
/// has already started. A reaper registered at that point must still be
/// awaited; an early empty `finish_reaps` is not evidence that nothing is
/// owned.
#[cfg(unix)]
#[test]
fn process_shutdown_awaits_a_reap_created_by_the_aborted_server() {
    isolated(
        "process_shutdown_awaits_a_reap_created_by_the_aborted_server",
        async {
            struct DeferOnDrop {
                directory: std::path::PathBuf,
                notify: Option<tokio::sync::mpsc::UnboundedSender<GatedDeferral>>,
            }
            impl Drop for DeferOnDrop {
                fn drop(&mut self) {
                    if let Some(notify) = self.notify.take() {
                        let _ = notify.send(defer_gated_child(&self.directory, false, false));
                    }
                }
            }

            let root = tempfile::tempdir().unwrap();
            let directory = root.path().to_path_buf();
            let (deferred, mut deferred_rx) = tokio::sync::mpsc::unbounded_channel();
            let server = tokio::spawn(async move {
                let _defer = DeferOnDrop {
                    directory,
                    notify: Some(deferred),
                };
                std::future::pending::<crate::Result<()>>().await
            });
            let mut process = tokio::spawn(crate::app::shutdown_process_with_grace(
                server,
                CancellationToken::new(),
                Duration::ZERO,
            ));
            let reap = deferred_rx
                .recv()
                .await
                .expect("aborting the server must defer its child");
            assert!(
                reap.entered.recv().is_ok(),
                "the gated reaper thread must be running"
            );
            assert!(
                tokio::time::timeout(Duration::from_millis(500), &mut process)
                    .await
                    .is_err(),
                "shutdown_process returned before the abort-created reaper was joined"
            );
            reap.release.send(()).unwrap();
            let error = process
                .await
                .unwrap()
                .expect_err("the aborted server must still report its timeout");
            assert!(matches!(error, Error::Io(ref error)
        if error.kind() == std::io::ErrorKind::TimedOut));
            wait_until_reaped(reap.pid).await;
        },
    );
}

/// A final owner must report a failed reaper thread instead of returning
/// success from an `exceeded == false` (Drop/cancel) deferral, and it must
/// name the reaper cause instead of merging every failure into one phrase.
#[test]
fn final_owner_reports_a_failed_reaper_instead_of_success() {
    isolated(
        "final_owner_reports_a_failed_reaper_instead_of_success",
        async {
            let thread = std::thread::spawn(|| {});
            reaps()
                .lock()
                .expect("plugin reaper table")
                .tasks
                .push(DeferredReap {
                    pid: Some(4242),
                    exceeded: false,
                    failed: Arc::new(AtomicBool::new(true)),
                    #[cfg(test)]
                    panic_join: false,
                    thread,
                });
            let error = finish_reaps()
                .await
                .expect_err("a failed reaper is not a successful reap");
            let message = error.to_string();
            assert!(message.contains("4242"), "{message}");
            assert!(message.contains("failed while waiting"), "{message}");
            assert!(
                !message.contains("could not be started"),
                "a wait failure must not be classified as a start failure: {message}"
            );
        },
    );
}

/// A reaper-start failure published by a stop that settles after
/// `wait_for_reap_joins` consumed the flag must be reported, not swallowed by
/// the final `settled` check.
#[test]
fn finish_reaps_reports_a_reaper_failure_published_during_settlement() {
    isolated(
        "finish_reaps_reports_a_reaper_failure_published_during_settlement",
        async {
            {
                let mut state = reaps().lock().expect("plugin reaper table");
                state.failure = ReapFailure::default();
            }

            let settlement = StopSettlement::begin();
            let before_settle = FINISH_REAPS_BEFORE_SETTLE.notified();
            tokio::pin!(before_settle);
            // Register before spawning so the finisher cannot pass the point first.
            before_settle.as_mut().enable();
            let finishing = tokio::spawn(finish_reaps());
            before_settle.await;
            // This is exactly the state `defer_reap` publishes when its reaper thread
            // cannot be created, after the join wait completed.
            reaps()
                .lock()
                .expect("plugin reaper table")
                .failure
                .record_reaper_failure(
                    "plugin worker final reaper could not be started for pid Some(4242): injected late start failure"
                        .to_string(),
                );
            drop(settlement);
            let error = finishing
                .await
                .unwrap()
                .expect_err("a late reaper failure must not be reported as success");
            assert!(
                error.to_string().contains("final reaper"),
                "unexpected error: {error}"
            );
        },
    );
}

/// A reaper-start failure published before the final owner starts must not be
/// reported as an empty deadline list.
#[test]
fn finish_reaps_reports_a_preset_reaper_failure_without_a_deadline_claim() {
    isolated(
        "finish_reaps_reports_a_preset_reaper_failure_without_a_deadline_claim",
        async {
            reaps()
                .lock()
                .expect("plugin reaper table")
                .failure
                .record_reaper_failure(
                    "plugin worker final reaper could not be started for pid Some(4242): injected"
                        .to_string(),
                );
            let error = finish_reaps()
                .await
                .expect_err("a failed reaper is never reported as success");
            let message = error.to_string();
            assert!(message.contains("could not be started"), "{message}");
            assert!(
                message.contains("4242"),
                "the cause must name the reaper pid: {message}"
            );
            assert!(!message.contains("deadline exceeded"), "{message}");
        },
    );
}

/// A joined batch must publish its failure before `joining` reaches zero, so
/// an aborted finisher cannot lose it.
#[test]
fn join_reap_batch_publishes_its_failure_before_reporting_completion() {
    isolated(
        "join_reap_batch_publishes_its_failure_before_reporting_completion",
        async {
            let thread = std::thread::spawn(|| panic!("injected reaper panic"));
            reaps().lock().expect("plugin reaper table").joining = 1;
            let task = DeferredReap {
                pid: None,
                exceeded: false,
                failed: Arc::new(AtomicBool::new(false)),
                panic_join: false,
                thread,
            };
            assert!(join_reap_batch(vec![task]).await.unwrap());
            let state = reaps().lock().expect("plugin reaper table");
            assert!(
                state.failure.reaper_failed,
                "the failed join must be visible before joining reaches zero"
            );
            assert_eq!(state.joining, 0);
        },
    );
}

/// The failure flag must be published before `joining` is decremented; a
/// returned-state check alone cannot distinguish the old order.
#[test]
fn join_reap_batch_publishes_before_joining_decrements() {
    isolated(
        "join_reap_batch_publishes_before_joining_decrements",
        async {
            reaps().lock().expect("plugin reaper table").joining = 1;
            JOIN_DECREMENT_SAW_FAILURE.store(false, Ordering::Release);
            JOIN_DECREMENT_CHECKS.store(0, Ordering::Release);
            JOIN_DECREMENT_FAILURE
                .lock()
                .expect("join decrement failure")
                .clear();
            let thread = std::thread::spawn(|| panic!("injected reaper panic"));
            let task = DeferredReap {
                pid: None,
                exceeded: false,
                failed: Arc::new(AtomicBool::new(false)),
                panic_join: false,
                thread,
            };
            assert!(join_reap_batch(vec![task]).await.unwrap());
            assert_eq!(
                JOIN_DECREMENT_CHECKS.load(Ordering::Acquire),
                1,
                "the join observation must run once"
            );
            assert!(
                JOIN_DECREMENT_SAW_FAILURE.load(Ordering::Acquire),
                "the failure must be visible before joining is decremented"
            );
            assert!(
                JOIN_DECREMENT_FAILURE
                    .lock()
                    .expect("join decrement failure")
                    .contains("final reaper thread"),
                "the concrete reaper cause must be published before joining is decremented"
            );
        },
    );
}

/// A panicking join task must publish its concrete panic text before
/// `joining` is decremented. Otherwise an owner aborted while awaiting the
/// JoinError reports only a generic cause.
#[test]
fn join_reap_batch_publishes_the_panic_text_before_joining_decrements() {
    isolated(
        "join_reap_batch_publishes_the_panic_text_before_joining_decrements",
        async {
            reaps().lock().expect("plugin reaper table").joining = 1;
            JOIN_DECREMENT_FAILURE
                .lock()
                .expect("join decrement failure")
                .clear();
            let task = DeferredReap {
                pid: None,
                exceeded: false,
                failed: Arc::new(AtomicBool::new(false)),
                panic_join: true,
                thread: std::thread::spawn(|| {}),
            };
            let error = join_reap_batch(vec![task])
                .await
                .expect_err("the injected join panic must be reported");
            assert!(
                error.to_string().contains("join failed"),
                "unexpected error: {error}"
            );
            let at_decrement = JOIN_DECREMENT_FAILURE
                .lock()
                .expect("join decrement failure")
                .clone();
            assert!(
                at_decrement.contains("b51 injected reaper join panic"),
                "the concrete panic text must be visible before joining is decremented: {at_decrement:?}"
            );
        },
    );
}

/// A final reaper that cannot start must not be reported as owning the child.
#[cfg(unix)]
#[test]
fn stop_process_reports_a_reaper_that_cannot_be_started() {
    isolated(
        "stop_process_reports_a_reaper_that_cannot_be_started",
        async {
            let root = tempfile::tempdir().unwrap();
            let worker = sleeping_fake_worker(root.path(), "com.b51.reaper-start").await;
            let _items = worker
                .invoke_streaming(
                    "test",
                    serde_json::Value::Null,
                    CancellationToken::new(),
                    None,
                )
                .await
                .unwrap();
            let process = worker.inner.process.lock().await.take().unwrap();
            reaps().lock().expect("plugin reaper table").fail_next_spawn = true;

            let error = stop_process(process, Duration::ZERO).await.unwrap_err();
            let message = error.to_string();
            assert!(message.contains("could not be started"), "{message}");
            assert!(!message.contains("remains owned"), "{message}");
        },
    );
}

/// A stop future cancelled while it owns the child must hand the child to the
/// final reaper, not drop it with only `kill_on_drop`.
#[cfg(unix)]
#[test]
fn dropping_a_stopping_child_defers_it_to_the_final_owner() {
    isolated(
        "dropping_a_stopping_child_defers_it_to_the_final_owner",
        async {
            let mut command = tokio::process::Command::new("/bin/sleep");
            command
                .arg("60")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true);
            let child = command.spawn().expect("sleeping child");
            let pid = child.id().expect("running child");
            drop(DeferredChild::new(child, None));
            assert!(
                !reaps()
                    .lock()
                    .expect("plugin reaper table")
                    .tasks
                    .is_empty(),
                "a cancelled stop must leave the child with the final owner"
            );
            finish_reaps()
                .await
                .expect("a cancelled stop is not a reap deadline failure");
            wait_until_reaped(pid).await;
        },
    );
}

/// A second final owner that finds an empty table while another owner is
/// joining must wait for that join, not report success from the empty table.
#[cfg(unix)]
#[test]
fn finish_reaps_waits_for_a_join_already_in_flight() {
    isolated("finish_reaps_waits_for_a_join_already_in_flight", async {
        let root = tempfile::tempdir().unwrap();
        let reap = defer_gated_child(root.path(), false, false);
        let first = tokio::spawn(finish_reaps());
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while reaps().lock().expect("plugin reaper table").joining == 0 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the first final owner never started joining"
            );
            tokio::task::yield_now().await;
        }
        let mut second = tokio::spawn(finish_reaps());
        assert!(
            tokio::time::timeout(Duration::from_millis(300), &mut second)
                .await
                .is_err(),
            "an empty-table caller returned while the in-flight join was still running"
        );
        reap.release.send(()).unwrap();
        first.await.unwrap().expect("the gated deferral was reaped");
        second.await.unwrap().expect("the waiting owner joined");
        wait_until_reaped(reap.pid).await;
    });
}

/// A final owner that joins its own batch must still wait for another owner's
/// in-flight join before returning; the table can be non-empty for both.
#[cfg(unix)]
#[test]
fn finish_reaps_waits_for_another_owners_batch() {
    isolated("finish_reaps_waits_for_another_owners_batch", async {
        let root = tempfile::tempdir().unwrap();
        let first_reap = defer_gated_child(root.path(), false, false);
        let first = tokio::spawn(finish_reaps());
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while reaps().lock().expect("plugin reaper table").joining == 0 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the first final owner never started joining"
            );
            tokio::task::yield_now().await;
        }
        assert!(first_reap.entered.recv().is_ok());

        let second_reap = defer_gated_child(root.path(), false, false);
        let mut second = tokio::spawn(finish_reaps());
        assert!(second_reap.entered.recv().is_ok());
        second_reap.release.send(()).unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(500), &mut second)
                .await
                .is_err(),
            "a final owner returned after its own batch while another join was still running"
        );
        first_reap.release.send(()).unwrap();
        first.await.unwrap().expect("the first batch was reaped");
        second.await.unwrap().expect("the second owner joined");
        wait_until_reaped(first_reap.pid).await;
        wait_until_reaped(second_reap.pid).await;
    });
}

/// A deadline published by an aborted finisher must retain its pid for the
/// next finisher; otherwise a real deadline is misreported as generic.
#[cfg(unix)]
#[test]
fn finish_reaps_keeps_a_deadline_pid_across_an_aborted_finisher() {
    isolated(
        "finish_reaps_keeps_a_deadline_pid_across_an_aborted_finisher",
        async {
            let root = tempfile::tempdir().unwrap();
            let reap = defer_gated_child(root.path(), false, true);
            let first = tokio::spawn(finish_reaps());
            let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            while reaps().lock().expect("plugin reaper table").joining == 0 {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "the first final owner never took the exceeded batch"
                );
                tokio::task::yield_now().await;
            }
            assert!(reap.entered.recv().is_ok());
            first.abort();
            let _ = first.await;

            let second = tokio::spawn(finish_reaps());
            reap.release.send(()).unwrap();
            let error = second
                .await
                .unwrap()
                .expect_err("the real deadline must not be reported as success");
            let message = error.to_string();
            assert!(message.contains("deadline exceeded"), "{message}");
            assert!(message.contains(&reap.pid.to_string()), "{message}");
            wait_until_reaped(reap.pid).await;
        },
    );
}

/// An abort while the finisher is settling must not lose a deadline that was
/// already observed; the next owner sees it and does not report Ok.
#[test]
fn finish_reaps_keeps_a_deadline_after_abort_during_settlement() {
    isolated(
        "finish_reaps_keeps_a_deadline_after_abort_during_settlement",
        async {
            let settlement = StopSettlement::begin();
            let before_settle = FINISH_REAPS_BEFORE_SETTLE.notified();
            tokio::pin!(before_settle);
            before_settle.as_mut().enable();
            reaps()
                .lock()
                .expect("plugin reaper table")
                .tasks
                .push(DeferredReap {
                    pid: Some(4242),
                    exceeded: true,
                    failed: Arc::new(AtomicBool::new(false)),
                    panic_join: false,
                    thread: std::thread::spawn(|| {}),
                });
            let first = tokio::spawn(finish_reaps());
            before_settle.await;
            first.abort();
            let _ = first.await;
            drop(settlement);

            let error = finish_reaps()
                .await
                .expect_err("the next owner must not report Ok");
            let message = error.to_string();
            assert!(message.contains("deadline exceeded"), "{message}");
            assert!(message.contains("4242"), "{message}");
        },
    );
}

/// The same deadline pid must appear once in the diagnostic. Two tasks with
/// the same pid prove deduplication; a single task would pass even if the
/// implementation used a Vec.
#[test]
fn finish_reaps_dedups_a_deadline_pid() {
    isolated("finish_reaps_dedups_a_deadline_pid", async {
        for _ in 0..2 {
            reaps()
                .lock()
                .expect("plugin reaper table")
                .tasks
                .push(DeferredReap {
                    pid: Some(4242),
                    exceeded: true,
                    failed: Arc::new(AtomicBool::new(false)),
                    panic_join: false,
                    thread: std::thread::spawn(|| {}),
                });
        }
        let error = finish_reaps()
            .await
            .expect_err("the deadline must be reported");
        let message = error.to_string();
        assert!(message.contains("deadline exceeded"), "{message}");
        assert_eq!(message.matches("4242").count(), 1, "{message}");
    });
}

/// A join panic and a deadline in the same drain must preserve both causes.
#[test]
fn finish_reaps_reports_deadline_and_join_failure_together() {
    isolated(
        "finish_reaps_reports_deadline_and_join_failure_together",
        async {
            reaps()
                .lock()
                .expect("plugin reaper table")
                .tasks
                .push(DeferredReap {
                    pid: Some(4242),
                    exceeded: true,
                    failed: Arc::new(AtomicBool::new(false)),
                    panic_join: true,
                    thread: std::thread::spawn(|| {}),
                });
            let error = finish_reaps()
                .await
                .expect_err("the combined failure must be reported");
            let message = error.to_string();
            assert!(message.contains("deadline exceeded"), "{message}");
            assert!(message.contains("4242"), "{message}");
            assert!(message.contains("join failed"), "{message}");
        },
    );
}

/// Delivering an error once must not leave the final owner permanently
/// pending or re-report it on a settled retry.
#[test]
fn finish_reaps_retries_ok_after_delivering_a_failure() {
    isolated(
        "finish_reaps_retries_ok_after_delivering_a_failure",
        async {
            reaps()
                .lock()
                .expect("plugin reaper table")
                .failure
                .record_reaper_failure(
                    "plugin worker final reaper could not be started for pid Some(4242): injected retry failure"
                        .to_string(),
                );
            let error = finish_reaps()
                .await
                .expect_err("the reaper failure must be delivered once");
            assert!(error.to_string().contains("final reaper"), "{error}");
            assert!(error.to_string().contains("4242"), "{error}");
            finish_reaps()
                .await
                .expect("a settled retry reports Ok instead of pending");
        },
    );
}

/// A deadline without a pid is still a failure, never a successful reap.
#[test]
fn finish_reaps_reports_a_deadline_without_a_pid() {
    isolated("finish_reaps_reports_a_deadline_without_a_pid", async {
        reaps()
            .lock()
            .expect("plugin reaper table")
            .tasks
            .push(DeferredReap {
                pid: None,
                exceeded: true,
                failed: Arc::new(AtomicBool::new(false)),
                panic_join: false,
                thread: std::thread::spawn(|| {}),
            });
        let error = finish_reaps()
            .await
            .expect_err("a deadline without a pid is not success");
        assert!(
            matches!(error, Error::Io(ref error) if error.kind() == io::ErrorKind::TimedOut),
            "unexpected error: {error}"
        );
        assert!(error.to_string().contains("without a pid"), "{error}");
    });
}

/// The final drain must wait for a `terminate_generation` stop that already
/// took the process out of the worker table.
#[cfg(unix)]
#[test]
fn finish_reaps_waits_for_an_out_of_table_terminate_stop() {
    isolated(
        "finish_reaps_waits_for_an_out_of_table_terminate_stop",
        async {
            let root = tempfile::tempdir().unwrap();
            let worker = sleeping_fake_worker(root.path(), "com.b51.out-of-table").await;
            let _items = worker
                .invoke_streaming(
                    "test",
                    serde_json::Value::Null,
                    CancellationToken::new(),
                    None,
                )
                .await
                .unwrap();
            let pid = worker_pid(&worker).await;
            let gate = worker.gate_next_stop();
            let worker = Arc::new(worker);
            let terminating = tokio::spawn({
                let worker = worker.clone();
                async move { worker.terminate_current_generation_for_test().await }
            });
            gate.entered.notified().await;
            let mut finishing = tokio::spawn(finish_reaps());
            assert!(
                tokio::time::timeout(Duration::from_millis(300), &mut finishing)
                    .await
                    .is_err(),
                "finish_reaps returned while terminate_generation still owned the process"
            );
            gate.release.notify_one();
            assert!(terminating.await.unwrap());
            finishing
                .await
                .unwrap()
                .expect("the out-of-table stop reaped without a deadline failure");
            wait_until_reaped(pid).await;
        },
    );
}

/// The production spawn must own a POSIX process group, and the normal stop
/// must clear that whole group before reaping the leader. A leader-only kill
/// leaves the script's descendant alive.
#[cfg(unix)]
#[test]
fn production_stop_kills_the_owned_process_group() {
    isolated("production_stop_kills_the_owned_process_group", async {
        let root = tempfile::tempdir().unwrap();
        let worker = descendant_fake_worker(root.path(), "com.b51.group.stop").await;
        let _items = worker
            .invoke_streaming(
                "test",
                serde_json::Value::Null,
                CancellationToken::new(),
                None,
            )
            .await
            .unwrap();
        let descendant = wait_for_pid_file(&root.path().join("descendant.pid"));
        assert!(
            process_exists(descendant),
            "the probe descendant must be live before stop"
        );

        worker.stop().await.unwrap();
        wait_until_process_gone(descendant, "stop");
    });
}

/// Dropping the last worker handle takes the `defer_process` path. It must
/// clear the owned group as well, not only the leader that `kill_on_drop`
/// covers.
#[cfg(unix)]
#[test]
fn production_drop_kills_the_owned_process_group() {
    isolated("production_drop_kills_the_owned_process_group", async {
        let root = tempfile::tempdir().unwrap();
        let worker = descendant_fake_worker(root.path(), "com.b51.group.drop").await;
        let _items = worker
            .invoke_streaming(
                "test",
                serde_json::Value::Null,
                CancellationToken::new(),
                None,
            )
            .await
            .unwrap();
        let descendant = wait_for_pid_file(&root.path().join("descendant.pid"));
        assert!(process_exists(descendant));

        drop(worker);
        crate::plugin::finish_reaps()
            .await
            .expect("a dropped worker has no reap failure");
        wait_until_process_gone(descendant, "drop");
    });
}

/// A reaper thread that cannot be started must not hand the child to tokio's
/// opportunistic orphan queue: the application reaper owns and actually reaps
/// it, and the same stop clears the owned group.
#[cfg(unix)]
#[test]
fn reaper_start_failure_still_owns_and_reaps_the_child() {
    isolated(
        "reaper_start_failure_still_owns_and_reaps_the_child",
        async {
            let root = tempfile::tempdir().unwrap();
            let worker = descendant_fake_worker(root.path(), "com.b51.group.start-failure").await;
            let _items = worker
                .invoke_streaming(
                    "test",
                    serde_json::Value::Null,
                    CancellationToken::new(),
                    None,
                )
                .await
                .unwrap();
            let pid = worker_pid(&worker).await;
            let descendant = wait_for_pid_file(&root.path().join("descendant.pid"));
            let process = worker.inner.process.lock().await.take().unwrap();
            reaps().lock().expect("plugin reaper table").fail_next_spawn = true;

            let error = stop_process(process, Duration::ZERO).await.unwrap_err();
            assert!(
                error.to_string().contains("could not be started"),
                "unexpected stop error: {error}"
            );
            let error = crate::plugin::finish_reaps()
                .await
                .expect_err("a start-failed reaper is never reported as success");
            assert!(
                error.to_string().contains("could not be started"),
                "unexpected final owner error: {error}"
            );
            assert!(
                !process_exists(pid),
                "finish_reaps returned before the start-failed leader was reaped"
            );
            wait_until_process_gone(descendant, "reaper start failure");
        },
    );
}

/// One panic cause must appear once in the final report. The catch publishes
/// the payload; the async `JoinError` repeats it.
#[test]
fn finish_reaps_reports_a_join_panic_payload_once() {
    isolated("finish_reaps_reports_a_join_panic_payload_once", async {
        reaps()
            .lock()
            .expect("plugin reaper table")
            .tasks
            .push(DeferredReap {
                pid: None,
                exceeded: false,
                failed: Arc::new(AtomicBool::new(false)),
                panic_join: true,
                thread: std::thread::spawn(|| {}),
            });
        let error = finish_reaps()
            .await
            .expect_err("the join panic must be reported");
        let message = error.to_string();
        assert_eq!(
            message.matches("b51 injected reaper join panic").count(),
            1,
            "the same panic payload must not be reported twice: {message}"
        );
    });
}

#[cfg(unix)]
fn wait_for_pid_file(path: &std::path::Path) -> u32 {
    // The full 3000-test suite can delay process startup beyond two seconds;
    // keep the real descendant and process-group assertions unchanged.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(text) = std::fs::read_to_string(path) {
            return text.trim().parse().expect("descendant pid");
        }
        assert!(
            Instant::now() < deadline,
            "the probe descendant pid file never appeared"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Targeted liveness check for a pid created by the worker under test. Never a
/// system-wide process scan.
#[cfg(unix)]
fn wait_until_process_gone(pid: u32, path: &str) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while process_exists(pid) {
        assert!(
            Instant::now() < deadline,
            "{path} left descendant {pid} alive"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn stop_reaps_a_sleeping_fake_worker_within_the_process_timeout() {
    let root = tempfile::tempdir().unwrap();
    let worker = sleeping_fake_worker(root.path(), "com.stop").await;
    let mut items = worker
        .invoke_streaming(
            "test",
            serde_json::Value::Null,
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    let pid = worker_pid(&worker).await;

    tokio::time::timeout(Duration::from_secs(2), worker.stop())
        .await
        .expect("stop must kill and wait within PROCESS_STOP_TIMEOUT")
        .expect("stop failed");
    assert!(
        process_state(pid).is_none(),
        "stop must reap the child before returning"
    );
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(1), items.recv())
            .await
            .unwrap(),
        Some(WorkerStreamItem::Result(Err(Error::Provider(message))))
            if message == "plugin worker stopped"
    ));
    assert!(worker.inner.host.invocations.lock().await.is_empty());
    assert!(worker
        .invoke("test", serde_json::Value::Null, CancellationToken::new())
        .await
        .is_err());
}

#[cfg(unix)]
#[test]
fn dropping_the_last_worker_reaps_the_child_and_fails_the_in_flight_call() {
    isolated(
        "dropping_the_last_worker_reaps_the_child_and_fails_the_in_flight_call",
        async {
            let root = tempfile::tempdir().unwrap();
            let worker = sleeping_fake_worker(root.path(), "com.drop").await;
            let mut items = worker
                .invoke_streaming(
                    "test",
                    serde_json::Value::Null,
                    CancellationToken::new(),
                    None,
                )
                .await
                .unwrap();
            let pid = worker_pid(&worker).await;

            drop(worker);

            let terminal = tokio::time::timeout(Duration::from_secs(2), items.recv())
                .await
                .expect("dropping the last worker must settle the in-flight invocation");
            assert!(matches!(
                terminal,
                Some(WorkerStreamItem::Result(Err(Error::Provider(message))))
                    if message.contains("worker exited") || message.contains("worker dropped")
            ));
            assert!(tokio::time::timeout(Duration::from_secs(2), items.recv())
                .await
                .unwrap()
                .is_none());
            wait_until_reaped(pid).await;
        },
    );
}

/// Done cancels only the invocation's host network work. The post-Done
/// cleanup still owns the receiver and may drop it later; that drop must send
/// Cancel so a provider pending after Done can settle its resource action.
#[tokio::test]
#[ignore = "requires deno"]
async fn dropping_the_receiver_after_done_cancels_the_pending_invocation() {
    let directory = tempfile::tempdir().unwrap();
    let entry_path = directory.path().join("main.ts");
    std::fs::write(
        &entry_path,
        include_str!("../../fixtures/plugin/failover.ts"),
    )
    .unwrap();
    let executable = std::path::PathBuf::from("deno");
    let loader =
        super::super::definition::PluginDefinitionLoader::for_test(directory.path()).unwrap();
    let definition = loader
        .load(&executable, directory.path(), &entry_path)
        .await
        .unwrap();
    let entry = PluginEntry {
        directory: directory.path().to_owned(),
        entry: entry_path,
        manifest: serde_json::from_value(serde_json::json!({
            "apiVersion": 1,
            "id": "com.postdone",
            "name": "Post Done",
            "version": "1.0.0",
            "entry": "main.ts",
            "icon": "unused.svg"
        }))
        .unwrap(),
        definition,
        icon: String::new(),
    };
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let worker = PluginWorker::new(&entry, executable, loader, store);

    let mut items = worker
        .invoke_streaming(
            "provider.invoke",
            serde_json::json!({
                "providerId": "test",
                "model": {"id": "done-pending"},
                "resource": null,
                "request": {}
            }),
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    let mut saw_done = false;
    while let Some(item) = items.recv().await {
        if let WorkerStreamItem::Event(event) = item {
            if event.get("type").and_then(serde_json::Value::as_str) == Some("done") {
                saw_done = true;
                break;
            }
        }
    }
    assert!(saw_done, "the fixture must reach Done before it pends");

    // The registry's post-Done cleanup holds this receiver for a bounded time,
    // then drops it. Done already canceled network work, but this drop is the
    // only signal that sends Cancel to the worker.
    drop(items);

    let idle = tokio::time::timeout(
        Duration::from_secs(5),
        worker.invoke(
            "resource.action",
            serde_json::json!({
                "resourceType": "account",
                "actionId": "wait-idle",
                "resource": {}
            }),
            CancellationToken::new(),
        ),
    )
    .await
    .expect("post-Done receiver drop must cancel the pending invocation")
    .expect("the canceled action must settle");
    assert_eq!(idle["title"], "idle");
    let _ = worker.stop().await;
}
