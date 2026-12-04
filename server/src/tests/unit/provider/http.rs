use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn server(response: &'static [u8]) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0_u8; 1024];
        let _ = socket.read(&mut request).await;
        socket.write_all(response).await.unwrap();
    });
    format!("http://{address}")
}

#[tokio::test]
async fn non_success_status_is_one_failed_attempt() {
    let url = server(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 4\r\n\r\ndown").await;
    let client = reqwest::Client::new();
    let error = send_once("test", || client.get(&url), &CancellationToken::new(), None)
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        Error::ProviderStatus { status, message }
            if status == reqwest::StatusCode::SERVICE_UNAVAILABLE
                && message.contains("503")
                && message.contains("down")
    ));
}

#[tokio::test]
async fn response_body_transport_failure_is_one_failed_attempt() {
    let url =
        server(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 100\r\n\r\nshort").await;
    let client = reqwest::Client::new();
    let error = send_once("test", || client.get(&url), &CancellationToken::new(), None)
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        Error::ProviderStatus { status, message }
            if status == reqwest::StatusCode::INTERNAL_SERVER_ERROR
                && message.contains("500")
                && message.contains("failed to read error response body")
    ));
}

#[tokio::test]
async fn auth_and_rate_limit_statuses_survive_response_body_transport_failure() {
    let cases: [(&[u8], reqwest::StatusCode); 2] = [
        (
            b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 100\r\n\r\nshort",
            reqwest::StatusCode::UNAUTHORIZED,
        ),
        (
            b"HTTP/1.1 429 Too Many Requests\r\nContent-Length: 100\r\n\r\nshort",
            reqwest::StatusCode::TOO_MANY_REQUESTS,
        ),
    ];
    for (response, expected) in cases {
        let url = server(response).await;
        let client = reqwest::Client::new();
        let error = send_once("test", || client.get(&url), &CancellationToken::new(), None)
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            Error::ProviderStatus { status, message }
                if status == expected
                    && message.contains("failed to read error response body")
        ));
    }
}

#[tokio::test]
async fn request_transport_failure_is_one_failed_attempt() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let url = format!("http://{address}");
    let client = reqwest::Client::new();
    let error = send_once("test", || client.get(&url), &CancellationToken::new(), None)
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Http(_)));
}
