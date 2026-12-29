//! Supervisor lifecycle tests with a real helper Node process.
//!
//! The helper bridge speaks the frozen frame protocol and verifies its
//! inherited fd 9. It is a transport fixture, not the product runtime; real
//! The system `node` is only the test helper for process and lock behavior.
//! test helper interpreter; the pinned 26.x runtime is verified in
//! `node.rs` and by the real `fetch-node.mjs` run.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::{
    inspect_assets, inspect_runtime_modules, spawn, Error, Exit, ExitReason, GeneratedManifest,
    LocalLoop, Options, Phase, Preflight, State, BRIDGE_FILES, PACKAGING_FILE, RUNTIME_MODULES,
};
use crate::local_loop::{ipc, lease::LocalLoopLease, local_target};

const BRIDGE: &str = r#"const fs = require("node:fs");
const MODE = "__MODE__";
const VERIFY_LOCK = __VERIFY__;
const FRAME_LOG = process.env.BYOK_LOCAL_LOOP_LOCK_PATH + ".frames";
if (["stubborn", "no-read", "destroy-stdin", "stdout-close", "half-frame"].includes(MODE)) setInterval(() => {}, 1000);
if (VERIFY_LOCK) {
  try {
    const fd = Number(process.env.BYOK_LOCAL_LOOP_LOCK_FD || "9");
    const inherited = fs.fstatSync(fd);
    const lock = fs.statSync(process.env.BYOK_LOCAL_LOOP_LOCK_PATH);
    if (inherited.dev !== lock.dev || inherited.ino !== lock.ino) process.exit(3);
  } catch (error) {
    process.exit(4);
  }
}
function send(frame) {
  const body = Buffer.from(JSON.stringify(frame));
  const prefix = Buffer.alloc(4);
  prefix.writeUInt32BE(body.length, 0);
  process.stdout.write(Buffer.concat([prefix, body]));
}
function ready(msg) {
  send({ protocol_version: MODE === "v1-hello" ? 1 : 2, type: "hello_ready", lifecycle_id: msg.lifecycle_id, client_version: MODE === "bad-hello" ? "3.22.12" : "3.27.22", target: msg.target, manifest_sha256: msg.manifest_sha256 });
}
function responseFrame(lifecycleId, responseTo) {
  return { protocol_version: 2, type: "checkpoint_result", lifecycle_id: lifecycleId, response_to: responseTo, request_id: "r", switch_id: "switch-1", switch_revision: 1, mode: "export_latest", session_id: "session-1", last_event_id: null, error: null };
}
function handle(msg) {
  if (MODE === "record") fs.appendFileSync(FRAME_LOG, msg.type + "\n");
  if (msg.type === "hello") {
    if (MODE === "silent") return;
    if (MODE === "pollute-before-ready") { process.stdout.write("console.log('pollution')"); return; }
    if (MODE === "bad-frame") { const prefix = Buffer.alloc(4); prefix.writeUInt32BE(100000000, 0); process.stdout.write(prefix); return; }
    if (MODE === "half-frame") { ready(msg); return; }
    if (MODE === "foreign-hello") { send({ protocol_version: 2, type: "hello_ready", lifecycle_id: "33333333-3333-4333-8333-333333333333", client_version: "3.27.22", target: msg.target, manifest_sha256: msg.manifest_sha256 }); return; }
    if (MODE === "queued-half-frame") {
      ready(msg);
      for (let index = 1; index <= 65; index += 1) {
        send({ protocol_version: 2, type: "server_message", lifecycle_id: msg.lifecycle_id, request_id: "r", session_id: "s", turn_id: "t", event_id: String(index), data_base64: "" });
      }
      const prefix = Buffer.alloc(4);
      prefix.writeUInt32BE(10, 0);
      process.stdout.write(Buffer.concat([prefix, Buffer.from("abc")]));
      setTimeout(() => process.exit(0), 100);
      return;
    }
    if (MODE === "stdout-close") { ready(msg); setTimeout(() => { try { fs.closeSync(1); } catch (error) {} }, 30); return; }
    if (MODE === "destroy-stdin") { ready(msg); setTimeout(() => { try { fs.closeSync(0); } catch (error) {} fs.writeFileSync(process.env.BYOK_LOCAL_LOOP_LOCK_PATH + ".destroyed", "ok"); }, 30); return; }
    if (MODE === "no-read") { ready(msg); process.stdin.pause(); return; }
    ready(msg);
    if (MODE === "crash") setTimeout(() => process.exit(7), 30);
    if (MODE === "unknown-response") setTimeout(() => send(responseFrame(msg.lifecycle_id, 1)), 30);
    if (MODE === "echo") setTimeout(() => send({ protocol_version: 2, type: "server_message", lifecycle_id: msg.lifecycle_id, request_id: "r", session_id: "s", turn_id: "t", event_id: "1", data_base64: Buffer.from("payload").toString("base64") }), 30);
    if (MODE === "unknown-frame") setTimeout(() => { send({ protocol_version: 2, type: "future_frame", lifecycle_id: msg.lifecycle_id }); send({ protocol_version: 2, type: "server_message", lifecycle_id: msg.lifecycle_id, request_id: "r", session_id: "s", turn_id: "t", event_id: "2", data_base64: "" }); }, 30);
    if (MODE === "foreign-frame") setTimeout(() => { send({ protocol_version: 2, type: "server_message", lifecycle_id: "33333333-3333-4333-8333-333333333333", request_id: "r", session_id: "s", turn_id: "t", event_id: "1", data_base64: "" }); send({ protocol_version: 2, type: "server_message", lifecycle_id: msg.lifecycle_id, request_id: "r", session_id: "s", turn_id: "t", event_id: "2", data_base64: "" }); }, 30);
    return;
  }
  if (msg.type === "client_message" && MODE === "half-frame") {
    const prefix = Buffer.alloc(4);
    prefix.writeUInt32BE(10, 0);
    fs.writeSync(1, Buffer.concat([prefix, Buffer.from("abc")]));
    fs.closeSync(1);
    return;
  }
  if (msg.type === "client_message" && MODE === "responses") {
    send(responseFrame(msg.lifecycle_id, 1));
    setTimeout(() => send(responseFrame(msg.lifecycle_id, 1)), 30);
    return;
  }
  if (msg.type === "shutdown") {
    if (["stubborn", "no-ack", "exit-on-eof", "no-read"].includes(MODE)) return;
    send({ protocol_version: 2, type: "shutdown_ack", lifecycle_id: msg.lifecycle_id, response_to: msg.correlation_id, status: "clean", turns: [], error: null });
    setTimeout(() => process.exit(0), 20);
  }
}
let buffer = Buffer.alloc(0);
process.stdin.on("data", (chunk) => {
  buffer = Buffer.concat([buffer, chunk]);
  while (buffer.length >= 4) {
    const length = buffer.readUInt32BE(0);
    if (buffer.length < length + 4) break;
    const body = buffer.subarray(4, 4 + length);
    buffer = buffer.subarray(4 + length);
    handle(JSON.parse(body.toString("utf8")));
  }
});
process.stdin.on("end", () => {
  if (MODE === "stubborn") return;
  process.exit(0);
});
process.stdin.resume();
"#;

