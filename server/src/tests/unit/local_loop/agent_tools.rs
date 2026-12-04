//! Web tool wire decoding and backend integration tests for `local_loop::agent_tools`.

use super::*;

// The web tool wire bytes flow into the real search backend and back
// backend and back without a second JSON shape.

use std::collections::HashMap;

use axum::{routing::get, Router};
use prost::Message;

use crate::search::{FetchedPage, HtmlEngine, WebFetch, WebSearch};

fn search_request(term: &str) -> Vec<u8> {
    RunWebSearchRequest {
        search_term: term.into(),
        explanation: None,
        model_id: "byok-model".into(),
        ..Default::default()
    }
    .encode_to_vec()
}

fn fetch_request(url: &str) -> Vec<u8> {
    RunWebFetchRequest {
        url: url.into(),
        ..Default::default()
    }
    .encode_to_vec()
}

#[test]
fn official_web_request_metadata_survives_decoding() {
    // Literal official field tags, independent of this module's encoders.
    let search = b"\x0a\x01q\x12\x01e\x1a\x01m\x22\x01s\x2a\x01c\x32\x01t";
    let request = RunWebSearchRequest::decode(search.as_slice()).unwrap();
    assert_eq!(request.search_term, "q");
    assert_eq!(request.explanation.as_deref(), Some("e"));
    assert_eq!(request.model_id, "m");
    assert_eq!(request.snapshot_as_of.as_deref(), Some("s"));
    assert_eq!(request.call_signature.as_deref(), Some("c"));
    assert_eq!(request.turn_token.as_deref(), Some("t"));
    assert_eq!(request.encode_to_vec(), search);
    let fetch = b"\x0a\x01u\x12\x01s\x1a\x01c\x22\x01t";
    let request = RunWebFetchRequest::decode(fetch.as_slice()).unwrap();
    assert_eq!(request.url, "u");
    assert_eq!(request.snapshot_as_of.as_deref(), Some("s"));
    assert_eq!(request.call_signature.as_deref(), Some("c"));
    assert_eq!(request.turn_token.as_deref(), Some("t"));
    assert_eq!(request.encode_to_vec(), fetch);
}

#[test]
fn backend_failures_keep_rpc_classification_and_retry_policy() {
    use axum::http::StatusCode;
    for (status, expected) in [
        (StatusCode::UNAUTHORIZED, ("unauthenticated", "never")),
        (StatusCode::FORBIDDEN, ("permission_denied", "never")),
        (
            StatusCode::TOO_MANY_REQUESTS,
            ("resource_exhausted", "new-request"),
        ),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            ("unavailable", "new-request"),
        ),
    ] {
        assert_eq!(
            rpc_error(&Error::ProviderStatus {
                status,
                message: "backend".into()
            }),
            expected
        );
    }
    assert_eq!(
        rpc_error(&Error::Protocol("invalid arguments".into())),
        ("invalid_argument", "never")
    );
    assert_eq!(
        rpc_error(&Error::Provider("network failed".into())),
        ("unavailable", "new-request")
    );
    assert_eq!(rpc_error(&Error::Cancelled), ("canceled", "never"));
}

#[test]
fn web_tool_names_are_the_only_proxied_tools() {
    assert_eq!(WebTool::parse("web_search"), Some(WebTool::Search));
    assert_eq!(WebTool::parse("web_fetch"), Some(WebTool::Fetch));
    assert_eq!(WebTool::parse("generate_image"), None);
    assert_eq!(WebTool::parse("x_search"), None);
    assert_eq!(WebTool::parse("WebSearch"), None);
}

