use super::*;
use crate::cursor::destination::UPSTREAM_URL_HEADER;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

async fn runtime_at(directory: &std::path::Path, backend: SocketAddr) -> ProxyRuntime {
    let ca = super::super::ca::CaManager::at(directory.join("ca"));
    ca.initialize_local().unwrap();
    let mut runtime = ProxyRuntime::default();
    runtime
        .start(
            backend,
            ca.load().unwrap(),
            0,
            Arc::new(RwLock::new(TabMode::Direct)),
            RemoteSyncServer::at(directory.join("skills"), "isolated-token"),
        )
        .await
        .unwrap();
    runtime
}

async fn read_headers(stream: &mut TcpStream) -> Vec<u8> {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let mut bytes = Vec::new();
        while !bytes.ends_with(b"\r\n\r\n") {
            bytes.push(stream.read_u8().await.unwrap());
        }
        bytes
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn disable_joins_listener_and_cancels_partial_http_response() {
    let directory = tempfile::tempdir().unwrap();
    let backend = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut runtime = runtime_at(directory.path(), backend.local_addr().unwrap()).await;
    let port = runtime.port().unwrap();
    let root = runtime.task.as_ref().unwrap().abort_handle();
    let mut client = TcpStream::connect(SocketAddr::from(([127, 0, 0, 1], port)))
        .await
        .unwrap();
    client
        .write_all(
            b"GET http://api2.cursor.sh/isolated-shutdown HTTP/1.1\r\nHost: api2.cursor.sh\r\n\r\n",
        )
        .await
        .unwrap();
    let (mut upstream, _) = backend.accept().await.unwrap();
    read_headers(&mut upstream).await;
    upstream
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\n\r\none")
        .await
        .unwrap();
    assert!(read_headers(&mut client).await.starts_with(b"HTTP/1.1 200"));
    let mut first = [0; 3];
    client.read_exact(&mut first).await.unwrap();
    assert_eq!(&first, b"one");
    tokio::time::timeout(std::time::Duration::from_secs(5), runtime.stop())
        .await
        .unwrap();
    assert!(root.is_finished(), "stop detached the listener task");
    assert_closed(&mut client).await;
    assert!(TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], port)))
        .await
        .is_ok());
    assert!(runtime.task.is_none());
    assert!(runtime.url().is_none());
    runtime.stop().await;
}

async fn assert_closed(stream: &mut TcpStream) {
    let mut byte = [0];
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), stream.read(&mut byte))
        .await
        .expect("disabled connection still open");
    match result {
        Ok(0) => {}
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
            ) => {}
        other => panic!("disabled connection forwarded more data: {other:?}"),
    }
}

#[tokio::test]
async fn disable_cancels_established_connect_and_joins_before_returning() {
    let directory = tempfile::tempdir().unwrap();
    let backend = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = backend.local_addr().unwrap();
    let mut runtime = runtime_at(directory.path(), address).await;
    let port = runtime.port().unwrap();
    let root = runtime.task.as_ref().unwrap().abort_handle();
    let mut client = TcpStream::connect(SocketAddr::from(([127, 0, 0, 1], port)))
        .await
        .unwrap();
    client
        .write_all(format!("CONNECT {address} HTTP/1.1\r\nHost: {address}\r\n\r\n").as_bytes())
        .await
        .unwrap();
    assert!(read_headers(&mut client).await.starts_with(b"HTTP/1.1 200"));
    client.write_all(b"ping").await.unwrap();
    let (mut upstream, _) =
        tokio::time::timeout(std::time::Duration::from_secs(5), backend.accept())
            .await
            .unwrap()
            .unwrap();
    let mut ping = [0; 4];
    upstream.read_exact(&mut ping).await.unwrap();
    assert_eq!(&ping, b"ping");
    upstream.write_all(b"pong").await.unwrap();
    client.read_exact(&mut ping).await.unwrap();
    assert_eq!(&ping, b"pong");
    tokio::time::timeout(std::time::Duration::from_secs(5), runtime.stop())
        .await
        .unwrap();
    assert!(root.is_finished());
    // Neither peer closes itself: disable must close both tunnel ends.
    assert_closed(&mut client).await;
    assert_closed(&mut upstream).await;
    let _ = client.write_all(b"after-disable").await;
    assert_closed(&mut upstream).await;
    assert!(TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], port)))
        .await
        .is_ok());
    assert!(runtime.task.is_none());
    assert!(runtime.port().is_none());
    assert!(runtime.url().is_none());
    assert!(runtime.remote_sync().is_none());
    runtime.stop().await;
}

