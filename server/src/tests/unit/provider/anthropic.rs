use super::*;
use crate::{
    config::{ProviderConfig, ProviderKind},
    model::{ModelInvocation, ModelRequest, ModelSpec, PromptSpec},
};
use futures_util::StreamExt;
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio_util::sync::CancellationToken;

fn thinking_model() -> ModelSpec {
    let mut model = ModelSpec::new("claude-test");
    model.reasoning.enabled = true;
    model
}

#[test]
fn anthropic_adapts_only_the_advertised_builtin_patch_and_keeps_error_inputs() {
    use crate::model::{ToolCallContent, ToolResultContent};
    let builtin = crate::model::ToolDefinition {
        name: "ApplyPatch".into(),
        description: "builtin patch".into(),
        parameters: json!({"type":"object","properties":{"patch":{"type":"string"}},"required":["patch"]}),
        source: crate::model::ToolSource::Builtin,
    };
    let dynamic = crate::model::ToolDefinition {
        name: "ApplyPatch".into(),
        description: "remote MCP".into(),
        parameters: json!({"type":"object","properties":{"query":{"type":"string"}},"required":["query"]}),
        source: crate::model::ToolSource::DynamicMcp,
    };
    for arguments in [
        json!({"query":"valid dynamic input"}),
        json!("bare\npatch"),
        json!("\"quoted\""),
        json!("null"),
        json!("[1]"),
        json!("42"),
        json!("{\"patch\":"),
    ] {
        for name in ["ApplyPatch", "Read", "apply_patch", "ApplyPatch-v2"] {
            for tools in [vec![builtin.clone()], vec![dynamic.clone()], vec![]] {
                let malformed = arguments.is_string();
                let history = vec![
                    ProjectedMessage {
                        message_id: "assistant".into(),
                        role: Role::Assistant,
                        content: ProjectedContent::Assistant {
                            parts: Vec::new(),
                            reasoning: Vec::new(),
                            provider_message_id: None,
                            openai_phase: Default::default(),
                            anthropic_native_content: None,
                            lineage_tag: None,

                            text: String::new(),
                            thinking: String::new(),
                            replay_state: None,
                            calls: vec![ToolCallContent {
                                raw_arguments: None,
                                index: 0,
                                call_id: "call".into(),
                                name: name.into(),
                                arguments: arguments.clone(),
                            }],
                        },
                    },
                    ProjectedMessage {
                        message_id: "result".into(),
                        role: Role::Tool,
                        content: ProjectedContent::ToolResult(ToolResultContent {
                            call_id: "call".into(),
                            name: name.into(),
                            parts: vec![crate::model::ToolResultPart::text("result")],
                            is_error: malformed,
                            provider_parts: Vec::new(),
                        }),
                    },
                ];
                let wire = anthropic_messages(&history, &tools).unwrap();
                let expected = if !malformed {
                    arguments.clone()
                } else if name == "ApplyPatch"
                    && tools.len() == 1
                    && tools[0].source == crate::model::ToolSource::Builtin
                {
                    json!({"patch": arguments.as_str().unwrap()})
                } else {
                    json!({})
                };
                assert_eq!(wire[0]["content"][0]["input"], expected);
                // `is_error` is optional and defaults to false: only a failed
                // result carries the marker, so success adds no error metadata.
                if malformed {
                    assert_eq!(wire[1]["content"][0]["is_error"], true);
                } else {
                    assert!(wire[1]["content"][0].get("is_error").is_none());
                }
                // Adding a later user message cannot rewrite prior history.
                let mut extended = history.clone();
                extended.push(ProjectedMessage {
                    message_id: "next".into(),
                    role: Role::User,
                    content: ProjectedContent::Parts(vec![ContentPart::Text {
                        text: "continue".into(),
                    }]),
                });
                let next = anthropic_messages(&extended, &tools).unwrap();
                assert_eq!(wire[0], next[0]);
            }
        }
    }
    // A foreign successful string is not silently coerced to {} or {patch}.
    let foreign = [ProjectedMessage {
        message_id: "foreign".into(),
        role: Role::Assistant,
        content: ProjectedContent::Assistant {
            parts: Vec::new(),
            reasoning: Vec::new(),
            provider_message_id: None,
            openai_phase: Default::default(),
            anthropic_native_content: None,
            lineage_tag: None,

            text: String::new(),
            thinking: String::new(),
            replay_state: None,
            calls: vec![ToolCallContent {
                raw_arguments: None,
                index: 0,
                call_id: "foreign".into(),
                name: "ApplyPatch".into(),
                arguments: json!("received text"),
            }],
        },
    }];
    let original = foreign.clone();
    let error = anthropic_messages(&foreign, &[dynamic]).unwrap_err();
    assert!(
        matches!(&error, Error::ProviderStatus { status, .. } if *status == axum::http::StatusCode::BAD_REQUEST)
    );
    let message = error.to_string();
    assert!(message.contains("ApplyPatch") && message.contains("foreign"));
    assert!(!message.contains("received text"));
    assert_eq!(foreign, original);
}

