use super::*;

#[tokio::test]
async fn explicit_model_identity_is_independent_of_fetch_or_stream_transport() {
    for stream in [false, true] {
        let id = format!("explicit-{stream}");
        let (_root, store, recorder) = recorder(true, &id).await;
        let host = host_with_recorder(store.clone(), recorder).await;
        let mut auxiliary = network_params();
        auxiliary["purpose"] = "auxiliary".into();
        auxiliary["body"] = r#"{"refresh_token":"auth-only"}"#.into();
        assert!(host
            .request("invocation", &auxiliary)
            .await
            .unwrap()
            .2
            .is_none());
        let mut model = network_params();
        model["body"] = serde_json::json!({"model":"chosen-model","stream":stream})
            .to_string()
            .into();
        assert!(host
            .request("invocation", &model)
            .await
            .unwrap()
            .2
            .is_some());
        let persisted = store.llm_call_request(&id).await.unwrap().unwrap();
        assert_eq!(
            persisted.body,
            serde_json::json!({"model":"chosen-model","stream":stream})
        );
        assert!(!persisted.body.to_string().contains("auth-only"));
    }
}

#[tokio::test]
async fn a_non_provider_invocation_cannot_claim_a_model_recorder() {
    let (_root, store, recorder) = recorder(true, "non-provider").await;
    let host = host_with_recorder(store.clone(), recorder).await;
    let mut state = host.invocations.lock().await.remove("invocation").unwrap();
    Arc::get_mut(&mut state).unwrap().method = "resource.refresh".into();
    host.invocations
        .lock()
        .await
        .insert("invocation".into(), state);
    assert!(host.request("invocation", &network_params()).await.is_err());
    assert!(store
        .llm_call_request("non-provider")
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn oversized_worker_frames_are_rejected_from_the_header() {
    let bytes = (MAX_WORKER_FRAME_BYTES as u32 + 1).to_le_bytes();
    let mut input = BufReader::new(bytes.as_slice());
    assert!(matches!(
        read_worker_frame(&mut input).await,
        Err(Error::Protocol(message)) if message == "plugin worker frame exceeds byte limit"
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn stop_kills_a_worker_while_a_real_stdin_write_is_pending() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let executable = root.path().join("non-reader.sh");
    std::fs::write(&executable, "#!/bin/sh\nexec /bin/sleep 60\n").unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(root.path().join("unused.ts"), "// unused\n").unwrap();
    let loader =
        super::super::super::definition::PluginDefinitionLoader::for_test(root.path()).unwrap();
    let entry = PluginEntry { directory:root.path().into(), entry:root.path().join("unused.ts"), manifest:serde_json::from_value(serde_json::json!({"apiVersion":1,"id":"com.nonreader","name":"Non reader","version":"1.0.0","entry":"unused.ts","icon":"unused.svg"})).unwrap(), definition:serde_json::from_value(serde_json::json!({"providers":[]})).unwrap(), icon:String::new() };
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let worker = PluginWorker::new(&entry, executable, loader, store);
    let mut items = worker
        .invoke_streaming(
            "test",
            serde_json::Value::Null,
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    let stdin = worker
        .inner
        .process
        .lock()
        .await
        .as_ref()
        .unwrap()
        .stdin
        .clone();
    let params = serde_json::json!({"large":"x".repeat(4 * 1024 * 1024)});
    let message = HostMessage::Request {
        id: "blocked",
        method: "test",
        params: &params,
    };
    let write = write_message(&stdin, &message, None);
    tokio::pin!(write);
    assert!(
        futures_util::poll!(&mut write).is_pending(),
        "the oversized pipe write must actually be waiting"
    );
    tokio::time::timeout(Duration::from_secs(4), worker.stop())
        .await
        .expect("stop must not wait for stdin lock")
        .expect("stop failed");
    assert!(write.await.is_err());
    assert!(matches!(
        items.recv().await,
        Some(WorkerStreamItem::Result(Err(_)))
    ));
    assert!(worker.inner.host.invocations.lock().await.is_empty());
    assert!(
        worker
            .invoke("test", serde_json::Value::Null, CancellationToken::new())
            .await
            .is_err(),
        "a retired worker cannot restart after clear/install"
    );
}

// A timed-out host-result write can leave a partial JSON frame in the pipe;
// the generation must be terminated instead of ignoring the failure.
#[cfg(unix)]
#[tokio::test]
async fn a_failed_host_result_write_terminates_the_generation() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let executable = root.path().join("non-reader.sh");
    std::fs::write(&executable, "#!/bin/sh\nexec /bin/sleep 60\n").unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(root.path().join("unused.ts"), "// unused\n").unwrap();
    let loader =
        super::super::super::definition::PluginDefinitionLoader::for_test(root.path()).unwrap();
    let entry = PluginEntry { directory:root.path().into(), entry:root.path().join("unused.ts"), manifest:serde_json::from_value(serde_json::json!({"apiVersion":1,"id":"com.nonreader","name":"Non reader","version":"1.0.0","entry":"unused.ts","icon":"unused.svg"})).unwrap(), definition:serde_json::from_value(serde_json::json!({"providers":[]})).unwrap(), icon:String::new() };
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let worker = PluginWorker::new(&entry, executable, loader, store);
    let mut items = worker
        .invoke_streaming(
            "test",
            serde_json::Value::Null,
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    let (stdin, generation) = {
        let process = worker.inner.process.lock().await;
        let current = process.as_ref().unwrap();
        (current.stdin.clone(), current.generation.clone())
    };
    let result = serde_json::json!({"body": "x".repeat(4 * 1024 * 1024)});
    report_host_result(
        &worker.inner,
        &generation,
        &stdin,
        "invocation:host:1",
        Ok(result),
    )
    .await;
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(5), items.recv())
            .await
            .unwrap(),
        Some(WorkerStreamItem::Result(Err(Error::Provider(message))))
            if message == "plugin worker input failed"
    ));
    assert!(worker.inner.host.invocations.lock().await.is_empty());
    assert!(
        worker.inner.process.lock().await.is_none(),
        "the poisoned process generation must be taken down"
    );
    let _ = worker.stop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn invalid_worker_frames_report_the_protocol_error() {
    let root = tempfile::tempdir().unwrap();
    let worker = fake_worker(
        root.path(),
        "com.invalid-frame",
        "#!/bin/sh\npython3 -c 'import struct,sys; header=sys.stdin.buffer.read(4); length=struct.unpack(\"<I\", header)[0]; sys.stdin.buffer.read(length); sys.stdout.buffer.write(struct.pack(\"<I\", 64*1024*1024+1)); sys.stdout.buffer.flush()'\n",
    )
    .await;
    let mut items = worker
        .invoke_streaming(
            "test",
            serde_json::Value::Null,
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    let terminal = tokio::time::timeout(Duration::from_secs(5), items.recv())
        .await
        .expect("worker must settle")
        .expect("worker must return a terminal result");
    assert!(
        matches!(terminal, WorkerStreamItem::Result(Err(Error::Provider(ref message)))
            if message.contains("output rejected") && message.contains("frame exceeds byte limit") && !message.contains("worker exited")),
        "the protocol cause must reach the caller: {terminal:?}"
    );
    let _ = worker.stop().await;
}