#[tokio::test]
async fn disable_cancels_connect_waiting_for_initial_bytes() {
    let directory = tempfile::tempdir().unwrap();
    let backend = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = backend.local_addr().unwrap();
    let mut runtime = runtime_at(directory.path(), address).await;
    let mut client = TcpStream::connect(("127.0.0.1", runtime.port().unwrap()))
        .await
        .unwrap();
    client
        .write_all(format!("CONNECT {address} HTTP/1.1\r\nHost: {address}\r\n\r\n").as_bytes())
        .await
        .unwrap();
    assert!(read_headers(&mut client).await.starts_with(b"HTTP/1.1 200"));
    tokio::time::timeout(std::time::Duration::from_secs(5), runtime.stop())
        .await
        .unwrap();
    assert_closed(&mut client).await;
    runtime.stop().await;
}

#[tokio::test]
async fn http_and_mitm_forward_before_disable_and_active_tls_body_is_cancelled() {
    let directory = tempfile::tempdir().unwrap();
    let backend = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut runtime = runtime_at(directory.path(), backend.local_addr().unwrap()).await;
    let certificate =
        reqwest::Certificate::from_pem(&std::fs::read(directory.path().join("ca/ca.crt")).unwrap())
            .unwrap();
    // Trust only this temporary root for this client. Never disable certificate
    // validation, install a system root, or change the system's proxy settings.
    let client = reqwest::Client::builder()
        .no_proxy()
        .proxy(reqwest::Proxy::all(runtime.url().unwrap()).unwrap())
        .add_root_certificate(certificate)
        .http1_only()
        .timeout(std::time::Duration::from_secs(3))
        .build()
        .unwrap();
    for scheme in ["http", "https"] {
        let url = format!("{scheme}://api2.cursor.sh/replay-complete");
        let request = client.get(&url).send();
        let server = async {
            let (mut upstream, _) = backend.accept().await.unwrap();
            let headers = String::from_utf8(read_headers(&mut upstream).await).unwrap();
            assert!(headers.starts_with("GET /replay-complete HTTP/1.1\r\n"));
            let upstream_url = headers
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case(UPSTREAM_URL_HEADER)
                        .then(|| value.trim())
                })
                .expect("local relay must retain the upstream URL");
            assert_eq!(
                reqwest::Url::parse(upstream_url).unwrap(),
                reqwest::Url::parse(&url).unwrap()
            );
            upstream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\npong")
                .await
                .unwrap();
        };
        let (response, ()) = tokio::join!(request, server);
        let response = response.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.bytes().await.unwrap().as_ref(), b"pong");
    }
    let request = client.get("https://api2.cursor.sh/replay-active").send();
    let server = async {
        let (mut upstream, _) = backend.accept().await.unwrap();
        let headers = read_headers(&mut upstream).await;
        assert!(headers.starts_with(b"GET /replay-active HTTP/1.1\r\n"));
        upstream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\n\r\none")
            .await
            .unwrap();
        upstream
    };
    let (response, _upstream) = tokio::join!(request, server);
    let mut response = response.unwrap();
    assert_eq!(response.chunk().await.unwrap().unwrap().as_ref(), b"one");
    tokio::time::timeout(std::time::Duration::from_secs(5), runtime.stop())
        .await
        .unwrap();
    assert!(
        response.chunk().await.is_err(),
        "disabled MITM tunnel kept forwarding its body"
    );
    assert!(runtime.task.is_none());
    runtime.stop().await;
}

