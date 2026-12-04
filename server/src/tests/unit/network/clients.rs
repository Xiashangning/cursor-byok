use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::*;
use crate::store::ProxyMode;

fn custom_settings(address: String) -> ProxySettingsSecret {
    ProxySettingsSecret {
        mode: ProxyMode::Custom,
        address,
        auth_enabled: false,
        username: String::new(),
        password: String::new(),
    }
}

#[test]
fn rejects_only_own_loopback_proxy_port() {
    for address in [
        "http://localhost:15721",
        "http://localhost.:15721",
        "http://127.0.0.2:15721",
        "http://[::1]:15721",
    ] {
        assert!(reject_self_proxy(address, 15721).is_err(), "{address}");
    }
    assert!(reject_self_proxy("http://127.0.0.1:7890", 15721).is_ok());
    assert!(reject_self_proxy("http://192.168.1.2:15721", 15721).is_ok());
    assert!(reject_self_proxy("http://127.0.0.1:15721", 0).is_ok());
}

#[tokio::test]
async fn custom_proxy_bypasses_loopback_destinations() {
    let proxy_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_address = proxy_listener.local_addr().unwrap();
    let target_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target_address = target_listener.local_addr().unwrap();
    let target = tokio::spawn(async move {
        let (mut socket, _) = target_listener.accept().await.unwrap();
        let mut request = [0_u8; 1024];
        let _ = socket.read(&mut request).await.unwrap();
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
            .await
            .unwrap();
    });
    let settings = custom_settings(format!("http://{proxy_address}"));
    let client = reqwest::Client::builder()
        .proxy(custom_proxy(&settings).unwrap())
        .build()
        .unwrap();

    let body = client
        .get(format!("http://{target_address}"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    assert_eq!(body, "ok");
    target.await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(50), proxy_listener.accept())
            .await
            .is_err(),
        "loopback destination unexpectedly reached the configured proxy"
    );
}

#[tokio::test]
async fn provider_client_does_not_forward_authentication_across_redirects() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let client = NetworkClients::new(store)
        .provider_client(Duration::from_secs(5))
        .await
        .unwrap();

    for status in [
        reqwest::StatusCode::TEMPORARY_REDIRECT,
        reqwest::StatusCode::PERMANENT_REDIRECT,
    ] {
        let origin_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin_address = origin_listener.local_addr().unwrap();
        let target_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_port = target_listener.local_addr().unwrap().port();

        let origin = tokio::spawn(async move {
            let (mut socket, _) = origin_listener.accept().await.unwrap();
            let mut request = [0_u8; 1024];
            let _ = socket.read(&mut request).await.unwrap();
            let response = format!(
                "HTTP/1.1 {status}\r\nLocation: http://localhost:{target_port}/redirected\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        });
        let mut redirected = tokio::spawn(async move {
            let (mut socket, _) = target_listener.accept().await.unwrap();
            let mut request = [0_u8; 1024];
            let _ = socket.read(&mut request).await.unwrap();
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
        });

        let response = client
            .post(format!("http://{origin_address}"))
            .header("x-api-key", "anthropic-secret")
            .header("authorization", "Bearer openai-secret")
            .header("x-goog-api-key", "google-secret")
            .header("x-provider-auth", "custom-secret")
            .body("provider-request-body")
            .send()
            .await
            .unwrap();
        origin.await.unwrap();
        let redirected_request =
            tokio::time::timeout(Duration::from_millis(100), &mut redirected).await;
        redirected.abort();

        assert_eq!(response.status(), status);
        assert!(
            redirected_request.is_err(),
            "redirect target received provider authentication headers and request body"
        );
    }
}