struct Fixture {
    root: tempfile::TempDir,
    options: Options,
    preflight: Preflight,
    /// Version-reporting wrapper used by the process-wide `node::resolve` test.
    wrapper: PathBuf,
}

fn system_node() -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").expect("PATH"))
        .map(|directory| directory.join("node"))
        .find(|candidate| candidate.is_file())
        .expect("the supervisor helper requires a node executable on PATH")
}

impl Fixture {
    fn new(mode: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let assets = root.path().join("assets");
        let data = root.path().join("data");
        fs::create_dir_all(assets.join("bridge")).unwrap();
        fs::create_dir_all(assets.join("generated")).unwrap();
        fs::create_dir_all(assets.join("patches")).unwrap();
        fs::create_dir_all(&data).unwrap();
        for file in BRIDGE_FILES {
            if file != "entrypoint.cjs" {
                fs::write(assets.join("bridge").join(file), format!("// {file}\n")).unwrap();
            }
        }
        fs::write(assets.join("index.cjs"), "// index\n").unwrap();
        fs::write(
            assets.join("bridge/entrypoint.cjs"),
            BRIDGE
                .replace("__MODE__", mode)
                .replace("__VERIFY__", "true"),
        )
        .unwrap();
        let runtime = b"module.exports = {};\n";
        let native = b"fixture native addon\n";
        fs::write(assets.join("generated/runtime.cjs"), runtime).unwrap();
        fs::write(assets.join("generated/native.node"), native).unwrap();
        let patch = b"export const serveRunPatch = true;\n";
        fs::write(assets.join("patches/serve_run.mjs"), patch).unwrap();
        for module in RUNTIME_MODULES {
            fs::write(assets.join(module), format!("// {module}\n")).unwrap();
        }
        let manifest = json!({
            "formatVersion": 2,
            "clientVersion": "3.27.22",
            "target": local_target().unwrap(),
            "sourcePatches": [{"path": "patches/serve_run.mjs", "sha256": sha(patch)}],
            "files": [
                {"path": "runtime.cjs", "bytes": runtime.len(), "sha256": sha(runtime)},
                {"path": "native.node", "bytes": native.len(), "sha256": sha(native)}
            ]
        });
        let manifest_bytes = serde_json::to_vec(&manifest).unwrap();
        fs::write(assets.join("generated/manifest.json"), &manifest_bytes).unwrap();
        let wrapper = root.path().join("fake-node");
        fs::write(
            &wrapper,
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo v26.14.0; exit 0; fi\nexec node \"$@\"\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let options = Options {
            data_dir: data.clone(),
            assets_dir: assets.clone(),
            handshake_timeout: Duration::from_millis(500),
            write_timeout: Duration::from_millis(200),
            shutdown_grace: Duration::from_millis(150),
        };
        let preflight = Preflight {
            node: system_node(),
            bridge: assets.join("bridge/entrypoint.cjs"),
            target: local_target().unwrap().to_owned(),
            runtime_sha256: sha(runtime),
            manifest_sha256: sha(&manifest_bytes),
            storage_dir: data.join("local-loop").to_str().unwrap().to_owned(),
            data_dir: data.to_str().unwrap().to_owned(),
        };
        Self {
            root,
            options,
            preflight,
            wrapper,
        }
    }

    fn rewrite_manifest(&self, mutate: impl FnOnce(&mut Value)) {
        let path = self.options.assets_dir.join("generated/manifest.json");
        let mut value: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        mutate(&mut value);
        fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
    }

    async fn spawn(&self) -> Result<std::sync::Arc<super::Lifecycle>, Error> {
        let preflight = Preflight {
            node: self.preflight.node.clone(),
            bridge: self.preflight.bridge.clone(),
            target: self.preflight.target.clone(),
            runtime_sha256: self.preflight.runtime_sha256.clone(),
            manifest_sha256: self.preflight.manifest_sha256.clone(),
            storage_dir: self.preflight.storage_dir.clone(),
            data_dir: self.preflight.data_dir.clone(),
        };
        spawn(&self.options, preflight, "models-1".into()).await
    }
}

fn sha(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn write_packaging(fixture: &Fixture, mutate: impl FnOnce(&mut Value)) {
    let manifest = fs::read(fixture.options.assets_dir.join("generated/manifest.json")).unwrap();
    let manifest_json: Value = serde_json::from_slice(&manifest).unwrap();
    let mut paths: Vec<String> = manifest_json["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|record| format!("generated/{}", record["path"].as_str().unwrap()))
        .collect();
    paths.push("generated/manifest.json".into());
    paths.extend(
        manifest_json["sourcePatches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|patch| patch["path"].as_str().unwrap().to_owned()),
    );
    paths.extend(RUNTIME_MODULES.map(str::to_owned));
    paths.push("index.cjs".into());
    paths.extend(BRIDGE_FILES.map(|file| format!("bridge/{file}")));
    paths.sort();
    let files: Vec<Value> = paths
        .iter()
        .map(|path| {
            let bytes = fs::read(fixture.options.assets_dir.join(path)).unwrap();
            json!({"path": path, "bytes": bytes.len(), "sha256": sha(&bytes)})
        })
        .collect();
    let mut value = json!({
        "formatVersion": 1,
        "localLoop": {"manifestSha256": sha(&manifest), "files": files},
    });
    mutate(&mut value);
    fs::write(
        fixture.options.assets_dir.join(PACKAGING_FILE),
        serde_json::to_vec(&value).unwrap(),
    )
    .unwrap();
}

/// A concurrent test may fork between the lifecycle exit and this probe; the
/// lock is still released by the kernel, but not necessarily instantly.
async fn acquire_eventually(path: &Path) -> LocalLoopLease {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match LocalLoopLease::acquire(path) {
            Ok(lease) => return lease,
            Err(_) if Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(10)).await
            }
            Err(error) => panic!("local-loop lock was not released: {error}"),
        }
    }
}