#[tokio::test]
async fn websocket_upgrade_forwards_and_shutdown_cancels_both_forwarders() {
    use futures_util::{SinkExt, StreamExt};
    use hudsucker::tokio_tungstenite::{
        accept_async,
        tungstenite::{protocol::Role, Message},
        WebSocketStream,
    };

    let directory = tempfile::tempdir().unwrap();
    let backend = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = backend.local_addr().unwrap();
    let mut runtime = runtime_at(directory.path(), address).await;
    let mut tcp = TcpStream::connect(("127.0.0.1", runtime.port().unwrap()))
        .await
        .unwrap();
    tcp.write_all(format!("GET http://{address}/ws HTTP/1.1\r\nHost: {address}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n").as_bytes()).await.unwrap();
    let (headers, mut upstream) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(read_headers(&mut tcp), async {
            let (tcp, _) = backend.accept().await.unwrap();
            accept_async(tcp).await.unwrap()
        })
    })
    .await
    .unwrap();
    assert!(headers.starts_with(b"HTTP/1.1 101"));
    let mut client = WebSocketStream::from_raw_socket(tcp, Role::Client, None).await;
    client.send(Message::Text("ping".into())).await.unwrap();
    let received = tokio::time::timeout(std::time::Duration::from_secs(5), upstream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(received, Message::Text("ping".into()));
    upstream.send(Message::Text("pong".into())).await.unwrap();
    let received = tokio::time::timeout(std::time::Duration::from_secs(5), client.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(received, Message::Text("pong".into()));
    tokio::time::timeout(std::time::Duration::from_secs(5), runtime.stop())
        .await
        .unwrap();
    let received = tokio::time::timeout(std::time::Duration::from_secs(5), client.next())
        .await
        .unwrap();
    assert!(received.is_none() || received.unwrap().is_err());
    let received = tokio::time::timeout(std::time::Duration::from_secs(5), upstream.next())
        .await
        .unwrap();
    assert!(received.is_none() || received.unwrap().is_err());
    runtime.stop().await;
}

#[tokio::test]
async fn proxy_listener_fails_when_configured_port_is_busy() {
    let occupied = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let requested_port = occupied.local_addr().unwrap().port();
    let error = bind_proxy_listener(requested_port).await.unwrap_err();
    let message = error.to_string();
    assert!(message.contains(&requested_port.to_string()), "{message}");
    assert!(message.contains("/settings/ports"), "{message}");
    assert!(message.contains("proxy_port"), "{message}");
    assert!(message.contains("does not fall back"), "{message}");
}

#[tokio::test]
async fn proxy_listener_port_zero_uses_os_assignment() {
    let listener = bind_proxy_listener(0).await.unwrap();
    assert_ne!(listener.local_addr().unwrap().port(), 0);
}

#[tokio::test]
async fn relay_preserves_tunnels_hosts_tab_modes_and_skill_ownership() {
    let directory = tempfile::tempdir().unwrap();
    let skills = RemoteSyncServer::at(directory.path().to_path_buf(), "test-token");
    let skill_url = skills.unix_url(12345);
    let relay = CursorRelay {
        shutdown: CancellationToken::new(),
        backend: "127.0.0.1:12346".parse().unwrap(),
        tab_mode: Arc::new(RwLock::new(TabMode::Direct)),
        remote_sync: skills,
    };
    for mode in [TabMode::Custom, TabMode::Direct] {
        *relay.tab_mode.write() = mode;
        for (method, url, routed) in [
            (Method::CONNECT, "api2.cursor.sh:443", false),
            (Method::CONNECT, "example.com:443", false),
            (Method::GET, "https://API2.CURSOR.SH./unknown?x=1", true),
            (Method::POST, "https://api2.cursor.sh/unknown?x=1", true),
            (
                Method::GET,
                "https://example.com/agent.v1.AgentService/RunSSE",
                false,
            ),
            (
                Method::POST,
                "https://api2.cursor.sh/aiserver.v1.AiService/StreamCpp",
                mode != TabMode::Direct,
            ),
        ] {
            let request = Request::builder()
                .method(method.clone())
                .uri(url)
                .header("x-test", "preserved")
                .body(Body::from("payload"))
                .unwrap();
            let RequestOrResponse::Request(request) = relay.route_request(request) else {
                panic!("ordinary requests must remain requests");
            };
            assert_eq!(request.method(), method);
            assert_eq!(request.headers()["x-test"], "preserved");
            if routed {
                assert_eq!(
                    request.uri().authority().unwrap().as_str(),
                    "127.0.0.1:12346"
                );
                assert_eq!(request.headers()[UPSTREAM_URL_HEADER], url);
                assert_eq!(
                    request.uri().path_and_query(),
                    url.parse::<Uri>().unwrap().path_and_query()
                );
            } else {
                assert_eq!(request.uri(), &url.parse::<Uri>().unwrap());
                assert!(
                    !request.headers().contains_key(UPSTREAM_URL_HEADER),
                    "{url}"
                );
            }
            if method == Method::CONNECT {
                assert_eq!(
                    is_cursor_host(request.uri().authority().unwrap().host()),
                    url.starts_with("api2")
                );
            }
        }
        for url in [
            skill_url.clone(),
            skill_url.replace("127.0.0.1:12345", "api2.cursor.sh"),
        ] {
            let request = Request::builder().uri(url).body(Body::empty()).unwrap();
            let RequestOrResponse::Response(response) = relay.route_request(request) else {
                panic!("skill paths must retain their local owner");
            };
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.headers()["cache-control"], "no-store");
        }
    }
}

