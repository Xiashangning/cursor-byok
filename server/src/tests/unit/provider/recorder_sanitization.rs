use super::*;
use crate::{
    config::{ProviderConfig, ProviderKind},
    model::{ModelInvocation, ModelRequest, ModelSpec, PromptSpec},
    provider::{OpenAiChatProvider, Provider},
};
use futures_util::StreamExt;
use tokio_util::sync::CancellationToken;

fn config(url: String) -> ProviderConfig {
    ProviderConfig {
        kind: ProviderKind::OpenAiChat,
        request_url: url,
        api_key: "test".into(),
        custom_headers: Default::default(),
        max_output_tokens: Some(4096),
    }
}

#[test]
fn native_recorded_headers_and_stringified_credentials_are_sanitized() {
    let mut config = config("http://test.invalid".into());
    for name in [
        "authorization",
        "x-goog-api-key",
        "x-auth-token",
        "x-arbitrary-secret",
    ] {
        config.custom_headers.insert(
            reqwest::header::HeaderName::from_bytes(name.as_bytes()).unwrap(),
            "never-log".parse().unwrap(),
        );
    }
    config
        .custom_headers
        .insert("content-type", "application/json".parse().unwrap());
    assert_eq!(
        recorded_headers(&config, &[("Cookie", "never-log")]),
        serde_json::json!({"content-type":"application/json"})
    );
    let sanitized = CallRecorder::redact_request_body(
        &serde_json::json!({"sessionToken":"session-secret","bearer":"bearer-secret","cookie":"cookie-secret","payload":"{\"nested\":{\"refresh_token\":\"nested-secret\"}}"}),
    );
    for secret in [
        "session-secret",
        "bearer-secret",
        "cookie-secret",
        "nested-secret",
    ] {
        assert!(!sanitized.to_string().contains(secret));
    }
    let inner: serde_json::Value =
        serde_json::from_str(sanitized["payload"].as_str().unwrap()).unwrap();
    assert_eq!(inner["nested"]["refresh_token"], "[REDACTED]");
}

