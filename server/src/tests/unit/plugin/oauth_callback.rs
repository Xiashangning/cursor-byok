use super::*;

#[tokio::test]
async fn invalid_callback_paths_return_configuration_errors_without_panicking() {
    for path in [
        "callback",
        "/{bad",
        "/{capture}",
        "/wild/*rest",
        "/:capture",
        "/ok?query=1",
        "//host/callback",
    ] {
        assert!(
            bind(
                None,
                path,
                "state".into(),
                false,
                "Test".into(),
                String::new(),
                serde_json::Value::Null
            )
            .await
            .is_err(),
            "accepted {path}"
        );
    }
}

/// Probe one literal path over a raw loopback request. A URL client would
/// normalize `//`, `.` and `..` segments before sending, hiding whether the
/// router actually serves the literal route that was registered.
async fn request_literal_path(callback: &CallbackHandle, path: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let authority = callback
        .redirect_uri
        .strip_prefix("http://")
        .and_then(|rest| rest.split('/').next())
        .expect("loopback redirect uri");
    let mut stream = tokio::net::TcpStream::connect(authority).await.unwrap();
    stream
        .write_all(
            format!(
                "GET {path}?state=wrong HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    response
}

#[tokio::test]
async fn literal_callback_paths_are_served_by_the_router() {
    for path in [
        "/",
        "/oauth-callback",
        "/foo//bar",
        "/foo/./bar",
        "/foo/../bar",
        "/foo/bar/",
    ] {
        let callback = bind(
            None,
            path,
            "state".into(),
            false,
            "Test".into(),
            String::new(),
            serde_json::Value::Null,
        )
        .await
        .unwrap_or_else(|error| panic!("literal path {path} was rejected: {error}"));
        let response = request_literal_path(&callback, path).await;
        assert!(
            response.starts_with("HTTP/1.1 200"),
            "literal path {path} is not served: {response}"
        );
        assert!(
            response.contains("Authorization state did not match"),
            "literal path {path} did not reach the callback handler: {response}"
        );
    }
}

#[tokio::test]
async fn callback_delivers_vendor_parameters_at_the_authorized_loopback_path() {
    let mut callback = bind(
        None,
        "/oauth-callback",
        "expected".into(),
        true,
        "Plugin".into(),
        String::new(),
        serde_json::json!("Account"),
    )
    .await
    .unwrap();
    let client = reqwest::Client::new();
    let redirect_uri = callback.redirect_uri.clone();
    let origin = redirect_uri.split("/oauth-callback").next().unwrap();
    let rejected = client
        .get(format!("{origin}/oauth-callback/nested?data=must-not-leak"))
        .send()
        .await
        .unwrap();
    assert_eq!(rejected.status(), reqwest::StatusCode::NOT_FOUND);
    assert!(!rejected.text().await.unwrap().contains("must-not-leak"));
    let browser = tokio::spawn(async move {
        client
            .get(format!(
                "{redirect_uri}?loginTraceID=vendor-owned&data=fake-refresh&userJwt=%7B%22Token%22%3A%22fake-token%22%7D&userInfo=%7B%22UserID%22%3A%22user-1%22%7D"
            ))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap()
    });
    let request = (&mut callback.receiver).await.unwrap();
    let result = request.result.unwrap();
    assert_eq!(result.code, None);
    assert_eq!(result.parameters["data"].as_str(), Some("fake-refresh"));
    let jwt: serde_json::Value =
        serde_json::from_str(result.parameters["userJwt"].as_str().unwrap()).unwrap();
    let info: serde_json::Value =
        serde_json::from_str(result.parameters["userInfo"].as_str().unwrap()).unwrap();
    assert_eq!(jwt["Token"], "fake-token");
    assert_eq!(info["UserID"], "user-1");
    request
        .response
        .send(CallbackOutcome {
            success: true,
            message: None,
        })
        .unwrap();
    assert!(browser.await.unwrap().contains("Resource added"));
}

#[test]
fn escapes_plugin_content_in_callback_page() {
    let state = CallbackState {
        expected_state: "state".into(),
        vendor_parameters: false,
        plugin_name: "<plugin>".into(),
        plugin_icon: "data:image/svg+xml;base64,abc".into(),
        resource_name: serde_json::json!({"en-US": "Accounts & keys"}),
        sender: Arc::new(Mutex::new(None)),
        shutdown: CancellationToken::new(),
    };
    let page = render_page(&state, "en-US", true, None);
    assert!(page.contains("&lt;plugin&gt;"));
    assert!(page.contains("Accounts &amp; keys"));
    assert!(!page.contains("<plugin>"));
}

#[tokio::test]
async fn callback_rejects_wrong_state_then_delivers_code() {
    let mut callback = bind(
        None,
        "/oauth-callback",
        "expected".into(),
        false,
        "Plugin".into(),
        "data:image/svg+xml;base64,abc".into(),
        serde_json::json!("Account"),
    )
    .await
    .unwrap();
    let client = reqwest::Client::new();
    let rejected = client
        .get(format!(
            "{}?state=wrong&code=ignored&userJwt=%7B%22Token%22%3A%22must-not-leak%22%7D",
            callback.redirect_uri
        ))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(rejected.contains("Authorization state did not match"));
    assert!(!rejected.contains("must-not-leak"));

    let client = client.clone();
    let redirect_uri = callback.redirect_uri.clone();
    let browser = tokio::spawn(async move {
        client
            .get(format!("{redirect_uri}?state=expected&code=accepted"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap()
    });
    let request = (&mut callback.receiver).await.unwrap();
    assert_eq!(request.result.unwrap().code.as_deref(), Some("accepted"));
    request
        .response
        .send(CallbackOutcome {
            success: true,
            message: None,
        })
        .unwrap();
    assert!(browser.await.unwrap().contains("Resource added"));
}