#[test]
fn relay_preserves_websocket_upgrade_requests() {
    let directory = tempfile::tempdir().unwrap();
    let relay = CursorRelay {
        shutdown: CancellationToken::new(),
        backend: "127.0.0.1:12346".parse().unwrap(),
        tab_mode: Arc::new(RwLock::new(TabMode::Direct)),
        remote_sync: RemoteSyncServer::at(directory.path().to_path_buf(), "test-token"),
    };
    let url = "https://api2.cursor.sh/ws-reachability-probe";
    let request = Request::builder()
        .uri(url)
        .header("connection", "keep-alive, Upgrade")
        .header("upgrade", "websocket")
        .body(Body::empty())
        .unwrap();
    let RequestOrResponse::Request(request) = relay.route_request(request) else {
        panic!("upgrades must remain upstream requests");
    };
    assert_eq!(request.uri(), &url.parse::<Uri>().unwrap());
    assert_eq!(request.headers()["upgrade"], "websocket");
    assert!(!request.headers().contains_key(UPSTREAM_URL_HEADER));
}

#[test]
fn tab_routing_policy_is_explicit() {
    assert!(should_route_locally("/unrelated", TabMode::Direct));
    assert!(should_route_locally(
        "/aiserver.v1.AiService/StreamCpp",
        TabMode::Custom
    ));
    assert!(!should_route_locally(
        "/aiserver.v1.AiService/StreamCpp",
        TabMode::Direct
    ));
}

#[test]
fn cursor_cli_requests_use_the_backend_in_direct_tab_mode() {
    for path in [
        "/agent.v1.AgentService/RunPoll",
        "/aiserver.v1.ServerConfigService/GetServerConfig",
        "/agent.v1.AgentService/GetDefaultModelForCli",
        "/aiserver.v1.AiService/GetDefaultModelForCli",
        "/aiserver.v1.AiService/GetDefaultModel",
        "/aiserver.v1.AiService/GetDefaultModelNudgeData",
        "/aiserver.v1.AiService/AvailableDocs",
        "/aiserver.v1.DashboardService/GetEffectiveUserPlugins",
        "/aiserver.v1.DashboardService/GetUserPrivacyMode",
        "/aiserver.v1.DashboardService/GetTeamReposOrEmptyIfNotInTeam",
        "/aiserver.v1.DashboardService/GetTeamAdminSettingsOrEmptyIfNotInTeam",
        "/aiserver.v1.AuthService/GetUserMeta",
        "/agent.v1.AgentService/UpdateConversationMetadata",
        "/auth/full_stripe_profile",
        "/auth/stripe_profile",
    ] {
        assert!(
            should_route_locally(path, TabMode::Direct),
            "{path} must use the backend"
        );
    }
}