/// The persisted row is the only source for the Calls page. Provider
/// credentials must be filtered at the allowlist before they reach SQLite, and
/// nested/stringified secrets must be redacted before the body is stored.
#[tokio::test]
async fn persisted_request_row_has_no_provider_credentials_for_the_calls_page() {
    let (store, recorder) = detailed_recorder("credential-row").await;
    let mut provider = config("http://test.invalid".into());
    for (name, value) in [
        ("authorization", "Bearer access-header-secret"),
        ("cookie", "session=session-header-secret"),
        ("x-goog-api-key", "google-header-secret"),
        ("x-auth-token", "auth-header-secret"),
        ("x-api-keys", "plural-header-secret"),
        ("x-arbitrary-credential", "arbitrary-header-secret"),
        ("content-type", "application/json"),
    ] {
        provider.custom_headers.insert(
            reqwest::header::HeaderName::from_bytes(name.as_bytes()).unwrap(),
            value.parse().unwrap(),
        );
    }
    let headers = recorded_headers(
        &provider,
        &[
            ("cookie", "default-cookie-secret"),
            ("accept", "text/event-stream"),
        ],
    );
    assert_eq!(
        headers,
        serde_json::json!({"accept":"text/event-stream","content-type":"application/json"})
    );
    recorder
        .request(
            headers,
            &serde_json::json!({
                "model": "test",
                "auth": {
                    "access_token": "access-body-secret",
                    "refresh_token": "refresh-body-secret"
                },
                "sessionToken": "session-body-secret",
                "x-api-key": "prefixed-api-secret",
                "x-auth-token": "prefixed-auth-secret",
                "x-auth-key": "auth-key-body-secret",
                "ocp-apim-subscription-key": "apim-subscription-body-secret",
                "secret_key": "underscored-body-secret",
                "private_key": "private-key-body-secret",
                "credentials": {"value": "credential-object-secret"},
                "key": "top-level-key-secret",
                "signature": "body-signature-secret",
                "api_keys": ["plural-api-secret"],
                "refresh_tokens": "plural-refresh-secret",
                "secrets": "plural-secret",
                "passwords": "plural-password",
                "signatures": "plural-signature",
                "cookies": "plural-cookie",
                "max_tokens": 1024,
                "cache_read_tokens": 14,
                "token_count": 13,
                "monkey": "banana",
                "metadata": "{\"nested\":{\"api_key\":\"nested-api-secret\"}}"
            }),
        )
        .await
        .unwrap();
    recorder.response_headers(200).await.unwrap();
    recorder.completed(FinishReason::Stop).await.unwrap();

    let request = store
        .llm_call_request("credential-row")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        request.headers,
        serde_json::json!({"accept":"text/event-stream","content-type":"application/json"})
    );
    assert_eq!(request.body["auth"], "[REDACTED]");
    assert_eq!(request.body["sessionToken"], "[REDACTED]");
    assert_eq!(request.body["x-api-key"], "[REDACTED]");
    assert_eq!(request.body["x-auth-token"], "[REDACTED]");
    assert_eq!(request.body["x-auth-key"], "[REDACTED]");
    assert_eq!(request.body["ocp-apim-subscription-key"], "[REDACTED]");
    assert_eq!(request.body["secret_key"], "[REDACTED]");
    assert_eq!(request.body["private_key"], "[REDACTED]");
    assert_eq!(request.body["credentials"], "[REDACTED]");
    assert_eq!(request.body["key"], "[REDACTED]");
    assert_eq!(request.body["signature"], "[REDACTED]");
    assert_eq!(request.body["api_keys"], "[REDACTED]");
    assert_eq!(request.body["refresh_tokens"], "[REDACTED]");
    assert_eq!(request.body["secrets"], "[REDACTED]");
    assert_eq!(request.body["passwords"], "[REDACTED]");
    assert_eq!(request.body["signatures"], "[REDACTED]");
    assert_eq!(request.body["cookies"], "[REDACTED]");
    assert_eq!(request.body["max_tokens"], 1024);
    assert_eq!(request.body["cache_read_tokens"], 14);
    assert_eq!(request.body["token_count"], 13);
    assert_eq!(request.body["monkey"], "banana");
    let metadata: serde_json::Value =
        serde_json::from_str(request.body["metadata"].as_str().unwrap()).unwrap();
    assert_eq!(metadata["nested"]["api_key"], "[REDACTED]");

    let secrets = [
        "access-header-secret",
        "session-header-secret",
        "google-header-secret",
        "auth-header-secret",
        "arbitrary-header-secret",
        "default-cookie-secret",
        "access-body-secret",
        "refresh-body-secret",
        "session-body-secret",
        "nested-api-secret",
        "prefixed-api-secret",
        "prefixed-auth-secret",
        "underscored-body-secret",
        "private-key-body-secret",
        "credential-object-secret",
        "auth-key-body-secret",
        "apim-subscription-body-secret",
        "top-level-key-secret",
        "body-signature-secret",
        "plural-header-secret",
        "plural-api-secret",
        "plural-refresh-secret",
        "plural-secret",
        "plural-password",
        "plural-signature",
        "plural-cookie",
    ];
    let (headers_json, body_json): (String, String) = sqlx::query_as(
        "SELECT headers_json, body_json FROM llm_call_requests WHERE call_id = 'credential-row'",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    for secret in secrets {
        assert!(!headers_json.contains(secret), "header leaked {secret}");
        assert!(!body_json.contains(secret), "body leaked {secret}");
    }
    // The Calls list and detail views read these two store APIs directly.
    let detail = serde_json::to_string(&request).unwrap();
    let summary =
        serde_json::to_string(&store.llm_call("credential-row").await.unwrap().unwrap()).unwrap();
    for secret in secrets {
        assert!(!detail.contains(secret), "detail leaked {secret}");
        assert!(!summary.contains(secret), "summary leaked {secret}");
    }
}

