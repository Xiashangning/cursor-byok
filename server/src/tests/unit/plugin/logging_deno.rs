use super::*;

/// A refresh request that runs before the model request must not claim the
/// recorder, and the persisted model body/headers must be free of every
/// credential shape, not only `Authorization`.
#[tokio::test]
#[ignore = "requires deno"]
async fn refresh_credentials_never_replace_the_model_request_record() {
    let source = tempfile::tempdir().unwrap();
    let entry_path = source.path().join("main.ts");
    std::fs::write(
        &entry_path,
        include_str!("../../fixtures/plugin/credential_flow.ts"),
    )
    .unwrap();
    let loader =
        super::super::super::definition::PluginDefinitionLoader::for_test(source.path()).unwrap();
    let definition = loader
        .load(std::path::Path::new("deno"), source.path(), &entry_path)
        .await
        .unwrap();
    let entry = PluginEntry {
        directory: source.path().to_owned(),
        entry: entry_path,
        manifest: serde_json::from_value(serde_json::json!({
            "apiVersion": 1, "id": "com.credentials", "name": "Credentials",
            "version": "1.0.0", "icon": "unused.svg", "entry": "main.ts",
            "permissions": {"network": ["127.0.0.1"]}
        }))
        .unwrap(),
        definition,
        icon: String::new(),
    };
    let (_directory, store, recorder) = recorder(true, "credential-flow").await;
    let worker = PluginWorker::new(&entry, PathBuf::from("deno"), loader, store.clone());
    let mut items = worker
        .invoke_streaming(
            "provider.invoke",
            serde_json::json!({
                "providerId": "test",
                "model": {"id": "test-model", "displayName": "Test"},
                "resource": {"id": "resource", "type": "account", "key": "account",
                             "privateData": {}, "state": {"status": "ready"}},
                "request": {},
                "requestOverrides": {
                    "headers": {"x-client-request-id": "user-override"},
                    "extraParams": {"temperature": 0.2, "metadata": {"custom": "merged"}}
                }
            }),
            CancellationToken::new(),
            Some(recorder.clone()),
        )
        .await
        .unwrap();
    let mut done = 0;
    while let Some(item) = tokio::time::timeout(Duration::from_secs(15), items.recv())
        .await
        .expect("the fixture must finish")
    {
        match item {
            WorkerStreamItem::Event(event) => {
                if event.get("type").and_then(serde_json::Value::as_str) == Some("done") {
                    done += 1;
                }
            }
            WorkerStreamItem::Result(result) => {
                assert_eq!(result.unwrap()["status"], "completed");
                break;
            }
        }
    }
    assert_eq!(done, 1);
    recorder.completed(FinishReason::Stop).await.unwrap();

    let request = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(request) = store.llm_call_request("credential-flow").await.unwrap() {
                break request;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the model request must be recorded");

    for name in [
        "authorization",
        "cookie",
        "x-api-key",
        "x-goog-api-key",
        "x-auth-token",
        "x-arbitrary-credential",
    ] {
        assert!(
            request.headers.get(name).is_none(),
            "credential header {name} must not be persisted"
        );
    }
    assert_eq!(
        request.headers,
        serde_json::json!({
            "content-type": "application/json",
            "x-client-request-id": "user-override"
        })
    );
    assert_eq!(request.body["model"], "test-model");
    assert_eq!(request.body["stream"], true);
    assert_eq!(request.body["temperature"], 0.2);
    // Extra params patch the recorded model body instead of replacing it.
    assert_eq!(
        request.body["metadata"],
        serde_json::json!({"generated": true, "custom": "merged"})
    );
    // `auth` is a credential container: the shared rule replaces the whole
    // object, so no nested token field survives in the persisted record.
    assert_eq!(request.body["auth"], "[REDACTED]");
    assert!(
        request.body.get("refresh_token").is_none(),
        "the refresh body must never replace the model request"
    );
    let persisted = serde_json::to_string(&request).unwrap();
    for secret in [
        "access-secret",
        "session-secret",
        "api-key-secret",
        "google-secret",
        "auth-header-secret",
        "arbitrary-secret",
        "refresh-body-secret",
        "access-body-secret",
        "nested-access-secret",
        "nested-refresh-secret",
    ] {
        assert!(!persisted.contains(secret), "leaked {secret}");
    }
    assert_eq!(
        store
            .llm_call("credential-flow")
            .await
            .unwrap()
            .unwrap()
            .status,
        "completed"
    );
    let _ = worker.stop().await;
}