#[test]
fn without_a_budget_thinking_stays_adaptive_and_effort_is_sent() {
    let mut model = thinking_model();
    model.reasoning.effort = Some("high".into());
    let mut body = json!({"max_tokens": 65_000});

    apply_model(&mut body, &model).unwrap();

    assert_eq!(
        body["thinking"],
        json!({"type": "adaptive", "display": "summarized"})
    );
    assert_eq!(body["output_config"], json!({"effort": "high"}));
    assert_eq!(body["max_tokens"], json!(65_000));
}

#[test]
fn an_explicit_budget_replaces_adaptive_and_wins_over_effort() {
    let mut model = thinking_model();
    model.reasoning.effort = Some("high".into());
    model.thinking_budget_tokens = Some(8_000);
    let mut body = json!({"max_tokens": 65_000});

    apply_model(&mut body, &model).unwrap();

    assert_eq!(
        body["thinking"],
        json!({"type": "enabled", "budget_tokens": 8_000, "display": "summarized"})
    );
    assert!(body.get("output_config").is_none());
    assert_eq!(body["max_tokens"], json!(65_000));
}

#[test]
fn a_budget_below_the_api_minimum_is_rejected() {
    let mut model = thinking_model();
    model.thinking_budget_tokens = Some(10);
    let mut body = json!({"max_tokens": 65_000});
    assert!(matches!(
        apply_model(&mut body, &model),
        Err(Error::Config(_))
    ));
    assert_eq!(body["max_tokens"], 65_000);
}

#[test]
fn a_budget_cannot_raise_the_configured_output_limit() {
    let mut model = thinking_model();
    model.thinking_budget_tokens = Some(70_000);
    let mut body = json!({"max_tokens": 65_000});
    assert!(matches!(
        apply_model(&mut body, &model),
        Err(Error::Config(_))
    ));
    assert_eq!(body["max_tokens"], 65_000);
}

#[test]
fn disabled_reasoning_sends_no_thinking_even_with_a_budget() {
    let mut model = ModelSpec::new("claude-test");
    model.thinking_budget_tokens = Some(8_000);
    let mut body = json!({"max_tokens": 65_000});

    apply_model(&mut body, &model).unwrap();

    assert!(body.get("thinking").is_none());
    assert_eq!(body["max_tokens"], json!(65_000));
}

#[test]
fn a_refusal_never_executes_the_tool_blocks_it_streamed() {
    assert!(matches!(
        collapse_anthropic_finish(Some(FinishReason::Stop), true, true),
        Err(Error::ProviderRefusal(_))
    ));
    assert!(matches!(
        collapse_anthropic_finish(None, true, true),
        Err(Error::ProviderRefusal(_))
    ));
}

#[test]
fn observed_tool_blocks_still_outrank_an_ordinary_stop() {
    assert_eq!(
        collapse_anthropic_finish(Some(FinishReason::Stop), true, false).unwrap(),
        FinishReason::ToolUse
    );
    assert_eq!(
        collapse_anthropic_finish(None, true, false).unwrap(),
        FinishReason::ToolUse
    );
    assert_eq!(
        collapse_anthropic_finish(Some(FinishReason::ToolUse), true, false).unwrap(),
        FinishReason::ToolUse
    );
}

#[test]
fn a_truncated_response_stays_truncated() {
    assert_eq!(
        collapse_anthropic_finish(Some(FinishReason::Length), true, false).unwrap(),
        FinishReason::Length
    );
    assert_eq!(
        collapse_anthropic_finish(Some(FinishReason::Length), true, true).unwrap(),
        FinishReason::Length
    );
}