#[test]
fn inspect_assets_accepts_the_fixture_and_reports_exact_hashes() {
    let fixture = Fixture::new("normal");
    let assets = inspect_assets(&fixture.options).unwrap();
    assert_eq!(assets.target, local_target().unwrap());
    let runtime = fs::read(fixture.options.assets_dir.join("generated/runtime.cjs")).unwrap();
    assert_eq!(assets.runtime_sha256, sha(&runtime));
    let manifest = fs::read(fixture.options.assets_dir.join("generated/manifest.json")).unwrap();
    assert_eq!(assets.manifest_sha256, sha(&manifest));
    assert_eq!(
        assets.storage_dir,
        fixture
            .options
            .data_dir
            .join("local-loop")
            .to_str()
            .unwrap()
    );
}

type ManifestMutation = Box<dyn Fn(&Fixture)>;

#[test]
fn inspect_assets_rejects_version_target_hash_and_closure_drift() {
    let cases: Vec<(&str, ManifestMutation)> = vec![
        (
            "client version",
            Box::new(|fixture: &Fixture| {
                fixture.rewrite_manifest(|value| value["clientVersion"] = json!("3.22.12"))
            }),
        ),
        (
            "target",
            Box::new(|fixture: &Fixture| {
                let local = local_target().unwrap();
                let drifted = if local == "linux-x64" {
                    "linux-arm64"
                } else {
                    "linux-x64"
                };
                assert_ne!(drifted, local);
                fixture.rewrite_manifest(|value| value["target"] = json!(drifted))
            }),
        ),
        (
            "hash mismatch",
            Box::new(|fixture: &Fixture| {
                let path = fixture.options.assets_dir.join("generated/runtime.cjs");
                let mut bytes = fs::read(&path).unwrap();
                bytes[0] ^= 0xff;
                fs::write(path, bytes).unwrap()
            }),
        ),
        (
            "wrong size",
            Box::new(|fixture: &Fixture| {
                fs::write(
                    fixture.options.assets_dir.join("generated/runtime.cjs"),
                    b"tampered",
                )
                .unwrap()
            }),
        ),
        (
            "does not list runtime",
            Box::new(|fixture: &Fixture| {
                fixture.rewrite_manifest(|value| value["files"] = json!([]))
            }),
        ),
        (
            "native .node",
            Box::new(|fixture: &Fixture| {
                fixture.rewrite_manifest(|value| {
                    let first = value["files"][0].clone();
                    value["files"] = json!([first]);
                })
            }),
        ),
        (
            "source patches",
            Box::new(|fixture: &Fixture| {
                fixture.rewrite_manifest(|value| value["sourcePatches"] = json!([]))
            }),
        ),
        (
            "patch",
            Box::new(|fixture: &Fixture| {
                fs::write(
                    fixture.options.assets_dir.join("patches/serve_run.mjs"),
                    b"tampered",
                )
                .unwrap()
            }),
        ),
        (
            "unsafe",
            Box::new(|fixture: &Fixture| {
                fixture.rewrite_manifest(|value| value["files"][0]["path"] = json!("../escape"))
            }),
        ),
        (
            "runtime module",
            Box::new(|fixture: &Fixture| {
                fs::remove_file(fixture.options.assets_dir.join("patches/resources.mjs")).unwrap()
            }),
        ),
        (
            "bridge",
            Box::new(|fixture: &Fixture| {
                fs::remove_file(fixture.options.assets_dir.join("bridge/entrypoint.cjs")).unwrap()
            }),
        ),
    ];
    for (needle, mutate) in cases {
        let fixture = Fixture::new("normal");
        mutate(&fixture);
        let error = inspect_assets(&fixture.options).unwrap_err().to_string();
        assert!(error.contains(needle), "expected {needle:?} in {error:?}");
    }
}

