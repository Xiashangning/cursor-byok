use super::*;

fn action_params(action: &str) -> serde_json::Value {
    serde_json::json!({
        "resourceType": "account",
        "actionId": action,
        "resource": {"id": "fixture", "type": "account", "key": "fixture",
                     "privateData": {}, "state": {"status": "ready"}}
    })
}

async fn action_worker(directory: &std::path::Path) -> PluginWorker {
    let executable = PathBuf::from("deno");
    let entry_path = directory.join("main.ts");
    std::fs::write(
        &entry_path,
        include_str!("../../fixtures/plugin/resource_actions.ts"),
    )
    .unwrap();
    let loader =
        super::super::super::definition::PluginDefinitionLoader::for_test(directory).unwrap();
    let definition = loader
        .load(&executable, directory, &entry_path)
        .await
        .unwrap();
    let entry = PluginEntry {
        directory: directory.to_owned(),
        entry: entry_path,
        manifest: serde_json::from_value(serde_json::json!({
            "apiVersion": 1, "id": "dev.actions", "name": "Actions", "version": "1.0.0",
            "icon": "unused.svg", "entry": "main.ts"
        }))
        .unwrap(),
        definition,
        icon: String::new(),
    };
    let store = Store::connect("sqlite::memory:").await.unwrap();
    PluginWorker::new(&entry, executable, loader, store)
}

/// The old stdout reader can disappear without delivering EOF (abort/hang).
/// Respawn must still fail the old generation explicitly; otherwise the
/// invocation has no result path and waits for the full invocation timeout.
#[tokio::test]
#[ignore = "requires deno"]
async fn a_dead_reader_generation_is_failed_before_respawn() {
    let directory = tempfile::tempdir().unwrap();
    let worker = action_worker(directory.path()).await;
    let mut waiting = worker
        .invoke_streaming(
            "resource.action",
            action_params("wait"),
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    assert!(
        !worker.inner.host.invocations.lock().await.is_empty(),
        "the waiting invocation must be registered before the reader disappears"
    );

    {
        let mut process = worker.inner.process.lock().await;
        let current = process.as_mut().expect("worker process exists");
        current.reader.abort();
        let _ = current.child.start_kill();
    }
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let finished = {
                let mut process = worker.inner.process.lock().await;
                process.as_mut().is_none_or(|process| {
                    process.reader.is_finished()
                        || process.child.try_wait().ok().flatten().is_some()
                })
            };
            if finished {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the dead process must be observed before the next invocation");

    let value = tokio::time::timeout(
        Duration::from_secs(10),
        worker.invoke(
            "resource.action",
            action_params("details"),
            CancellationToken::new(),
        ),
    )
    .await
    .expect("a new invocation must restart the worker, not wait for the old reader")
    .expect("the new generation answers normally");
    assert_eq!(value["title"], "Details");

    assert!(
        matches!(
            tokio::time::timeout(Duration::from_secs(5), waiting.recv())
                .await
                .expect("the old generation must be failed explicitly"),
            Some(WorkerStreamItem::Result(Err(_)))
        ),
        "the invocation of a dead reader must receive a terminal error"
    );
    let _ = worker.stop().await;
}

#[tokio::test]
#[ignore = "requires deno"]
async fn host_calls_larger_than_one_mib_complete_normally() {
    let directory = tempfile::tempdir().unwrap();
    let executable = PathBuf::from("deno");
    let entry_path = directory.path().join("main.ts");
    std::fs::write(
        &entry_path,
        include_str!("../../fixtures/plugin/large_host_call.ts"),
    )
    .unwrap();
    let loader =
        super::super::super::definition::PluginDefinitionLoader::for_test(directory.path())
            .unwrap();
    let definition = loader
        .load(&executable, directory.path(), &entry_path)
        .await
        .unwrap();
    let entry = PluginEntry {
        directory: directory.path().to_owned(),
        entry: entry_path,
        manifest: serde_json::from_value(serde_json::json!({
            "apiVersion": 1, "id": "dev.large-host-call", "name": "Large host call",
            "version": "1.0.0", "icon": "unused.svg", "entry": "main.ts",
            "permissions": {"network": ["127.0.0.1"]}
        }))
        .unwrap(),
        definition,
        icon: String::new(),
    };
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let worker = PluginWorker::new(&entry, executable, loader, store);

    let value = tokio::time::timeout(
        Duration::from_secs(10),
        worker.invoke(
            "provider.invoke",
            serde_json::json!({
                "providerId": "test",
                "model": {"id": "large", "displayName": "Large"},
                "resource": null,
                "request": {}
            }),
            CancellationToken::new(),
        ),
    )
    .await
    .expect("the large host call must settle")
    .expect("the large host call must reach the host without killing the worker");
    assert_eq!(value["status"], "completed");
    let _ = worker.stop().await;
}