#[test]
fn a_stop_without_tool_blocks_is_unchanged() {
    assert_eq!(
        collapse_anthropic_finish(Some(FinishReason::Stop), false, false).unwrap(),
        FinishReason::Stop
    );
    assert_eq!(
        collapse_anthropic_finish(None, false, false).unwrap(),
        FinishReason::Stop
    );
}

#[test]
fn cached_tokens_are_included_once_in_anthropic_context_input() {
    let usage = anthropic_usage(&serde_json::json!({
        "input_tokens": 10,
        "output_tokens": 5,
        "cache_read_input_tokens": 20,
        "cache_creation_input_tokens": 30
    }));

    assert_eq!(usage.input_tokens, Some(10));
    assert_eq!(usage.context_input_tokens, Some(60));
    assert_eq!(usage.output_tokens, Some(5));
}

#[test]
fn anthropic_reasoning_tokens_come_from_output_tokens_details() {
    let usage = anthropic_usage(&serde_json::json!({
        "input_tokens": 10,
        "output_tokens": 50,
        "output_tokens_details": {"thinking_tokens": 30}
    }));

    assert_eq!(usage.reasoning_tokens, Some(30));
}

#[test]
fn streamed_anthropic_usage_includes_cached_input_in_total() {
    let mut usage = Usage::default();
    merge_usage(
        &mut usage,
        anthropic_usage(&serde_json::json!({
            "input_tokens": 414,
            "output_tokens": 0,
            "cache_read_input_tokens": 100_352,
            "cache_creation_input_tokens": 0
        })),
    );
    merge_usage(
        &mut usage,
        anthropic_usage(&serde_json::json!({"output_tokens": 191})),
    );

    assert_eq!(usage.input_tokens, Some(414));
    assert_eq!(usage.cache_read_tokens, Some(100_352));
    assert_eq!(usage.cache_write_tokens, Some(0));
    assert_eq!(usage.context_input_tokens, Some(100_766));
    assert_eq!(usage.output_tokens, Some(191));
    assert_eq!(usage.total_tokens, Some(100_957));
}

async fn capture_anthropic(model: ModelSpec) -> (Vec<crate::Result<ModelEvent>>, Value, usize) {
    capture_anthropic_with_max(model, Some(4096)).await
}

async fn capture_anthropic_with_max(
    model: ModelSpec,
    config_max_output_tokens: Option<u64>,
) -> (Vec<crate::Result<ModelEvent>>, Value, usize) {
    capture_anthropic_history(model, config_max_output_tokens, Vec::new()).await
}