#[test]
fn inspect_assets_verifies_packaged_runtime_module_records() {
    let fixture = Fixture::new("normal");
    write_packaging(&fixture, |_| {});
    assert!(inspect_assets(&fixture.options).is_ok());

    for module in RUNTIME_MODULES {
        let fixture = Fixture::new("normal");
        write_packaging(&fixture, |_| {});
        fs::remove_file(fixture.options.assets_dir.join(module)).unwrap();
        let error = inspect_assets(&fixture.options).unwrap_err().to_string();
        assert!(
            error.contains(&format!("runtime module {module} is missing")),
            "{error}"
        );
    }

    for module in RUNTIME_MODULES {
        let fixture = Fixture::new("normal");
        write_packaging(&fixture, |_| {});
        let path = fixture.options.assets_dir.join(module);
        let mut bytes = fs::read(&path).unwrap();
        bytes[0] ^= 0xff;
        fs::write(&path, &bytes).unwrap();
        let error = inspect_assets(&fixture.options).unwrap_err().to_string();
        assert!(
            error.contains(&format!("runtime module {module} hash mismatch")),
            "{error}"
        );
    }

    for module in RUNTIME_MODULES {
        let fixture = Fixture::new("normal");
        write_packaging(&fixture, |value| {
            value["localLoop"]["files"]
                .as_array_mut()
                .unwrap()
                .retain(|record| record["path"] != module);
        });
        let error = inspect_assets(&fixture.options).unwrap_err().to_string();
        assert!(
            error.contains(&format!("does not list runtime module {module}")),
            "{error}"
        );
    }

    let fixture = Fixture::new("normal");
    write_packaging(&fixture, |value| {
        value["localLoop"]["manifestSha256"] = json!("0".repeat(64));
    });
    let error = inspect_assets(&fixture.options).unwrap_err().to_string();
    assert!(error.contains("manifest hash"), "{error}");

    for module in RUNTIME_MODULES {
        let fixture = Fixture::new("normal");
        write_packaging(&fixture, |value| {
            let record = value["localLoop"]["files"]
                .as_array()
                .unwrap()
                .iter()
                .find(|record| record["path"] == module)
                .unwrap()
                .clone();
            value["localLoop"]["files"]
                .as_array_mut()
                .unwrap()
                .push(record);
        });
        let error = inspect_assets(&fixture.options).unwrap_err().to_string();
        assert!(
            error.contains(&format!("runtime module {module} more than once")),
            "{error}"
        );
    }

    for path in [
        "patches/./switch.mjs",
        "patches/SWITCH.mjs",
        "patches\\switch.mjs",
    ] {
        let fixture = Fixture::new("normal");
        write_packaging(&fixture, |value| {
            let mut record = value["localLoop"]["files"]
                .as_array()
                .unwrap()
                .iter()
                .find(|record| record["path"] == "patches/switch.mjs")
                .unwrap()
                .clone();
            record["path"] = json!(path);
            if path == "patches/SWITCH.mjs" {
                record["bytes"] = json!(record["bytes"].as_u64().unwrap() + 1);
                record["sha256"] = json!("0".repeat(64));
            }
            value["localLoop"]["files"]
                .as_array_mut()
                .unwrap()
                .push(record);
        });
        let error = inspect_assets(&fixture.options).unwrap_err().to_string();
        assert!(error.contains("packaging"), "{error}");
    }

    let fixture = Fixture::new("normal");
    write_packaging(&fixture, |value| {
        let original = value["localLoop"]["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|record| record["path"] == "patches/switch.mjs")
            .unwrap()
            .clone();
        for (index, path) in ["patches/caf\u{00e9}.mjs", "patches/cafe\u{0301}.mjs"]
            .iter()
            .enumerate()
        {
            let mut record = original.clone();
            record["path"] = json!(path);
            record["bytes"] = json!(record["bytes"].as_u64().unwrap() + index as u64 + 1);
            record["sha256"] = json!(format!("{:0>64}", index));
            value["localLoop"]["files"]
                .as_array_mut()
                .unwrap()
                .push(record);
        }
    });
    let error = inspect_assets(&fixture.options).unwrap_err().to_string();
    if local_target().unwrap().starts_with("darwin-") {
        assert!(error.contains("path identity"), "{error}");
    } else {
        assert!(error.contains("exact"), "{error}");
    }

    let fixture = Fixture::new("normal");
    write_packaging(&fixture, |value| {
        let switch = value["localLoop"]["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|record| record["path"] == "patches/switch.mjs")
            .unwrap()
            .clone();
        let resources = value["localLoop"]["files"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|record| record["path"] == "patches/resources.mjs")
            .unwrap();
        resources["bytes"] = switch["bytes"].clone();
        resources["sha256"] = switch["sha256"].clone();
    });
    let error = inspect_assets(&fixture.options).unwrap_err().to_string();
    assert!(error.contains("content identity"), "{error}");

    // Packaged preflight proves internal consistency, not source provenance.
    // Release verification rejects this same synchronized change against the
    // repository source; preflight deliberately has no source-tree authority.
    let fixture = Fixture::new("normal");
    fs::write(
        fixture.options.assets_dir.join("patches/switch.mjs"),
        b"// synchronized tamper\n",
    )
    .unwrap();
    write_packaging(&fixture, |_| {});
    assert!(inspect_assets(&fixture.options).is_ok());

    let fixture = Fixture::new("normal");
    let manifest = fs::read(fixture.options.assets_dir.join("generated/manifest.json")).unwrap();
    let manifest_json: GeneratedManifest = serde_json::from_slice(&manifest).unwrap();
    let error = inspect_runtime_modules(&fixture.options, &manifest_json, &sha(&manifest), true)
        .unwrap_err()
        .to_string();
    assert!(error.contains("missing packaging.json"), "{error}");
}

#[tokio::test]
async fn spawn_handshakes_holds_the_lock_and_shutdown_releases_it() {
    let fixture = Fixture::new("normal");
    let lifecycle = fixture.spawn().await.unwrap();
    assert!(lifecycle.is_running());
    assert!(uuid::Uuid::parse_str(lifecycle.id()).is_ok());
    assert!(lifecycle.pid() > 0);
    assert!(fixture.options.sidecar_path().is_file());
    assert!(
        LocalLoopLease::acquire(&fixture.options.data_dir).is_err(),
        "the running lifecycle owns the lock"
    );

    let exit = lifecycle.shutdown("test").await.unwrap();
    assert_eq!(
        exit,
        Exit {
            code: Some(0),
            reason: ExitReason::Shutdown,
            failure: None,
        }
    );
    assert!(matches!(lifecycle.state(), State::Exited(_)));
    assert!(!fixture.options.sidecar_path().exists());
    let _lease = acquire_eventually(&fixture.options.data_dir).await;
}

#[tokio::test]
async fn a_crash_is_reaped_and_the_next_spawn_uses_a_new_lifecycle() {
    let fixture = Fixture::new("crash");
    let first = fixture.spawn().await.unwrap();
    let exit = first.wait_exit().await;
    assert_eq!(
        exit,
        Exit {
            code: Some(7),
            reason: ExitReason::Crashed,
            failure: None,
        }
    );
    let lease = acquire_eventually(&fixture.options.data_dir).await;
    drop(lease);

    let second = fixture.spawn().await.unwrap();
    assert_ne!(first.id(), second.id());
    assert_eq!(
        second.shutdown("test").await.unwrap(),
        Exit {
            code: Some(0),
            reason: ExitReason::Shutdown,
            failure: None,
        }
    );
}

#[tokio::test]
async fn stdout_pollution_and_unknown_frames_fail_closed_and_release_the_lock() {
    for (mode, needle) in [
        ("pollute-before-ready", "stdout-protocol-error"),
        ("bad-frame", "stdout-protocol-error"),
        ("bad-hello", "local-loop-unavailable"),
    ] {
        let fixture = Fixture::new(mode);
        let error = match fixture.spawn().await {
            Ok(lifecycle) => {
                lifecycle.wait_exit().await;
                "unexpected success".to_owned()
            }
            Err(error) => error.to_string(),
        };
        assert!(error.contains(needle), "{mode}: {error}");
        let _lease = acquire_eventually(&fixture.options.data_dir).await;
    }
}

#[tokio::test]
async fn a_silent_bridge_times_out_and_is_killed() {
    let fixture = Fixture::new("silent");
    let started = Instant::now();
    let error = match fixture.spawn().await {
        Ok(lifecycle) => {
            lifecycle.wait_exit().await;
            "unexpected success".to_owned()
        }
        Err(error) => error.to_string(),
    };
    assert!(error.contains("handshake timed out"), "{error}");
    assert!(started.elapsed() >= Duration::from_millis(450));
    assert!(started.elapsed() < Duration::from_secs(2));
    let _lease = acquire_eventually(&fixture.options.data_dir).await;
}

#[tokio::test]
async fn an_unknown_response_id_fails_the_running_lifecycle() {
    let fixture = Fixture::new("unknown-response");
    let lifecycle = fixture.spawn().await.unwrap();
    let exit = lifecycle.wait_exit().await;
    assert_eq!(exit.reason, ExitReason::ProtocolError);
    assert_eq!(exit.failure.as_deref(), Some("unknown-response-id"));
    let _lease = acquire_eventually(&fixture.options.data_dir).await;
}

#[tokio::test]
async fn a_half_frame_eof_is_an_ipc_failure_not_a_clean_close() {
    let fixture = Fixture::new("half-frame");
    let lifecycle = fixture.spawn().await.unwrap();
    lifecycle
        .send(half_frame_trigger(&lifecycle))
        .await
        .unwrap();
    let exit = tokio::time::timeout(Duration::from_secs(2), lifecycle.wait_exit())
        .await
        .expect("a half frame must terminate the lifecycle");
    assert_eq!(exit.reason, ExitReason::ProtocolError);
    assert_eq!(exit.failure.as_deref(), Some("ipc-eof"));
    let _lease = acquire_eventually(&fixture.options.data_dir).await;
}

#[tokio::test]
async fn half_frame_failure_is_preserved_across_repeated_lifecycles() {
    for _ in 0..8 {
        let fixture = Fixture::new("half-frame");
        let lifecycle = fixture.spawn().await.unwrap();
        lifecycle
            .send(half_frame_trigger(&lifecycle))
            .await
            .unwrap();
        let exit = tokio::time::timeout(Duration::from_secs(2), lifecycle.wait_exit())
            .await
            .expect("a half frame must terminate the lifecycle");
        assert_eq!(exit.reason, ExitReason::ProtocolError);
        assert_eq!(exit.failure.as_deref(), Some("ipc-eof"));
        let _lease = acquire_eventually(&fixture.options.data_dir).await;
    }
}

#[test]
fn a_recorded_failure_is_part_of_the_published_exit() {
    let phase = Phase::new();
    assert!(phase.record_failure("ipc-eof"));
    phase.set_exited(Some(0), ExitReason::Shutdown);
    assert_eq!(
        phase.get(),
        State::Exited(Exit {
            code: Some(0),
            reason: ExitReason::ProtocolError,
            failure: Some("ipc-eof".into()),
        })
    );
}

#[test]
fn a_failure_after_the_exit_cannot_rewrite_it() {
    let phase = Phase::new();
    phase.set_exited(Some(0), ExitReason::Shutdown);
    assert!(!phase.record_failure("ipc-eof"));
    assert_eq!(
        phase.get(),
        State::Exited(Exit {
            code: Some(0),
            reason: ExitReason::Shutdown,
            failure: None,
        })
    );
}

#[test]
fn concurrent_failure_records_and_exit_publication_stay_consistent() {
    use std::sync::{Arc as StdArc, Barrier};
    for _ in 0..1000 {
        let phase = Phase::new();
        let barrier = StdArc::new(Barrier::new(2));
        let recorder = {
            let phase = StdArc::clone(&phase);
            let barrier = StdArc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                phase.record_failure("ipc-eof")
            })
        };
        let publisher = {
            let phase = StdArc::clone(&phase);
            let barrier = StdArc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                phase.set_exited(Some(0), ExitReason::Shutdown);
            })
        };
        let recorded = recorder.join().unwrap();
        publisher.join().unwrap();
        match phase.get() {
            State::Exited(exit) => {
                if recorded {
                    assert_eq!(exit.reason, ExitReason::ProtocolError);
                    assert_eq!(exit.failure.as_deref(), Some("ipc-eof"));
                } else {
                    assert_eq!(exit.failure, None);
                }
            }
            other => panic!("the phase must be terminal: {other:?}"),
        }
    }
}

