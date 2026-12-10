//! Web tool wire decoding and backend integration tests for `local_loop::agent_tools`.

use super::*;

// Tool wire bytes cross the bridge without a second JSON shape.

use std::collections::HashMap;

use axum::{
    body::Bytes,
    routing::{get, post},
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use prost::Message;

use crate::search::{FetchedPage, HtmlEngine, WebFetch, WebSearch};

const PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

fn encoded_png(width: u32, height: u32) -> String {
    let image = image::DynamicImage::new_rgba8(width, height);
    let mut output = std::io::Cursor::new(Vec::new());
    image
        .write_to(&mut output, image::ImageFormat::Png)
        .unwrap();
    STANDARD.encode(output.into_inner())
}

async fn configured_image_tools(address: std::net::SocketAddr) -> WebTools {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    store
        .set_image_generation_settings(crate::store::ImageGenerationSettingsInput {
            base_url: format!("http://{address}/v1"),
            model: "gpt-image-fixture".into(),
            api_key: "local-secret".into(),
        })
        .await
        .unwrap();
    WebTools::managed(store)
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> usize {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
        .unwrap_or_else(|| panic!("missing bytes: {}", String::from_utf8_lossy(needle)))
}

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

fn generate_image_request(description: &str, aspect_ratio: Option<&str>) -> Vec<u8> {
    RunGenerateImageRequest {
        description: description.into(),
        reference_images: Vec::new(),
        model_id: "runtime-chat-model".into(),
        max_mode: true,
        aspect_ratio: aspect_ratio.map(Into::into),
    }
    .encode_to_vec()
}

#[test]
fn official_generate_image_wire_matches_the_installed_runtime() {
    // Literal tags from Cursor 3.27.22's generated RunGenerateImage* classes.
    let request_wire = b"\x0a\x04draw\x12\x15\x0a\x08aGVhZA==\x12\x09image/png\x1a\x0druntime-model\x20\x01\x2a\x0416:9";
    let request = RunGenerateImageRequest::decode(request_wire.as_slice()).unwrap();
    assert_eq!(request.description, "draw");
    assert_eq!(
        request.reference_images,
        vec![GenerateImageReferenceImage {
            data: "aGVhZA==".into(),
            mime_type: "image/png".into(),
        }]
    );
    assert_eq!(request.model_id, "runtime-model");
    assert!(request.max_mode);
    assert_eq!(request.aspect_ratio.as_deref(), Some("16:9"));
    assert_eq!(request.encode_to_vec(), request_wire);

    let success_wire = b"\x0a\x15\x0a\x08aGVhZA==\x12\x09image/png";
    let response = RunGenerateImageResponse::decode(success_wire.as_slice()).unwrap();
    match response.result {
        Some(run_generate_image_response::Result::Success(ref success)) => {
            assert_eq!(success.image_data, "aGVhZA==");
            assert_eq!(success.mime_type, "image/png");
        }
        other => panic!("expected image success, got {other:?}"),
    }
    assert_eq!(response.encode_to_vec(), success_wire);

    let error_wire = b"\x12\x0c\x0a\x03bad\x10\x01\x18\x90\x03\x20\x01";
    let response = RunGenerateImageResponse::decode(error_wire.as_slice()).unwrap();
    match response.result {
        Some(run_generate_image_response::Result::Error(ref error)) => {
            assert_eq!(error.error, "bad");
            assert!(error.model_restricted);
            assert_eq!(error.provider_status_code, Some(400));
            assert!(error.content_safety_blocked);
        }
        other => panic!("expected image error, got {other:?}"),
    }
    assert_eq!(response.encode_to_vec(), error_wire);
}

#[tokio::test]
async fn generate_image_uses_gpt_image_protocol_and_live_store_configuration() {
    let captured = Arc::new(std::sync::Mutex::new(None));
    let request_capture = Arc::clone(&captured);
    let app = Router::new().route(
        "/v1/images/generations",
        post(
            move |headers: axum::http::HeaderMap, Json(body): Json<serde_json::Value>| {
                let captured = Arc::clone(&request_capture);
                async move {
                    *captured.lock().unwrap() = Some((headers, body));
                    Json(serde_json::json!({
                        "created": 1,
                        "data": [{"b64_json": PNG}],
                        "output_format": "png"
                    }))
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let store = Store::connect("sqlite::memory:").await.unwrap();
    let tools = WebTools::managed(store.clone());
    assert!(!tools.image_generation_enabled().await);
    store
        .set_image_generation_settings(crate::store::ImageGenerationSettingsInput {
            base_url: format!("http://{address}/v1"),
            model: "gpt-image-fixture".into(),
            api_key: "local-secret".into(),
        })
        .await
        .unwrap();
    assert!(tools.image_generation_enabled().await);

    let bytes = tools
        .run(
            WebTool::GenerateImage,
            generate_image_request("  draw a local lighthouse  ", Some("16:9")),
        )
        .await
        .unwrap();
    let response = RunGenerateImageResponse::decode(bytes.as_slice()).unwrap();
    match response.result {
        Some(run_generate_image_response::Result::Success(success)) => {
            assert_eq!(success.image_data, PNG);
            assert_eq!(success.mime_type, "image/png");
        }
        other => panic!("expected generated image, got {other:?}"),
    }
    let (headers, body) = captured.lock().unwrap().take().unwrap();
    assert_eq!(
        headers.get(axum::http::header::AUTHORIZATION).unwrap(),
        "Bearer local-secret"
    );
    assert_eq!(
        body,
        serde_json::json!({
            "model": "gpt-image-fixture",
            "prompt": "draw a local lighthouse",
            "n": 1,
            "size": "1536x1024"
        }),
        "GPT Image must not receive response_format or chat model/max-mode fields"
    );

    for (ratio, expected_size) in [
        (Some("4:3"), Some("1536x1024")),
        (Some("1:1"), Some("1024x1024")),
        (None, None),
    ] {
        tools
            .run(
                WebTool::GenerateImage,
                generate_image_request("draw", ratio),
            )
            .await
            .unwrap();
        let (_, body) = captured.lock().unwrap().take().unwrap();
        assert_eq!(
            body.get("size"),
            expected_size.map(serde_json::Value::from).as_ref(),
            "ratio: {ratio:?}"
        );
    }

    store
        .set_image_generation_settings(Default::default())
        .await
        .unwrap();
    assert!(
        !tools.image_generation_enabled().await,
        "capability queries must observe settings cleared after construction"
    );
    server.abort();
}

#[tokio::test]
async fn generate_image_provider_failure_uses_the_runtime_error_wire() {
    let captured = Arc::new(std::sync::Mutex::new(None));
    let request_capture = Arc::clone(&captured);
    let app = Router::new().route(
        "/v1/images/generations",
        post(move |Json(body): Json<serde_json::Value>| {
            *request_capture.lock().unwrap() = Some(body);
            async {
                (
                    axum::http::StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({
                        "error": {
                            "message": "prompt blocked; credential local-secret; body-canary-7f3",
                            "code": "content_policy_violation"
                        }
                    })),
                )
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let store = Store::connect("sqlite::memory:").await.unwrap();
    store
        .set_image_generation_settings(crate::store::ImageGenerationSettingsInput {
            base_url: format!("http://{address}"),
            model: "gpt-image-fixture".into(),
            api_key: "local-secret".into(),
        })
        .await
        .unwrap();

    let bytes = WebTools::managed(store)
        .run(
            WebTool::GenerateImage,
            generate_image_request("draw", Some("9:16")),
        )
        .await
        .unwrap();
    let response = RunGenerateImageResponse::decode(bytes.as_slice()).unwrap();
    match response.result {
        Some(run_generate_image_response::Result::Error(error)) => {
            assert_eq!(error.error, "OpenAI image generation failed with HTTP 400");
            assert!(!error.model_restricted);
            assert_eq!(error.provider_status_code, Some(400));
            assert!(error.content_safety_blocked);
        }
        other => panic!("expected a typed provider error, got {other:?}"),
    }
    let wire_text = String::from_utf8_lossy(&bytes);
    assert!(!wire_text.contains("prompt blocked"), "{wire_text}");
    assert!(!wire_text.contains("local-secret"), "{wire_text}");
    assert!(!wire_text.contains("body-canary-7f3"), "{wire_text}");
    let body = captured.lock().unwrap().take().unwrap();
    assert_eq!(body["prompt"], "draw");
    assert_eq!(body["size"], "1024x1536");
    server.abort();
}

#[tokio::test]
async fn generate_image_does_not_echo_a_non_json_provider_error_body() {
    let app = Router::new().route(
        "/v1/images/generations",
        post(|| async {
            (
                axum::http::StatusCode::BAD_GATEWAY,
                "upstream echoed local-secret and raw-body-canary-91",
            )
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let bytes = configured_image_tools(address)
        .await
        .run(WebTool::GenerateImage, generate_image_request("draw", None))
        .await
        .unwrap();
    let response = RunGenerateImageResponse::decode(bytes.as_slice()).unwrap();
    match response.result {
        Some(run_generate_image_response::Result::Error(error)) => {
            assert_eq!(error.error, "OpenAI image generation failed with HTTP 502");
            assert_eq!(error.provider_status_code, Some(502));
            assert!(!error.content_safety_blocked);
        }
        other => panic!("expected a typed provider error, got {other:?}"),
    }
    let wire_text = String::from_utf8_lossy(&bytes);
    assert!(!wire_text.contains("local-secret"), "{wire_text}");
    assert!(!wire_text.contains("raw-body-canary-91"), "{wire_text}");
    server.abort();
}

#[tokio::test]
async fn generate_image_fully_decodes_output_with_bounded_dimensions() {
    let app = Router::new().route(
        "/v1/images/generations",
        post(|Json(body): Json<serde_json::Value>| async move {
            let image_data = if body["prompt"] == "corrupt" {
                let mut bytes = STANDARD.decode(PNG).unwrap();
                let data = find_bytes(&bytes, b"IDAT") + 4;
                bytes[data] ^= 0xff; // Break the compressed pixels, not the PNG header.
                let reader = image::ImageReader::with_format(
                    std::io::Cursor::new(&bytes),
                    image::ImageFormat::Png,
                );
                assert_eq!(reader.into_dimensions().unwrap(), (1, 1));
                STANDARD.encode(bytes)
            } else {
                encoded_png(4_097, 1)
            };
            Json(serde_json::json!({"data": [{"b64_json": image_data}]}))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let tools = configured_image_tools(address).await;

    let error = tools
        .run(
            WebTool::GenerateImage,
            generate_image_request("corrupt", None),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("valid image"), "{error}");

    let error = tools
        .run(
            WebTool::GenerateImage,
            generate_image_request("oversized", None),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("4096"), "{error}");
    server.abort();
}

#[tokio::test]
async fn generate_image_uses_multipart_edits_for_supplied_reference_bytes() {
    let captured = Arc::new(std::sync::Mutex::new(None));
    let request_capture = Arc::clone(&captured);
    let app = Router::new()
        .route(
            "/v1/images/generations",
            post(|| async { axum::http::StatusCode::INTERNAL_SERVER_ERROR }),
        )
        .route(
            "/v1/images/edits",
            post(move |headers: axum::http::HeaderMap, body: Bytes| {
                *request_capture.lock().unwrap() = Some((headers, body));
                async { Json(serde_json::json!({"data": [{"b64_json": PNG}]})) }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let tools = configured_image_tools(address).await;
    let second_reference = encoded_png(2, 1);
    let mut request = RunGenerateImageRequest::decode(
        generate_image_request("edit these local references", Some("3:4")).as_slice(),
    )
    .unwrap();
    request.reference_images = vec![
        GenerateImageReferenceImage {
            data: PNG.into(),
            mime_type: "image/png".into(),
        },
        GenerateImageReferenceImage {
            data: second_reference.clone(),
            mime_type: "image/png".into(),
        },
    ];

    let bytes = tools
        .run(WebTool::GenerateImage, request.encode_to_vec())
        .await
        .unwrap();
    let response = RunGenerateImageResponse::decode(bytes.as_slice()).unwrap();
    assert!(matches!(
        response.result,
        Some(run_generate_image_response::Result::Success(_))
    ));

    let (headers, body) = captured.lock().unwrap().take().unwrap();
    assert_eq!(
        headers.get(axum::http::header::AUTHORIZATION).unwrap(),
        "Bearer local-secret"
    );
    assert!(headers
        .get(axum::http::header::CONTENT_TYPE)
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with("multipart/form-data; boundary="));
    let body_text = String::from_utf8_lossy(&body);
    assert_eq!(body_text.matches("name=\"image[]\"").count(), 2);
    for (field, value) in [
        ("model", "gpt-image-fixture"),
        ("prompt", "edit these local references"),
        ("n", "1"),
        ("size", "1024x1536"),
    ] {
        let expected = format!("name=\"{field}\"\r\n\r\n{value}\r\n");
        assert!(
            body_text.contains(&expected),
            "missing {field}: {body_text}"
        );
    }
    assert!(!body_text.contains("runtime-chat-model"));
    assert!(!body_text.contains("max_mode"));
    assert!(!body_text.contains("response_format"));
    assert_eq!(
        body_text
            .to_ascii_lowercase()
            .matches("content-type: image/png")
            .count(),
        2
    );
    for (index, encoded) in [PNG, second_reference.as_str()].into_iter().enumerate() {
        let marker = format!("name=\"image[]\"; filename=\"reference-{}.png\"", index + 1);
        let header_start = find_bytes(&body, marker.as_bytes());
        let data_start = header_start + find_bytes(&body[header_start..], b"\r\n\r\n") + 4;
        let expected = STANDARD.decode(encoded).unwrap();
        assert_eq!(&body[data_start..data_start + expected.len()], expected);
        assert_eq!(&body[data_start + expected.len()..][..2], b"\r\n");
    }
    server.abort();
}

#[tokio::test]
async fn generate_image_validates_reference_images_before_any_provider_request() {
    let tools = configured_image_tools("127.0.0.1:9".parse().unwrap()).await;
    let reference = || GenerateImageReferenceImage {
        data: PNG.into(),
        mime_type: "image/png".into(),
    };
    let mut request = RunGenerateImageRequest {
        description: "draw".into(),
        reference_images: (0..17).map(|_| reference()).collect(),
        ..Default::default()
    };
    let error = tools
        .run(WebTool::GenerateImage, request.encode_to_vec())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("at most 16"), "{error}");

    request.reference_images = vec![GenerateImageReferenceImage {
        data: STANDARD.encode(b"\x89PNG\r\n\x1a\nnot a complete PNG"),
        mime_type: "image/png".into(),
    }];
    let error = tools
        .run(WebTool::GenerateImage, request.encode_to_vec())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("reference image 1"), "{error}");

    request.reference_images = vec![GenerateImageReferenceImage {
        data: encoded_png(4_097, 1),
        mime_type: "image/png".into(),
    }];
    let error = tools
        .run(WebTool::GenerateImage, request.encode_to_vec())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("4096"), "{error}");
}

#[tokio::test]
async fn generate_image_rejects_an_oversized_streamed_provider_response() {
    let chunk = bytes::Bytes::from(vec![b'x'; 1024 * 1024]);
    let app = Router::new().route(
        "/v1/images/generations",
        post(move || {
            let chunk = chunk.clone();
            async move {
                axum::body::Body::from_stream(async_stream::stream! {
                    for _ in 0..=24 {
                        yield Ok::<_, std::io::Error>(chunk.clone());
                    }
                })
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let store = Store::connect("sqlite::memory:").await.unwrap();
    store
        .set_image_generation_settings(crate::store::ImageGenerationSettingsInput {
            base_url: format!("http://{address}/v1"),
            model: "gpt-image-fixture".into(),
            api_key: "local-secret".into(),
        })
        .await
        .unwrap();

    let error = WebTools::managed(store)
        .run(WebTool::GenerateImage, generate_image_request("draw", None))
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("25165824-byte limit"),
        "expected the 24 MiB response bound, got {error}"
    );
    server.abort();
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
    assert_eq!(
        WebTool::parse("generate_image"),
        Some(WebTool::GenerateImage)
    );
    assert_eq!(WebTool::parse("x_search"), None);
    assert_eq!(WebTool::parse("WebSearch"), None);
}

#[tokio::test]
async fn image_generation_defaults_off_without_a_managed_store() {
    assert!(!WebTools::built_in().image_generation_enabled().await);
    assert!(
        !WebTools::with_backends(WebSearch::built_in(), WebFetch::built_in())
            .image_generation_enabled()
            .await
    );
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
    let error = tools
        .run(WebTool::GenerateImage, vec![0x0a, 0xff])
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("invalid GenerateImage arguments"),
        "{error}"
    );
}
