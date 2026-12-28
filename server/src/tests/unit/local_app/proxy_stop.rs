use super::*;

/// Drives the real constructor so the test proves `start_with_listener` wires
/// the running relay to the runtime's own shutdown token. A hand-built
/// `ProxyRuntime { shutdown }` only proves that `stop()` cancels *a* token.
#[tokio::test]
async fn stop_cancels_the_token_that_start_with_listener_gave_the_running_relay() {
    let root = tempfile::tempdir().unwrap();
    let ca = super::super::ca::CaManager::at(root.path().join("ca"));
    ca.initialize_local().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut runtime = ProxyRuntime::default();
    runtime
        .start_with_listener(
            "127.0.0.1:1".parse().unwrap(),
            ca.load().unwrap(),
            listener,
            Arc::new(RwLock::new(TabMode::Direct)),
            RemoteSyncServer::at(root.path().join("skills"), "test-token"),
        )
        .await
        .unwrap();
    assert!(runtime.running());
    assert_eq!(runtime.port(), Some(port));
    // `stop()` consumes the field, so keep the token the relay was handed.
    let shutdown = runtime.shutdown.as_ref().unwrap().clone();
    assert!(!shutdown.is_cancelled());

    runtime.stop().await;

    assert!(
        shutdown.is_cancelled(),
        "stop must cancel the token the relay checks"
    );
    assert!(!runtime.running());
    assert_eq!(runtime.port(), None);
    let refused = tokio::net::TcpStream::connect(("127.0.0.1", port)).await;
    assert!(
        refused.is_err(),
        "the proxy listener must be closed after stop"
    );
}

/// The relay half of the same shutdown contract: once its token is cancelled,
/// no request may reach the backend, the skill sync server, or the upstream.
#[tokio::test]
async fn cancelled_relay_rejects_further_requests_on_its_existing_relay() {
    let root = tempfile::tempdir().unwrap();
    let shutdown = CancellationToken::new();
    shutdown.cancel();
    let relay = CursorRelay {
        backend: "127.0.0.1:1".parse().unwrap(),
        tab_mode: Arc::new(RwLock::new(TabMode::Direct)),
        remote_sync: RemoteSyncServer::at(root.path().to_path_buf(), "test-token"),
        shutdown,
    };
    for url in [
        "https://api2.cursor.sh/unknown",
        "http://127.0.0.1:1/skills/test",
        "https://example.com/",
    ] {
        let request = Request::get(url).body(Body::empty()).unwrap();
        let RequestOrResponse::Response(response) = relay.route_request(request) else {
            panic!("disabled relay must not dispatch to backend or upstream");
        };
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response.headers()["connection"], "close");
    }
}