#[tokio::test]
async fn application_frames_are_forwarded_and_stale_responses_are_dropped() {
    let fixture = Fixture::new("responses");
    let lifecycle = fixture.spawn().await.unwrap();
    let mut events = lifecycle.take_events().await.unwrap();
    assert_eq!(
        lifecycle
            .responses()
            .allocate(ipc::Direction::RustToNode)
            .unwrap(),
        1
    );
    let frame = ipc::OutboundFrame::new(ipc::FrameType::ClientMessage, lifecycle.id())
        .string("request_id", "r")
        .string("session_id", "s")
        .string("turn_id", "t")
        .binary(b"run".to_vec());
    lifecycle.send(frame).await.unwrap();

    let first = tokio::time::timeout(Duration::from_secs(1), events.recv())
        .await
        .expect("first response")
        .expect("event stream");
    assert_eq!(first.frame.kind(), ipc::FrameType::CheckpointResult);
    assert_eq!(first.frame.string("session_id"), Some("session-1"));
    assert!(
        tokio::time::timeout(Duration::from_millis(200), events.recv())
            .await
            .is_err(),
        "the stale response must not be forwarded"
    );
    assert_eq!(
        lifecycle.shutdown("test").await.unwrap().reason,
        ExitReason::Shutdown
    );
}

#[tokio::test]
async fn stdin_eof_is_a_normal_close_request() {
    let fixture = Fixture::new("exit-on-eof");
    let lifecycle = fixture.spawn().await.unwrap();
    lifecycle.close_input().await;
    let exit = lifecycle.wait_exit().await;
    assert_eq!(
        exit,
        Exit {
            code: Some(0),
            reason: ExitReason::Shutdown,
            failure: None,
        }
    );
    let _lease = acquire_eventually(&fixture.options.data_dir).await;
}

#[tokio::test]
async fn a_stubborn_bridge_is_killed_after_the_eof_grace() {
    let fixture = Fixture::new("stubborn");
    let lifecycle = fixture.spawn().await.unwrap();
    let started = Instant::now();
    let exit = lifecycle.shutdown("test").await.unwrap();
    assert_eq!(exit.reason, ExitReason::Crashed);
    assert!(!exit.code.is_some_and(|code| code == 0));
    assert!(started.elapsed() >= Duration::from_millis(250));
    let _lease = acquire_eventually(&fixture.options.data_dir).await;
}

