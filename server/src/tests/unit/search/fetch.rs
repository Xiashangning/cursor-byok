use super::*;

fn response(content_type: &str, body: impl Into<reqwest::Body>) -> Response {
    axum::http::Response::builder()
        .header(CONTENT_TYPE, content_type)
        .body(body.into())
        .unwrap()
        .into()
}

#[tokio::test]
async fn http_404_is_a_returned_failure_not_a_timeout() {
    let not_found: Response = axum::http::Response::builder()
        .status(axum::http::StatusCode::NOT_FOUND)
        .header(CONTENT_TYPE, "text/plain")
        .body(reqwest::Body::from("missing"))
        .unwrap()
        .into();
    let error = WebFetch::built_in().follow(not_found).await.unwrap_err();
    assert_eq!(error.to_string(), "HTTP 404 Not Found");
    assert!(!error.timed_out());
}

#[test]
fn configured_proxy_is_explicitly_rejected_instead_of_silently_bypassed() {
    assert!(require_direct_proxy_policy(false).is_ok());
    let error = require_direct_proxy_policy(true).unwrap_err().to_string();
    assert!(error.contains("configured proxy"));
    assert!(error.contains("request was not sent"));
    assert!(error.contains("not retried directly"));
}

#[test]
fn fetch_error_display_does_not_duplicate_the_client_prefix() {
    assert_eq!(
        failure("network unavailable").to_string(),
        "network unavailable"
    );
}

async fn pinned_http_response(redirect: Option<String>) -> (Response, String) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let url = Url::parse(&format!("http://pinned.invalid:{}/safe", address.port())).unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
            .await
            .unwrap()
            .unwrap();
        let mut bytes = [0; 4096];
        let mut request = Vec::new();
        while !request.windows(4).any(|part| part == b"\r\n\r\n") {
            let length = tokio::time::timeout(Duration::from_secs(5), socket.read(&mut bytes))
                .await
                .unwrap()
                .unwrap();
            assert!(length > 0, "request closed before complete headers");
            request.extend_from_slice(&bytes[..length]);
            assert!(request.len() < 16 * 1024);
        }
        let response = match redirect {
            Some(url) => format!("HTTP/1.1 302 Found\r\nLocation: {url}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
            None => "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 15\r\nConnection: close\r\n\r\ncomplete result".into(),
        };
        socket.write_all(response.as_bytes()).await.unwrap();
        String::from_utf8_lossy(&request).into_owned()
    });
    // Use a real explicitly configured proxy to exercise the connector policy,
    // without mutating process-global environment during parallel tests.
    let proxy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    proxy.set_nonblocking(true).unwrap();
    let builder = reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(format!("http://{}", proxy.local_addr().unwrap())).unwrap());
    // Test-only address injection is below public DNS validation: pinned.invalid
    // cannot resolve on the network. It verifies real reqwest address pinning.
    let client = pinned_client(builder, &url, &[address]).unwrap();
    let response = client.get(url).timeout(Duration::from_secs(5)).send().await;
    if response.is_err() {
        server.abort();
        let _ = server.await;
        panic!("pinned direct request failed: {response:?}");
    }
    let request = server.await.unwrap();
    assert_eq!(
        proxy.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock,
        "request reached an unchecked proxy"
    );
    (response.unwrap(), request)
}

#[tokio::test]
async fn actual_http_request_uses_pinned_address_and_preserves_origin_host() {
    let (response, request) = pinned_http_response(None).await;
    assert!(request.starts_with("GET /safe HTTP/1.1"));
    assert!(request
        .to_ascii_lowercase()
        .contains("host: pinned.invalid:"));
    let fetched = WebFetch::built_in().follow(response).await.unwrap();
    assert_eq!(fetched.markdown, "complete result");
    assert!(fetched.url.starts_with("http://pinned.invalid:"));
}