#[tokio::test]
async fn web_search_returns_documents_from_the_search_backend() {
    let app = Router::new().route(
        "/search",
        get(|| async {
            "<html><body>\
         <div class=\"result\"><h2>Cursor docs</h2>\
         <a href=\"https://example.com/docs\">https://example.com/docs</a>\
         <p>Local loop reference</p></div>\
         </body></html>"
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let engine = HtmlEngine::new(
        "fixture",
        format!("http://{address}/search?q={{query}}"),
        "div.result",
        "h2",
        "a",
        "p",
    );
    let tools = WebTools::with_backends(WebSearch::with_engines([engine]), WebFetch::built_in());
    let bytes = tools
        .run(WebTool::Search, search_request("cursor"))
        .await
        .unwrap();
    let response = RunWebSearchResponse::decode(bytes.as_slice()).unwrap();
    assert_eq!(response.answer, None);
    assert_eq!(
        response.documents,
        vec![WebSearchDocument {
            url: "https://example.com/docs".into(),
            title: "Cursor docs".into(),
            text: "Local loop reference".into(),
        }]
    );
    server.abort();
}

#[tokio::test]
async fn search_http_failures_reach_the_rpc_boundary_with_their_categories() {
    use crate::search::{JsonEngine, SearchEngine};
    use axum::http::StatusCode;
    for (status, expected) in [
        (StatusCode::UNAUTHORIZED, ("unauthenticated", "never")),
        (StatusCode::FORBIDDEN, ("permission_denied", "never")),
        (
            StatusCode::TOO_MANY_REQUESTS,
            ("resource_exhausted", "new-request"),
        ),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            ("unavailable", "new-request"),
        ),
    ] {
        let app = Router::new().route("/search", get(move || async move { status }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "http://{}/search?q={{query}}",
            listener.local_addr().unwrap()
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        for engine in [
            SearchEngine::from(HtmlEngine::new(
                "html",
                url.clone(),
                ".result",
                "h2",
                "a",
                "p",
            )),
            SearchEngine::from(JsonEngine::new(
                "json",
                url.clone(),
                "/items",
                "/title",
                "/url",
                "/snippet",
                None,
            )),
        ] {
            let tools =
                WebTools::with_backends(WebSearch::with_engines([engine]), WebFetch::built_in());
            let error = tools
                .run(WebTool::Search, search_request("fixture"))
                .await
                .unwrap_err();
            assert_eq!(rpc_error(&error), expected, "HTTP {status}: {error}");
            assert!(error.to_string().contains(status.as_str()), "{error}");
        }
        server.abort();
        let _ = server.await;
    }
}

#[tokio::test]
async fn web_search_failure_is_an_error_not_a_fabricated_result() {
    let tools = WebTools::built_in();
    let error = tools
        .run(WebTool::Search, search_request("   "))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("query is empty"), "{error}");
}

#[tokio::test]
async fn web_fetch_private_url_is_an_error_result_without_network() {
    let tools = WebTools::built_in();
    let bytes = tools
        .run(WebTool::Fetch, fetch_request("http://127.0.0.1:9/private"))
        .await
        .unwrap();
    let response = RunWebFetchResponse::decode(bytes.as_slice()).unwrap();
    match response.result {
        Some(run_web_fetch_response::Result::Error(RunWebFetchError { error, is_timeout })) => {
            assert!(!is_timeout);
            assert!(
                error.contains("non-public") || error.contains("localhost"),
                "{error}"
            );
        }
        other => panic!("expected a WebFetch error result, got {other:?}"),
    }
}

#[tokio::test]
async fn web_fetch_keeps_full_content_for_the_runtime_truncation() {
    let url = "https://example.com/long";
    let content = "x".repeat(100_001);
    let fetch = WebFetch::mocked(HashMap::from([(
        url.to_owned(),
        Ok(FetchedPage {
            url: url.into(),
            markdown: content.clone(),
            output_location: None,
        }),
    )]));
    let tools = WebTools::with_backends(WebSearch::built_in(), fetch);
    let bytes = tools.run(WebTool::Fetch, fetch_request(url)).await.unwrap();
    let response = RunWebFetchResponse::decode(bytes.as_slice()).unwrap();
    match response.result {
        Some(run_web_fetch_response::Result::Success(RunWebFetchSuccess { content: actual })) => {
            assert_eq!(actual, content, "Rust must not truncate page content");
        }
        other => panic!("expected a WebFetch success result, got {other:?}"),
    }
}

#[tokio::test]
async fn web_fetch_backend_error_marks_the_error_result() {
    let url = "https://example.com/slow";
    let fetch = WebFetch::mocked(HashMap::from([(
        url.to_owned(),
        Err("request failed".into()),
    )]));
    let tools = WebTools::with_backends(WebSearch::built_in(), fetch);
    let bytes = tools.run(WebTool::Fetch, fetch_request(url)).await.unwrap();
    let response = RunWebFetchResponse::decode(bytes.as_slice()).unwrap();
    match response.result {
        Some(run_web_fetch_response::Result::Error(RunWebFetchError { error, is_timeout })) => {
            assert!(!is_timeout);
            assert_eq!(error, "request failed");
        }
        other => panic!("expected a WebFetch error result, got {other:?}"),
    }
}

#[tokio::test]
async fn malformed_tool_arguments_are_protocol_errors() {
    let tools = WebTools::built_in();
    let error = tools
        .run(WebTool::Search, vec![0x0a, 0xff])
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("invalid WebSearch arguments"),
        "{error}"
    );
    let error = tools
        .run(WebTool::Fetch, vec![0x0a, 0xff])
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("invalid WebFetch arguments"),
        "{error}"
    );
}