#[tokio::test]
async fn sends_during_closing_report_shutdown_in_progress() {
    let fixture = Fixture::new("stubborn");
    let lifecycle = fixture.spawn().await.unwrap();
    let closing = {
        let lifecycle = std::sync::Arc::clone(&lifecycle);
        tokio::spawn(async move { lifecycle.shutdown("test").await })
    };
    let deadline = Instant::now() + Duration::from_secs(2);
    while lifecycle.state() != State::Closing {
        assert!(Instant::now() < deadline, "lifecycle never entered Closing");
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let frame = ipc::OutboundFrame::new(ipc::FrameType::ClientMessage, lifecycle.id())
        .string("request_id", "r")
        .string("session_id", "s")
        .string("turn_id", "t")
        .binary(b"late".to_vec());
    let error = lifecycle.send(frame).await.unwrap_err();
    assert_eq!(error, ipc::Error::Shutdown);
    assert_eq!(error.code(), "shutdown-in-progress");
    let exit = closing.await.unwrap().unwrap();
    assert_eq!(exit.reason, ExitReason::Crashed);
}

#[tokio::test]
async fn sends_after_exit_report_local_loop_unavailable() {
    let fixture = Fixture::new("normal");
    let lifecycle = fixture.spawn().await.unwrap();
    lifecycle.shutdown("test").await.unwrap();
    let frame = ipc::OutboundFrame::new(ipc::FrameType::ClientMessage, lifecycle.id())
        .string("request_id", "r")
        .string("session_id", "s")
        .string("turn_id", "t")
        .binary(b"late".to_vec());
    let error = lifecycle.send(frame).await.unwrap_err();
    assert_eq!(error, ipc::Error::Closed);
    assert_eq!(error.code(), "local-loop-unavailable");
}

// Re-executed so `node::resolve` sees BYOK_NODE before its process-wide cache.
const SUPERVISOR_CHILD: &str = "BYOK_SUPERVISOR_CHILD";
const SUPERVISOR_MARKER: &str = "BYOK_SUPERVISOR_MARKER";
const SUPERVISOR_ASSETS: &str = "BYOK_SUPERVISOR_ASSETS";
const SUPERVISOR_DATA: &str = "BYOK_SUPERVISOR_DATA";

#[cfg(unix)]
#[test]
fn ensure_running_reuses_one_lifecycle() {
    let fixture = Fixture::new("normal");
    let marker = fixture.root.path().join("marker");
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "local_loop::supervisor::tests::ensure_running_reuses_one_lifecycle_child",
            "--ignored",
            "--nocapture",
        ])
        .env(SUPERVISOR_CHILD, "1")
        .env(SUPERVISOR_MARKER, &marker)
        .env(SUPERVISOR_ASSETS, &fixture.options.assets_dir)
        .env(SUPERVISOR_DATA, &fixture.options.data_dir)
        .env("BYOK_NODE", &fixture.wrapper)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "child failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read_to_string(marker).unwrap(), "ok");
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "re-executed by its wrapper test"]
async fn ensure_running_reuses_one_lifecycle_child() {
    if std::env::var_os(SUPERVISOR_CHILD).is_none() {
        return;
    }
    let options = Options {
        data_dir: PathBuf::from(std::env::var_os(SUPERVISOR_DATA).unwrap()),
        assets_dir: PathBuf::from(std::env::var_os(SUPERVISOR_ASSETS).unwrap()),
        handshake_timeout: Duration::from_millis(1000),
        write_timeout: Duration::from_millis(500),
        shutdown_grace: Duration::from_millis(500),
    };
    let marker = PathBuf::from(std::env::var_os(SUPERVISOR_MARKER).unwrap());
    let data_dir = options.data_dir.clone();
    let local_loop = LocalLoop::new(options);
    let first = local_loop.ensure_running("models-1").await.unwrap();
    let second = local_loop.ensure_running("models-1").await.unwrap();
    assert_eq!(first.id(), second.id());
    assert_eq!(first.pid(), second.pid());
    local_loop.shutdown().await.unwrap();
    let error = match local_loop.ensure_running("models-1").await {
        Ok(_) => panic!("ensure_running must be rejected after final shutdown"),
        Err(error) => error,
    };
    assert_eq!(error.code(), "shutdown-in-progress");
    // App shutdown order: the loop is final and its writer lock is free before
    // any later plugin settlement observes the closed facade.
    let _released = LocalLoopLease::acquire(&data_dir)
        .expect("final shutdown must release the writer lock before returning");
    fs::write(marker, b"ok").unwrap();
}

fn half_frame_trigger(lifecycle: &std::sync::Arc<super::Lifecycle>) -> ipc::OutboundFrame {
    ipc::OutboundFrame::new(ipc::FrameType::ClientMessage, lifecycle.id())
        .string("request_id", "r")
        .string("session_id", "s")
        .string("turn_id", "t")
        .binary(b"half".to_vec())
}