#[tokio::test]
async fn real_http_redirect_cannot_reach_a_private_ipv4_or_ipv6_target() {
    let target = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    target.set_nonblocking(true).unwrap();
    for url in [
        format!("http://{}/private", target.local_addr().unwrap()),
        "http://[::1]:9/private".into(),
    ] {
        let (response, _) = pinned_http_response(Some(url)).await;
        let error = WebFetch::built_in().follow(response).await.unwrap_err();
        assert!(error.to_string().contains("non-public address"), "{error}");
        assert_eq!(
            target.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
}

#[tokio::test]
async fn html_and_json_are_extracted_offline() {
    let html = "<html><head><title>Offline article</title></head><body><article><h1>Offline article</h1><p>This article contains an independent, complete explanation of a deterministic local test. It has enough prose to be extracted as readable content, without requiring an external website.</p></article></body></html>";
    let fetched = page(response("text/html; charset=utf-8", html))
        .await
        .unwrap();
    assert!(
        fetched.markdown.starts_with("# Offline article"),
        "{}",
        fetched.markdown
    );
    assert!(fetched
        .markdown
        .contains("independent, complete explanation"));
    assert!(!fetched.markdown.contains("<article>"));
    assert_eq!(
        page(response("application/json", "{\"ok\":true}"))
            .await
            .unwrap()
            .markdown,
        "```json\n{\"ok\":true}\n```"
    );
}

#[tokio::test]
async fn response_size_limit_checks_headers_and_streamed_bytes() {
    let declared: Response = axum::http::Response::builder()
        .header(CONTENT_TYPE, "text/plain")
        .header(CONTENT_LENGTH, 5_242_881)
        .body(reqwest::Body::from("short body"))
        .unwrap()
        .into();
    assert!(page(declared)
        .await
        .unwrap_err()
        .to_string()
        .contains("exceeds 5 MiB"));
    assert!(page(response("text/plain", vec![b'x'; 5_242_881]))
        .await
        .unwrap_err()
        .to_string()
        .contains("exceeds 5 MiB"));
    assert_eq!(
        page(response("text/plain", vec![b'x'; 5_242_880]))
            .await
            .unwrap()
            .markdown
            .len(),
        5_242_880
    );
}

#[test]
fn charset_and_url_credentials_are_validated() {
    assert_eq!(
        decode(
            &[0x63, 0x61, 0x66, 0xe9],
            "text/plain; charset=windows-1252"
        )
        .unwrap(),
        "café"
    );
    assert!(decode(&[0xff], "text/plain; charset=utf-8").is_err());
    assert!(decode(b"ok", "text/plain; charset=not-a-charset").is_err());
    assert!(parse_url("https://user:secret@example.com/page").is_err());
    assert!(parse_url("file:///private/file").is_err());
}

#[test]
fn public_address_policy_rejects_ipv4_ipv6_private_and_transition_ranges() {
    for value in [
        "0.0.0.0",
        "10.1.2.3",
        "100.64.0.1",
        "127.0.0.1",
        "169.254.169.254",
        "172.16.0.1",
        "192.168.0.1",
        "198.18.0.0",
        "198.18.0.1",
        "198.19.255.255",
        "224.0.0.1",
        "::1",
        "fc00::1",
        "fe80::1",
        "::ffff:127.0.0.1",
        "2001:db8::1",
        "2002:7f00:1::",
        "2001::1",
        "3fff::1",
    ] {
        assert!(!is_public_address(value.parse().unwrap()), "{value}");
    }
    assert!(!is_public_address("198.18.0.1".parse().unwrap()));
    for value in ["1.1.1.1", "8.8.8.8", "198.20.0.0", "2606:4700:4700::1111"] {
        assert!(is_public_address(value.parse().unwrap()), "{value}");
    }
}

#[tokio::test]
async fn non_public_literal_addresses_are_rejected_before_http_request() {
    for url in ["http://127.0.0.1:9/private", "http://198.18.0.1:9/private"] {
        let error = WebFetch::built_in().fetch(url).await.unwrap_err();
        assert!(error.to_string().contains("non-public address"), "{error}");
    }
}

#[tokio::test]
async fn benchmark_range_redirect_target_is_rejected_before_http_request() {
    let (response, _) = pinned_http_response(Some("http://198.18.0.1:9/private".into())).await;
    let error = WebFetch::built_in().follow(response).await.unwrap_err();
    assert!(error.to_string().contains("non-public address"), "{error}");
}

#[tokio::test]
async fn cache_urls_are_not_special_cased_without_a_cache_reader() {
    // WebFetch no longer reads the server web cache; a cache-shaped URL keeps
    // the normal public-address and credential policy.
    for url in [
        "http://127.0.0.1:4312/web-cache/550e8400-e29b-41d4-a716-446655440000.txt",
        "http://127.0.0.1:4312/web-cache/550e8400e29b41d4a716446655440000.txt",
        "http://127.0.0.1:4312/web-cache/../web-cache/secret.txt",
    ] {
        let error = WebFetch::built_in().fetch(url).await.unwrap_err();
        assert!(
            error.to_string().contains("non-public address"),
            "{url}: {error}"
        );
    }
    let credentialed =
        "http://user:pass@127.0.0.1:4312/web-cache/550e8400-e29b-41d4-a716-446655440000.txt";
    let error = WebFetch::built_in()
        .fetch(credentialed)
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("URL credentials are not allowed"), "{error}");
}

#[test]
fn only_timeouts_are_execution_failures_for_the_tool_result_flag() {
    assert!(!failure("HTTP 404").timed_out());
    assert!(timeout_failure("request timed out").timed_out());
}