/// R2-3: the provider still sends the configured URL query, custom headers and
/// body to the endpoint; only the recorder's copy is redacted.
#[tokio::test]
async fn actual_http_request_keeps_credentials_while_the_recorded_copy_is_redacted() {
    let (store, recorder) = detailed_recorder("request-boundary").await;
    let (captured_tx, captured_rx) = tokio::sync::oneshot::channel();
    let captured_tx = Arc::new(std::sync::Mutex::new(Some(captured_tx)));
    let app = axum::Router::new().route(
        "/chat",
        axum::routing::post(
            move |uri: axum::http::Uri,
                  headers: axum::http::HeaderMap,
                  axum::Json(body): axum::Json<serde_json::Value>| {
                let captured_tx = captured_tx.clone();
                async move {
                    if let Some(sender) = captured_tx.lock().unwrap().take() {
                        let _ = sender.send((uri, headers, body));
                    }
                    (
                        [("content-type", "text/event-stream")],
                        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
                    )
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let mut provider_config = config(format!(
        "http://{address}/chat?key=url-secret&sig=sig-secret&signature=signature-secret&api-version=1"
    ));
    for (name, value) in [
        ("x-auth-key", "header-auth-key-secret"),
        ("ocp-apim-subscription-key", "header-apim-secret"),
        ("x-api-keys", "header-api-keys-secret"),
    ] {
        provider_config.custom_headers.insert(
            reqwest::header::HeaderName::from_bytes(name.as_bytes()).unwrap(),
            value.parse().unwrap(),
        );
    }
    let provider = OpenAiChatProvider::new(
        reqwest::Client::builder().no_proxy().build().unwrap(),
        provider_config,
    )
    .with_recorder(Some(recorder.clone()));
    let mut model = ModelSpec::new("test");
    model.extra_params = serde_json::json!({
        "auth": {"key": "body-auth-secret"},
        "signature": "body-signature-secret",
        "api_keys": {"primary": "body-api-keys-secret"},
        "refresh_tokens": "body-refresh-tokens-secret",
        "secrets": "body-secrets-secret",
        "passwords": "body-passwords-secret",
        "signatures": "body-signatures-secret",
        "cookies": "body-cookies-secret",
        "max_tokens": 64,
        "token_count": 13
    });
    let invocation = ModelInvocation {
        call_id: "request-boundary".into(),
        invocation_id: "invocation".into(),
        conversation_id: "conversation".into(),
        provider_call_index: 0,
        request: ModelRequest {
            model,
            prompt: PromptSpec {
                instructions: String::new(),
                tools: vec![],
            },
            history: vec![],
        },
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let mut stream = provider.stream(invocation, CancellationToken::new());
        while let Some(event) = stream.next().await {
            let event = event.unwrap();
            recorder.event(&event).await.unwrap();
            if matches!(event, ModelEvent::Done(_)) {
                break;
            }
        }
    })
    .await
    .unwrap();
    server.abort();
    let _ = server.await;

    let (uri, headers, body) = captured_rx.await.unwrap();
    let query = uri.query().unwrap();
    for expected in [
        "key=url-secret",
        "sig=sig-secret",
        "signature=signature-secret",
        "api-version=1",
    ] {
        assert!(
            query.contains(expected),
            "actual request lost {expected}: {query}"
        );
    }
    assert_eq!(
        headers.get("x-auth-key").unwrap().to_str().unwrap(),
        "header-auth-key-secret"
    );
    assert_eq!(
        headers
            .get("ocp-apim-subscription-key")
            .unwrap()
            .to_str()
            .unwrap(),
        "header-apim-secret"
    );
    assert_eq!(
        headers.get("x-api-keys").unwrap().to_str().unwrap(),
        "header-api-keys-secret"
    );
    assert_eq!(
        headers.get("authorization").unwrap().to_str().unwrap(),
        "Bearer test"
    );
    assert_eq!(body["auth"]["key"], "body-auth-secret");
    assert_eq!(body["signature"], "body-signature-secret");
    assert_eq!(body["api_keys"]["primary"], "body-api-keys-secret");
    assert_eq!(body["refresh_tokens"], "body-refresh-tokens-secret");
    assert_eq!(body["secrets"], "body-secrets-secret");
    assert_eq!(body["passwords"], "body-passwords-secret");
    assert_eq!(body["signatures"], "body-signatures-secret");
    assert_eq!(body["cookies"], "body-cookies-secret");
    assert_eq!(body["max_tokens"], 64);
    assert_eq!(body["token_count"], 13);

    let request = store
        .llm_call_request("request-boundary")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        request.headers,
        serde_json::json!({"content-type":"application/json"})
    );
    assert_eq!(request.body["auth"], "[REDACTED]");
    assert_eq!(request.body["signature"], "[REDACTED]");
    assert_eq!(request.body["api_keys"], "[REDACTED]");
    assert_eq!(request.body["refresh_tokens"], "[REDACTED]");
    assert_eq!(request.body["secrets"], "[REDACTED]");
    assert_eq!(request.body["passwords"], "[REDACTED]");
    assert_eq!(request.body["signatures"], "[REDACTED]");
    assert_eq!(request.body["cookies"], "[REDACTED]");
    assert_eq!(request.body["max_tokens"], 64);
    assert_eq!(request.body["token_count"], 13);
    let (headers_json, body_json): (String, String) = sqlx::query_as(
        "SELECT headers_json, body_json FROM llm_call_requests WHERE call_id = 'request-boundary'",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    for secret in [
        "header-auth-key-secret",
        "header-apim-secret",
        "header-api-keys-secret",
        "body-auth-secret",
        "body-signature-secret",
        "body-api-keys-secret",
        "body-refresh-tokens-secret",
        "body-secrets-secret",
        "body-passwords-secret",
        "body-signatures-secret",
        "body-cookies-secret",
    ] {
        assert!(
            !headers_json.contains(secret),
            "recorded header leaked {secret}"
        );
        assert!(!body_json.contains(secret), "recorded body leaked {secret}");
    }
}

#[tokio::test]
async fn every_nonterminal_logging_failure_preserves_a_real_http_model_success() {
    let (store, recorder) = detailed_recorder("logging-fault").await;
    sqlx::query("CREATE TRIGGER reject_running_updates BEFORE UPDATE ON llm_calls WHEN NEW.status = 'running' BEGIN SELECT RAISE(FAIL, 'injected nonterminal log failure'); END").execute(store.pool()).await.unwrap();
    sqlx::query("CREATE TRIGGER reject_payload BEFORE INSERT ON llm_call_response_chunks BEGIN SELECT RAISE(FAIL, 'injected chunk log failure'); END").execute(store.pool()).await.unwrap();
    recorder
        .request(serde_json::json!({}), &serde_json::json!({"model":"test"}))
        .await
        .unwrap();
    for _ in 0..32 {
        recorder.response_chunk(b"threshold").await.unwrap();
    }
    assert!(
        recorder.inner.attempt.lock().await.chunks.chunks.is_empty(),
        "failed threshold flush must discard the bounded batch"
    );
    recorder
        .event(&ModelEvent::TextDelta("logged metric".into()))
        .await
        .unwrap();
    recorder
        .usage(Usage {
            input_tokens: Some(11),
            output_tokens: Some(7),
            ..Default::default()
        })
        .await
        .unwrap();

    let (sent, received) = tokio::sync::oneshot::channel();
    let sent = Arc::new(std::sync::Mutex::new(Some(sent)));
    let app = axum::Router::new().route("/model", axum::routing::post(move |axum::Json(body):axum::Json<serde_json::Value>| {
        let sent = sent.clone();
        async move {
            if let Some(sent) = sent.lock().unwrap().take() { let _ = sent.send(body); }
            ([("content-type", "text/event-stream")], "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"success\"},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n")
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let provider = OpenAiChatProvider::new(
        reqwest::Client::builder().no_proxy().build().unwrap(),
        config(format!("http://{address}/model")),
    )
    .with_recorder(Some(recorder.clone()));
    let invocation = ModelInvocation {
        call_id: "logging-fault".into(),
        invocation_id: "invocation".into(),
        conversation_id: "conversation".into(),
        provider_call_index: 0,
        request: ModelRequest {
            model: ModelSpec::new("test"),
            prompt: PromptSpec {
                instructions: String::new(),
                tools: vec![],
            },
            history: vec![],
        },
    };
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let mut stream = provider.stream(invocation, CancellationToken::new());
        let mut text = String::new();
        let mut done = 0;
        while let Some(event) = stream.next().await {
            let event = event.unwrap();
            recorder.event(&event).await.unwrap();
            if let ModelEvent::TextDelta(delta) = &event {
                text.push_str(delta);
            }
            if matches!(event, ModelEvent::Done(FinishReason::Stop)) {
                done += 1;
            }
        }
        (text, done)
    })
    .await;
    server.abort();
    let _ = server.await;
    assert_eq!(outcome.unwrap(), ("success".into(), 1));
    assert_eq!(received.await.unwrap()["model"], "test");
    assert_eq!(
        store
            .llm_call("logging-fault")
            .await
            .unwrap()
            .unwrap()
            .status,
        "completed"
    );
}