async fn wait_for_file(path: &std::path::Path) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while !path.exists() {
        assert!(
            Instant::now() < deadline,
            "file was not created: {}",
            path.display()
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn reaper_terminal_wins_over_a_late_half_frame() {
    let fixture = Fixture::new("queued-half-frame");
    let lifecycle = fixture.spawn().await.unwrap();
    let mut events = lifecycle.take_events().await.unwrap();
    let exit = tokio::time::timeout(Duration::from_secs(2), lifecycle.wait_exit())
        .await
        .expect("the reaper must publish Exited");
    assert_eq!(exit.reason, ExitReason::Crashed);
    assert_eq!(exit.failure, None);

    let _released = events.recv().await.expect("a queued frame");
    let started = Instant::now();
    let exit = tokio::time::timeout(Duration::from_secs(2), lifecycle.shutdown("test"))
        .await
        .expect("shutdown must not hang after Exited")
        .unwrap();
    assert_eq!(exit.reason, ExitReason::Crashed);
    assert!(started.elapsed() < Duration::from_secs(1));
    let _lease = acquire_eventually(&fixture.options.data_dir).await;
}

#[tokio::test]
async fn a_non_reading_child_fails_backpressure_and_shutdown_reaps() {
    let fixture = Fixture::new("no-read");
    let lifecycle = fixture.spawn().await.unwrap();
    let frame = ipc::OutboundFrame::new(ipc::FrameType::ClientMessage, lifecycle.id())
        .string("request_id", "r")
        .string("session_id", "s")
        .string("turn_id", "t")
        .binary(vec![0u8; 1024 * 1024]);
    let started = Instant::now();
    let error = lifecycle.send(frame).await.unwrap_err();
    assert_eq!(error, ipc::Error::BackpressureTimeout);
    assert_eq!(error.code(), "ipc-backpressure-timeout");
    assert!(started.elapsed() < Duration::from_secs(2));

    let exit = tokio::time::timeout(Duration::from_secs(2), lifecycle.shutdown("test"))
        .await
        .expect("shutdown must reap a stuck writer")
        .unwrap();
    assert_eq!(exit.reason, ExitReason::ProtocolError);
    assert_eq!(exit.failure.as_deref(), Some("ipc-backpressure-timeout"));
    let _lease = acquire_eventually(&fixture.options.data_dir).await;
}

#[tokio::test]
async fn a_destroyed_child_stdin_fails_the_lifecycle() {
    let fixture = Fixture::new("destroy-stdin");
    let lifecycle = fixture.spawn().await.unwrap();
    wait_for_file(&fixture.options.data_dir.join("local-loop.lock.destroyed")).await;
    let frame = ipc::OutboundFrame::new(ipc::FrameType::ClientMessage, lifecycle.id())
        .string("request_id", "r")
        .string("session_id", "s")
        .string("turn_id", "t")
        .binary(b"x".to_vec());
    let error = lifecycle.send(frame).await.unwrap_err();
    assert_eq!(error.code(), "ipc-eof");
    let exit = tokio::time::timeout(Duration::from_secs(2), lifecycle.wait_exit())
        .await
        .expect("broken pipe must fail the lifecycle");
    assert_eq!(exit.reason, ExitReason::ProtocolError);
    assert_eq!(exit.failure.as_deref(), Some("ipc-eof"));
    let _ = lifecycle.shutdown("test").await;
    let _lease = acquire_eventually(&fixture.options.data_dir).await;
}

#[tokio::test]
async fn foreign_hello_ready_is_rejected() {
    let fixture = Fixture::new("foreign-hello");
    let error = match fixture.spawn().await {
        Ok(lifecycle) => {
            let _ = lifecycle.shutdown("test").await;
            "unexpected success".to_owned()
        }
        Err(error) => error.to_string(),
    };
    assert!(error.contains("lifecycle-mismatch"), "{error}");
    let _lease = acquire_eventually(&fixture.options.data_dir).await;
}

#[tokio::test]
async fn v1_hello_ready_is_rejected_fatally_without_v1_fallback() {
    let fixture = Fixture::new("v1-hello");
    let error = match fixture.spawn().await {
        Ok(lifecycle) => {
            let _ = lifecycle.shutdown("test").await;
            "unexpected success".to_owned()
        }
        Err(error) => error.to_string(),
    };
    assert!(error.contains("stdout-protocol-error"), "{error}");
    let _lease = acquire_eventually(&fixture.options.data_dir).await;
}

#[tokio::test]
async fn foreign_frames_are_dropped_without_terminal_side_effects() {
    let fixture = Fixture::new("foreign-frame");
    let lifecycle = fixture.spawn().await.unwrap();
    let mut events = lifecycle.take_events().await.unwrap();
    let first = tokio::time::timeout(Duration::from_secs(1), events.recv())
        .await
        .expect("valid frame")
        .expect("event stream");
    assert_eq!(first.frame.kind(), ipc::FrameType::ServerMessage);
    assert_eq!(first.frame.string("event_id"), Some("2"));
    assert_eq!(first.frame.lifecycle_id(), lifecycle.id());
    assert!(
        tokio::time::timeout(Duration::from_millis(100), events.recv())
            .await
            .is_err(),
        "the foreign frame must not be forwarded"
    );
    assert!(lifecycle.is_running());
    lifecycle.shutdown("test").await.unwrap();
}

#[tokio::test]
async fn outbound_foreign_lifecycle_is_rejected() {
    let fixture = Fixture::new("normal");
    let lifecycle = fixture.spawn().await.unwrap();
    let frame = ipc::OutboundFrame::new(
        ipc::FrameType::ClientMessage,
        "33333333-3333-4333-8333-333333333333",
    )
    .string("request_id", "r")
    .string("session_id", "s")
    .string("turn_id", "t")
    .binary(b"x".to_vec());
    let error = lifecycle.send(frame).await.unwrap_err();
    assert_eq!(error, ipc::Error::Protocol("lifecycle-mismatch"));
    lifecycle.shutdown("test").await.unwrap();
}

#[tokio::test]
async fn a_live_child_that_closes_stdout_fails_the_lifecycle() {
    let fixture = Fixture::new("stdout-close");
    let lifecycle = fixture.spawn().await.unwrap();
    let exit = tokio::time::timeout(Duration::from_secs(2), lifecycle.wait_exit())
        .await
        .expect("clean stdout EOF must terminate the lifecycle");
    assert_eq!(exit.reason, ExitReason::ProtocolError);
    assert_eq!(exit.failure.as_deref(), Some("ipc-eof"));
    let _ = lifecycle.shutdown("test").await;
    let _lease = acquire_eventually(&fixture.options.data_dir).await;
}

#[tokio::test]
async fn dropping_the_event_receiver_terminates_the_lifecycle() {
    let fixture = Fixture::new("echo");
    let lifecycle = fixture.spawn().await.unwrap();
    let events = lifecycle.take_events().await.unwrap();
    drop(events);
    let exit = tokio::time::timeout(Duration::from_secs(2), lifecycle.wait_exit())
        .await
        .expect("a dropped consumer must terminate the lifecycle");
    assert_eq!(exit.reason, ExitReason::ProtocolError);
    assert_eq!(exit.failure.as_deref(), Some("local-loop-unavailable"));
    let _ = lifecycle.shutdown("test").await;
    let _lease = acquire_eventually(&fixture.options.data_dir).await;
}

#[tokio::test]
async fn send_never_runs_after_the_shutdown_frame() {
    let fixture = Fixture::new("record");
    let lifecycle = std::sync::Arc::new(fixture.spawn().await.unwrap());
    let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(11));
    let mut senders = Vec::new();
    for index in 0..9 {
        let lifecycle = std::sync::Arc::clone(&lifecycle);
        let barrier = std::sync::Arc::clone(&barrier);
        senders.push(tokio::spawn(async move {
            barrier.wait().await;
            let frame = ipc::OutboundFrame::new(ipc::FrameType::ClientMessage, lifecycle.id())
                .string("request_id", format!("r{index}"))
                .string("session_id", "s")
                .string("turn_id", "t")
                .binary(b"x".to_vec());
            let _ = lifecycle.send(frame).await;
        }));
    }
    let shutdown = {
        let lifecycle = std::sync::Arc::clone(&lifecycle);
        let barrier = std::sync::Arc::clone(&barrier);
        tokio::spawn(async move {
            barrier.wait().await;
            lifecycle.shutdown("test").await
        })
    };
    barrier.wait().await;
    for sender in senders {
        sender.await.unwrap();
    }
    let _ = shutdown.await.unwrap().unwrap();

    let log =
        std::fs::read_to_string(fixture.options.data_dir.join("local-loop.lock.frames")).unwrap();
    let frames: Vec<&str> = log.lines().collect();
    let shutdown_at = frames
        .iter()
        .position(|frame| *frame == "shutdown")
        .expect("the shutdown frame must be written");
    assert!(
        frames[shutdown_at + 1..]
            .iter()
            .all(|frame| *frame != "client_message"),
        "no application frame may follow the shutdown frame: {frames:?}"
    );
}

const RACE_CHILD: &str = "BYOK_RACE_CHILD";
const RACE_MARKER: &str = "BYOK_RACE_MARKER";
const RACE_ASSETS: &str = "BYOK_RACE_ASSETS";
const RACE_DATA: &str = "BYOK_RACE_DATA";

#[cfg(unix)]
#[test]
fn ensure_running_and_shutdown_have_no_toctou() {
    let fixture = Fixture::new("normal");
    let marker = fixture.root.path().join("race-marker");
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "local_loop::supervisor::tests::ensure_running_and_shutdown_have_no_toctou_child",
            "--ignored",
            "--nocapture",
        ])
        .env(RACE_CHILD, "1")
        .env(RACE_MARKER, &marker)
        .env(RACE_ASSETS, &fixture.options.assets_dir)
        .env(RACE_DATA, &fixture.options.data_dir)
        .env("BYOK_NODE", &fixture.wrapper)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "child failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read_to_string(marker).unwrap(), "ok");
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "re-executed by its wrapper test"]
async fn ensure_running_and_shutdown_have_no_toctou_child() {
    if std::env::var_os(RACE_CHILD).is_none() {
        return;
    }
    let options = Options {
        data_dir: PathBuf::from(std::env::var_os(RACE_DATA).unwrap()),
        assets_dir: PathBuf::from(std::env::var_os(RACE_ASSETS).unwrap()),
        handshake_timeout: Duration::from_millis(1000),
        write_timeout: Duration::from_millis(500),
        shutdown_grace: Duration::from_millis(500),
    };
    let marker = PathBuf::from(std::env::var_os(RACE_MARKER).unwrap());
    let local_loop = LocalLoop::new(options);
    let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(10));
    let mut ensures = Vec::new();
    for _ in 0..8 {
        let local_loop = local_loop.clone();
        let barrier = std::sync::Arc::clone(&barrier);
        ensures.push(tokio::spawn(async move {
            barrier.wait().await;
            local_loop.ensure_running("models-1").await.map(|_| ())
        }));
    }
    let shutdown = {
        let local_loop = local_loop.clone();
        let barrier = std::sync::Arc::clone(&barrier);
        tokio::spawn(async move {
            barrier.wait().await;
            local_loop.shutdown().await
        })
    };
    barrier.wait().await;
    for ensure in ensures {
        if let Err(error) = ensure.await.unwrap() {
            assert_eq!(error.code(), "shutdown-in-progress");
        }
    }
    shutdown.await.unwrap().unwrap();
    assert!(local_loop.current().await.is_none());
    let error = match local_loop.ensure_running("models-1").await {
        Ok(_) => panic!("ensure_running must be rejected after final shutdown"),
        Err(error) => error,
    };
    assert_eq!(error.code(), "shutdown-in-progress");
    fs::write(marker, b"ok").unwrap();
}