async fn capture_anthropic_history(
    model: ModelSpec,
    config_max_output_tokens: Option<u64>,
    history: Vec<ProjectedMessage>,
) -> (Vec<crate::Result<ModelEvent>>, Value, usize) {
    const SSE: &str = "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\ndata: {\"type\":\"message_stop\"}\n\n";
    let captured = Arc::new(Mutex::new(Value::Null));
    let output = captured.clone();
    let requests = Arc::new(AtomicUsize::new(0));
    let request_count = requests.clone();
    let app = axum::Router::new().route(
        "/model",
        axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
            request_count.fetch_add(1, Ordering::SeqCst);
            *output.lock().unwrap() = body;
            async { ([("content-type", "text/event-stream")], SSE) }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let config = ProviderConfig {
        kind: ProviderKind::Anthropic,
        request_url: format!("http://{address}/model"),
        api_key: "sk-provider-anthropic-secret".into(),
        custom_headers: Default::default(),
        max_output_tokens: config_max_output_tokens,
    };
    let provider = AnthropicProvider::new(
        reqwest::Client::builder().no_proxy().build().unwrap(),
        config,
    );
    let invocation = ModelInvocation {
        call_id: "call".into(),
        invocation_id: "invocation".into(),
        conversation_id: "conversation".into(),
        provider_call_index: 0,
        request: ModelRequest {
            model,
            prompt: PromptSpec {
                instructions: String::new(),
                tools: vec![],
            },
            history,
        },
    };
    let events = tokio::time::timeout(
        Duration::from_secs(5),
        provider
            .stream(invocation, CancellationToken::new())
            .collect::<Vec<_>>(),
    )
    .await
    .unwrap();
    server.abort();
    let _ = server.await;
    let body = captured.lock().unwrap().clone();
    (events, body, requests.load(Ordering::SeqCst))
}

#[tokio::test]
async fn anthropic_stream_preserves_the_full_prefix_when_history_grows() {
    let history = vec![
        ProjectedMessage {
            message_id: "user-1".into(),
            role: Role::User,
            content: ProjectedContent::Parts(vec![ContentPart::Text {
                text: "hello".into(),
            }]),
        },
        ProjectedMessage {
            message_id: "assistant-1".into(),
            role: Role::Assistant,
            content: ProjectedContent::Parts(vec![ContentPart::Text {
                text: "answer".into(),
            }]),
        },
    ];
    let (first_events, first_body, first_requests) =
        capture_anthropic_history(ModelSpec::new("claude-test"), Some(4096), history.clone()).await;
    let mut extended = history;
    extended.push(ProjectedMessage {
        message_id: "user-2".into(),
        role: Role::User,
        content: ProjectedContent::Parts(vec![ContentPart::Text {
            text: "next".into(),
        }]),
    });
    let (next_events, next_body, next_requests) =
        capture_anthropic_history(ModelSpec::new("claude-test"), Some(4096), extended).await;

    assert!(first_events.iter().all(Result::is_ok));
    assert!(next_events.iter().all(Result::is_ok));
    assert_eq!((first_requests, next_requests), (1, 1));
    let first_messages = first_body["messages"].as_array().unwrap();
    let next_messages = next_body["messages"].as_array().unwrap();
    assert_eq!(next_messages.len(), first_messages.len() + 1);
    assert_eq!(next_messages.last().unwrap()["content"][0]["text"], "next");
    assert_eq!(&next_messages[..first_messages.len()], first_messages);
}

fn config_error(events: &[crate::Result<ModelEvent>]) -> &str {
    events
        .iter()
        .find_map(|event| match event {
            Err(Error::Config(message)) => Some(message.as_str()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("expected a Config error, got {events:?}"))
}

#[tokio::test]
async fn anthropic_extra_service_tier_is_not_the_openai_fast_tier() {
    // Anthropic `service_tier` is auto/standard_only and independent of `speed`.
    let mut model = ModelSpec::new("claude-test");
    model.extra_params = json!({"service_tier": "auto"});
    let (events, body, requests) = capture_anthropic(model).await;
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(requests, 1);
    assert_eq!(body["service_tier"], "auto");
}

#[tokio::test]
async fn anthropic_extra_effort_outside_the_domain_fails_before_http() {
    for effort in ["minimal", "turbo", "none", "off"] {
        let mut model = ModelSpec::new("claude-test");
        model.extra_params = json!({
            "output_config": {"effort": effort, "note": "extra-secret"}
        });
        let (events, body, requests) = capture_anthropic(model).await;
        let message = config_error(&events);
        assert!(
            message.contains("unsupported Anthropic effort") && message.contains(effort),
            "{effort}: {message}"
        );
        assert!(message.contains("max"), "{effort}: {message}");
        assert!(
            !message.contains("sk-provider-anthropic-secret"),
            "{message}"
        );
        assert!(!message.contains("extra-secret"), "{message}");
        assert_eq!(requests, 0, "{effort} must not reach HTTP");
        assert_eq!(body, Value::Null, "{effort}");
    }
}

#[tokio::test]
async fn anthropic_extra_effort_type_and_output_config_shape_fail_before_http() {
    for (effort, expected) in [
        (json!(123), "number"),
        (json!(true), "boolean"),
        (json!({}), "object"),
        (json!([]), "array"),
    ] {
        let mut model = ModelSpec::new("claude-test");
        model.extra_params = json!({
            "output_config": {"effort": effort, "note": "extra-secret"}
        });
        let (events, body, requests) = capture_anthropic(model).await;
        let message = config_error(&events);
        assert!(
            message.contains("output_config.effort must be a string") && message.contains(expected),
            "{expected}: {message}"
        );
        assert!(
            !message.contains("sk-provider-anthropic-secret"),
            "{message}"
        );
        assert!(!message.contains("extra-secret"), "{message}");
        assert_eq!(requests, 0, "{expected} must not reach HTTP");
        assert_eq!(body, Value::Null, "{expected}");
    }

    for (output_config, expected) in [
        (json!(null), "null"),
        (json!("turbo"), "string"),
        (json!(123), "number"),
        (json!(true), "boolean"),
        (json!([]), "array"),
    ] {
        let mut model = ModelSpec::new("claude-test");
        model.extra_params = json!({
            "output_config": output_config,
            "note": "extra-secret"
        });
        let (events, body, requests) = capture_anthropic(model).await;
        let message = config_error(&events);
        assert!(
            message.contains("output_config must be an object") && message.contains(expected),
            "{expected}: {message}"
        );
        assert!(
            !message.contains("sk-provider-anthropic-secret"),
            "{message}"
        );
        assert!(!message.contains("extra-secret"), "{message}");
        assert_eq!(requests, 0, "{expected} must not reach HTTP");
        assert_eq!(body, Value::Null, "{expected}");
    }
}

#[tokio::test]
async fn anthropic_legal_extra_effort_and_sibling_fields_are_preserved() {
    for effort in crate::model::ANTHROPIC_EFFORT_OPTIONS {
        let mut model = ModelSpec::new("claude-test");
        model.reasoning.enabled = true;
        model.reasoning.effort = Some("low".into());
        let output_config = json!({
            "effort": effort,
            "format": {"type": "json_schema", "schema": {"type": "object"}},
            "custom": "keep"
        });
        model.extra_params = json!({"output_config": output_config.clone()});
        let (events, body, requests) = capture_anthropic(model).await;
        assert!(events.iter().all(Result::is_ok), "{effort}: {events:?}");
        assert_eq!(requests, 1, "{effort}");
        assert_eq!(body["output_config"], output_config, "{effort}");
    }

    // `effort` is nullable in the Anthropic SDK types; keep the explicit null.
    let mut model = ModelSpec::new("claude-test");
    model.reasoning.enabled = true;
    model.reasoning.effort = Some("low".into());
    model.extra_params = json!({
        "output_config": {
            "effort": null,
            "format": {"type": "json_schema", "schema": {"type": "object"}}
        }
    });
    let (events, body, requests) = capture_anthropic(model).await;
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(requests, 1);
    assert!(body["output_config"]["effort"].is_null(), "{body}");
    assert!(body["output_config"]["format"].is_object(), "{body}");

    // A custom sibling field extends the generated effort instead of replacing
    // the whole output_config object.
    let mut model = ModelSpec::new("claude-test");
    model.reasoning.enabled = true;
    model.reasoning.effort = Some("low".into());
    model.extra_params = json!({
        "output_config": {
            "format": {"type": "json_schema", "schema": {"type": "object"}}
        }
    });
    let (events, body, requests) = capture_anthropic(model).await;
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(requests, 1);
    assert_eq!(body["output_config"]["effort"], "low", "{body}");
    assert!(body["output_config"]["format"].is_object(), "{body}");
    // An explicit null still clears the generated effort.
    let mut model = ModelSpec::new("claude-test");
    model.reasoning.enabled = true;
    model.reasoning.effort = Some("low".into());
    model.extra_params = json!({"output_config": {"effort": null}});
    let (events, body, requests) = capture_anthropic(model).await;
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(requests, 1);
    assert!(body["output_config"]["effort"].is_null(), "{body}");
}

#[tokio::test]
async fn anthropic_explicit_disable_removes_extra_effort_and_thinking() {
    let mut model = ModelSpec::new("claude-test");
    model.reasoning.explicitly_disabled = true;
    model.extra_params = json!({
        "thinking": {"type": "enabled", "budget_tokens": 4096},
        "reasoning": {"effort": "turbo"},
        "reasoning_effort": "turbo",
        "output_config": {
            "effort": "minimal",
            "format": {"type": "json_schema", "schema": {"type": "object"}},
            "custom": "keep"
        }
    });
    let (events, body, requests) = capture_anthropic(model).await;
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(requests, 1);
    assert!(body.get("thinking").is_none(), "{body}");
    assert!(body.get("reasoning").is_none(), "{body}");
    assert!(body.get("reasoning_effort").is_none(), "{body}");
    assert!(body["output_config"].get("effort").is_none(), "{body}");
    assert_eq!(
        body["output_config"]["format"],
        json!({"type": "json_schema", "schema": {"type": "object"}})
    );
    assert_eq!(body["output_config"]["custom"], "keep");
}

#[tokio::test]
async fn anthropic_explicit_disable_cannot_clean_a_non_object_output_config() {
    let mut model = ModelSpec::new("claude-test");
    model.reasoning.explicitly_disabled = true;
    model.extra_params = json!({"output_config": "turbo"});
    let (events, body, requests) = capture_anthropic(model).await;
    let message = config_error(&events);
    assert!(
        message.contains("output_config must be an object"),
        "{message}"
    );
    assert_eq!(requests, 0);
    assert_eq!(body, Value::Null);
}

#[tokio::test]
async fn anthropic_missing_output_config_is_allowed() {
    let (events, body, requests) = capture_anthropic(ModelSpec::new("claude-test")).await;
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(requests, 1);
    assert!(body.get("output_config").is_none(), "{body}");
}

#[tokio::test]
async fn anthropic_request_without_max_uses_the_configured_output_limit() {
    let mut model = ModelSpec::new("claude-test");
    model.reasoning.enabled = true;
    let (events, body, requests) = capture_anthropic(model).await;
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(requests, 1);
    assert_eq!(body["max_tokens"], 4096, "{body}");
    assert_eq!(body["thinking"]["type"], "adaptive", "{body}");
    assert!(body.pointer("/thinking/budget_tokens").is_none(), "{body}");
}

#[tokio::test]
async fn anthropic_without_any_output_limit_fails_before_http() {
    let (events, body, requests) =
        capture_anthropic_with_max(ModelSpec::new("claude-test"), None).await;
    let message = config_error(&events);
    assert!(
        message.contains("Anthropic requires a configured max output token count"),
        "{message}"
    );
    assert_eq!(requests, 0);
    assert_eq!(body, Value::Null);
}

// Local HTTP/SSE cancellation: block ends must come from the adapter itself.

/// Serves the whole prefix as one SSE chunk and then leaves the body open.
/// The caller cancels only after observing the prefix in the provider stream,
/// so the cancellation lands in a live, blocked HTTP response.
async fn cancellable_anthropic_stream(
    events: Vec<Value>,
    cancel_on: AnthropicCancelPoint,
) -> Vec<crate::Result<ModelEvent>> {
    let sse = events
        .iter()
        .map(|event| {
            format!(
                "event: {}\ndata: {event}\n\n",
                event["type"].as_str().unwrap()
            )
        })
        .collect::<String>()
        .into_bytes();
    let app = axum::Router::new().route(
        "/model",
        axum::routing::post(move || {
            let sse = sse.clone();
            async move {
                let body = axum::body::Body::from_stream(
                    futures_util::stream::once(async move {
                        Ok::<_, std::io::Error>(axum::body::Bytes::from(sse))
                    })
                    .chain(futures_util::stream::pending()),
                );
                (
                    [(
                        axum::http::header::CONTENT_TYPE.as_str(),
                        "text/event-stream",
                    )],
                    body,
                )
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let provider = AnthropicProvider::new(
        reqwest::Client::builder().no_proxy().build().unwrap(),
        ProviderConfig {
            kind: ProviderKind::Anthropic,
            request_url: format!("http://{address}/model"),
            api_key: "test-only".into(),
            custom_headers: Default::default(),
            max_output_tokens: Some(4096),
        },
    );
    let invocation = ModelInvocation {
        call_id: "call".into(),
        invocation_id: "invocation".into(),
        conversation_id: "conversation".into(),
        provider_call_index: 0,
        request: ModelRequest {
            model: ModelSpec::new("claude-test"),
            prompt: PromptSpec {
                instructions: String::new(),
                tools: vec![],
            },
            history: vec![],
        },
    };
    let cancellation = CancellationToken::new();
    let mut stream = provider.stream(invocation, cancellation.clone());
    let mut events = Vec::new();
    loop {
        let next = tokio::time::timeout(Duration::from_secs(5), stream.next())
            .await
            .expect("Anthropic stream timed out");
        let Some(event) = next else { break };
        let matched = cancel_on.matches(&event);
        events.push(event);
        if matched {
            cancellation.cancel();
        }
    }
    server.abort();
    let _ = server.await;
    events
}

#[derive(Clone, Copy)]
enum AnthropicCancelPoint {
    TextDelta,
    ThinkingDelta,
    ToolArguments,
}

impl AnthropicCancelPoint {
    fn matches(self, event: &crate::Result<ModelEvent>) -> bool {
        matches!(
            (self, event),
            (Self::TextDelta, Ok(ModelEvent::TextDelta(_)))
                | (Self::ThinkingDelta, Ok(ModelEvent::ThinkingDelta(_)))
                | (
                    Self::ToolArguments,
                    Ok(ModelEvent::ToolCallArgumentsDelta { .. })
                )
        )
    }
}

fn anthropic_end_counts(events: &[crate::Result<ModelEvent>]) -> (usize, usize, Vec<usize>) {
    let mut text = 0;
    let mut thinking = 0;
    let mut tools = Vec::new();
    for event in events {
        match event {
            Ok(ModelEvent::TextEnd) => text += 1,
            Ok(ModelEvent::ThinkingEnd) => thinking += 1,
            Ok(ModelEvent::ToolCallEnd { index }) => tools.push(*index),
            _ => {}
        }
    }
    (text, thinking, tools)
}

fn anthropic_usage_count(events: &[crate::Result<ModelEvent>]) -> usize {
    events
        .iter()
        .filter(|event| matches!(event, Ok(ModelEvent::Usage(_))))
        .count()
}

fn assert_anthropic_no_done(events: &[crate::Result<ModelEvent>]) {
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Ok(ModelEvent::Done(_)))),
        "cancellation must not synthesize Done: {events:?}"
    );
}

fn block_start(index: u64, block: Value) -> Value {
    json!({"type":"content_block_start","index":index,"content_block":block})
}

fn block_delta(index: u64, delta: Value) -> Value {
    json!({"type":"content_block_delta","index":index,"delta":delta})
}

#[tokio::test]
async fn cancellation_closes_an_open_text_block_once_without_done_or_usage() {
    let events = cancellable_anthropic_stream(
        vec![
            block_start(0, json!({"type":"text","text":"partial"})),
            block_delta(0, json!({"type":"text_delta","text":" more"})),
        ],
        AnthropicCancelPoint::TextDelta,
    )
    .await;

    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(
        anthropic_end_counts(&events),
        (1, 0, Vec::new()),
        "the open text block closes exactly once: {events:?}"
    );
    assert_eq!(anthropic_usage_count(&events), 0, "{events:?}");
    assert_anthropic_no_done(&events);
}

#[tokio::test]
async fn cancellation_closes_an_open_thinking_block_once_without_done_or_usage() {
    let events = cancellable_anthropic_stream(
        vec![
            block_start(
                0,
                json!({"type":"thinking","thinking":"why","signature":""}),
            ),
            block_delta(0, json!({"type":"thinking_delta","thinking":" more"})),
        ],
        AnthropicCancelPoint::ThinkingDelta,
    )
    .await;

    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(
        anthropic_end_counts(&events),
        (0, 1, Vec::new()),
        "the open thinking block closes exactly once: {events:?}"
    );
    assert_eq!(anthropic_usage_count(&events), 0, "{events:?}");
    assert_anthropic_no_done(&events);
}

#[tokio::test]
async fn cancellation_closes_an_open_tool_block_once_without_a_tool_result() {
    let events = cancellable_anthropic_stream(
        vec![
            block_start(
                0,
                json!({"type":"tool_use","id":"call_0","name":"Read","input":{}}),
            ),
            block_delta(
                0,
                json!({"type":"input_json_delta","partial_json":"{\"path\":\"/tmp/a\""}),
            ),
        ],
        AnthropicCancelPoint::ToolArguments,
    )
    .await;

    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(
        anthropic_end_counts(&events),
        (0, 0, vec![0]),
        "the open tool block closes exactly once: {events:?}"
    );
    assert_eq!(anthropic_usage_count(&events), 0, "{events:?}");
    assert_anthropic_no_done(&events);
    assert!(
        events.iter().any(|event| matches!(
            event,
            Ok(ModelEvent::ToolCallArgumentsDelta { index: 0, delta })
                if delta == "{\"path\":\"/tmp/a\""
        )),
        "the incomplete arguments stay visible to the cycle: {events:?}"
    );
}