#[cfg(unix)]
#[test]
fn ensure_running_replaces_a_crashed_lifecycle() {
    let fixture = Fixture::new("crash");
    let marker = fixture.root.path().join("crash-replace-marker");
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "local_loop::supervisor::tests::ensure_running_replaces_a_crashed_lifecycle_child",
            "--ignored",
            "--nocapture",
        ])
        .env(RACE_CHILD, "1")
        .env(RACE_MARKER, &marker)
        .env(RACE_ASSETS, &fixture.options.assets_dir)
        .env(RACE_DATA, &fixture.options.data_dir)
        .env("BYOK_NODE", &fixture.wrapper)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "child failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read_to_string(marker).unwrap(), "ok");
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "re-executed by its wrapper test"]
async fn ensure_running_replaces_a_crashed_lifecycle_child() {
    if std::env::var_os(RACE_CHILD).is_none() {
        return;
    }
    let options = Options {
        data_dir: PathBuf::from(std::env::var_os(RACE_DATA).unwrap()),
        assets_dir: PathBuf::from(std::env::var_os(RACE_ASSETS).unwrap()),
        handshake_timeout: Duration::from_millis(1000),
        write_timeout: Duration::from_millis(500),
        shutdown_grace: Duration::from_millis(500),
    };
    let marker = PathBuf::from(std::env::var_os(RACE_MARKER).unwrap());
    let local_loop = LocalLoop::new(options);
    let first = local_loop.ensure_running("models-1").await.unwrap();
    let first_id = first.id().to_owned();
    let exit = tokio::time::timeout(Duration::from_secs(2), first.wait_exit())
        .await
        .expect("crash exit")
        .clone();
    assert_eq!(exit.reason, ExitReason::Crashed);
    let second = local_loop.ensure_running("models-1").await.unwrap();
    assert_ne!(first_id, second.id());
    local_loop.shutdown().await.unwrap();
    fs::write(marker, b"ok").unwrap();
}

#[tokio::test]
async fn unknown_frames_are_rejected_without_terminating_the_lifecycle() {
    let fixture = Fixture::new("unknown-frame");
    let lifecycle = fixture.spawn().await.unwrap();
    let mut events = lifecycle.take_events().await.unwrap();
    let first = tokio::time::timeout(Duration::from_secs(1), events.recv())
        .await
        .expect("valid frame")
        .expect("event stream");
    assert_eq!(first.frame.kind(), ipc::FrameType::ServerMessage);
    assert_eq!(first.frame.string("event_id"), Some("2"));
    assert!(lifecycle.is_running());
    lifecycle.shutdown("test").await.unwrap();
}

#[test]
fn desktop_stager_and_supervisor_agree_on_required_bridge_modules() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let output = Command::new("node")
        .current_dir(root)
        .args(["--input-type=module", "-e", "import { BRIDGE_FILES } from './apps/desktop/scripts/fetch-local-loop-assets.mjs'; process.stdout.write(JSON.stringify(BRIDGE_FILES));"])
        .output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut staged: Vec<String> = serde_json::from_slice(&output.stdout).unwrap();
    let mut admitted = BRIDGE_FILES
        .iter()
        .map(|file| file.to_string())
        .collect::<Vec<_>>();
    staged.sort();
    admitted.sort();
    assert_eq!(
        admitted, staged,
        "a staged bridge dependency must pass packaged runtime admission"
    );
}
