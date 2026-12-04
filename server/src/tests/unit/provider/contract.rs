//! Provider contract regressions: provider request shape, endpoint parameter
//! domains, and stream terminal handling against a local real HTTP/SSE server.
//!
//! Shape evidence (fetched 2026-10-21):
//! - OpenAI Responses `Create a model response`: `EasyInputMessage` accepts
//!   string `content` plus `phase: commentary|final_answer`; `FunctionCallOutput
//!   .output` accepts an array of `input_text`/`input_image`.
//! - OpenAI `Reasoning models`: `reasoning.effort` values are model-dependent
//!   and include none/minimal/low/medium/high/xhigh/max.
//! - OpenAI `Fast mode`: `service_tier: "fast"` applies to Responses and Chat
//!   Completions (`priority` is equivalent).
//! - Anthropic `Effort`: `output_config.effort` accepts low/medium/high, and
//!   `max` only on Opus 4.6.
//! - Anthropic `Fast mode`: `speed: "fast"`; Opus 5 / 4.8 also need the
//!   `fast-mode-2026-02-01` beta header.
use super::*;
use crate::{
    config::{ProviderConfig, ProviderKind},
    model::{
        ContentPart, ModelConfig, ModelInvocation, ModelLatency, ModelRequest, ModelSpec,
        ModelType, ProjectedContent, ProjectedMessage, PromptSpec, Role, ToolCallContent,
        ToolResultContent, ToolResultImage, ToolResultPart, Usage,
    },
};
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

type Captured = (Vec<crate::Result<ModelEvent>>, Value, axum::http::HeaderMap);

async fn capture(
    kind: ProviderKind,
    events: Vec<Value>,
    model: ModelSpec,
    history: Vec<ProjectedMessage>,
    conversation: &str,
    route_max_output_tokens: Option<u64>,
) -> Captured {
    capture_with_count(
        kind,
        events,
        model,
        history,
        conversation,
        route_max_output_tokens,
    )
    .await
    .0
}

async fn capture_with_count(
    kind: ProviderKind,
    events: Vec<Value>,
    model: ModelSpec,
    history: Vec<ProjectedMessage>,
    conversation: &str,
    route_max_output_tokens: Option<u64>,
) -> (Captured, usize) {
    capture_with_options(
        kind,
        events,
        model,
        history,
        conversation,
        route_max_output_tokens,
        Default::default(),
    )
    .await
}

async fn capture_with_headers(
    kind: ProviderKind,
    events: Vec<Value>,
    model: ModelSpec,
    custom_headers: &[(&str, &str)],
) -> Captured {
    capture_with_options(
        kind,
        events,
        model,
        Vec::new(),
        "conversation",
        Some(4096),
        {
            let mut headers = axum::http::HeaderMap::new();
            for (name, value) in custom_headers {
                headers.insert(
                    axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                    axum::http::HeaderValue::from_str(value).unwrap(),
                );
            }
            headers
        },
    )
    .await
    .0
}

async fn capture_with_options(
    kind: ProviderKind,
    events: Vec<Value>,
    model: ModelSpec,
    history: Vec<ProjectedMessage>,
    conversation: &str,
    route_max_output_tokens: Option<u64>,
    custom_headers: axum::http::HeaderMap,
) -> (Captured, usize) {
    let sse = events
        .iter()
        .map(|value| format!("data: {value}\n\n"))
        .collect::<String>();
    let captured = Arc::new(Mutex::new((Value::Null, axum::http::HeaderMap::new())));
    let output = captured.clone();
    let requests = Arc::new(AtomicUsize::new(0));
    let request_count = requests.clone();
    let app = axum::Router::new().route(
        "/model",
        axum::routing::post(
            move |headers: axum::http::HeaderMap, axum::Json(body): axum::Json<Value>| {
                request_count.fetch_add(1, Ordering::SeqCst);
                *output.lock().unwrap() = (body, headers);
                let sse = sse.clone();
                async move { ([("content-type", "text/event-stream")], sse) }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let config = ProviderConfig {
        kind: kind.clone(),
        request_url: format!("http://{address}/model"),
        api_key: "sk-provider-unique".into(),
        custom_headers,
        max_output_tokens: route_max_output_tokens,
    };
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let provider: Box<dyn Provider> = match kind {
        ProviderKind::OpenAiChat => Box::new(OpenAiChatProvider::new(client, config)),
        ProviderKind::OpenAiResponses => Box::new(OpenAiResponsesProvider::new(client, config)),
        ProviderKind::Anthropic => Box::new(AnthropicProvider::new(client, config)),
    };
    let invocation = ModelInvocation {
        call_id: "call".into(),
        invocation_id: "invocation".into(),
        conversation_id: conversation.into(),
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
    .await;
    server.abort();
    let _ = server.await;
    let (body, headers) = captured.lock().unwrap().clone();
    (
        (events.unwrap(), body, headers),
        requests.load(Ordering::SeqCst),
    )
}

fn anthropic_tail() -> Vec<Value> {
    vec![
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}}),
        json!({"type":"message_stop"}),
    ]
}

fn chat_stop() -> Vec<Value> {
    vec![json!({"choices":[{"delta":{},"finish_reason":"stop"}]})]
}

fn responses_completed() -> Vec<Value> {
    vec![json!({"type":"response.completed","response":{}})]
}

#[tokio::test]
async fn anthropic_effort_domain_is_the_endpoint_enum() {
    for effort in ["low", "medium", "high", "xhigh", "max"] {
        let mut model = ModelSpec::new("claude");
        model.reasoning.enabled = true;
        model.reasoning.effort = Some(effort.into());
        let (events, body, _) = capture(
            ProviderKind::Anthropic,
            anthropic_tail(),
            model,
            vec![],
            "conversation",
            Some(4096),
        )
        .await;
        assert!(events.iter().all(Result::is_ok), "{effort}: {events:?}");
        assert_eq!(body["output_config"]["effort"], effort);
    }
    // `minimal` is an OpenAI level; Anthropic rejects it instead of receiving
    // an invalid enum value.
    for effort in ["minimal", "turbo"] {
        let mut model = ModelSpec::new("claude");
        model.reasoning.enabled = true;
        model.reasoning.effort = Some(effort.into());
        let (events, body, _) = capture(
            ProviderKind::Anthropic,
            anthropic_tail(),
            model,
            vec![],
            "conversation",
            Some(4096),
        )
        .await;
        assert!(events
            .iter()
            .any(|event| matches!(event, Err(crate::Error::Config(_)))));
        assert_eq!(body, Value::Null, "invalid effort must fail before HTTP");
    }
}

#[tokio::test]
async fn openai_effort_domain_is_the_provider_enum() {
    for kind in [ProviderKind::OpenAiChat, ProviderKind::OpenAiResponses] {
        let events = match kind {
            ProviderKind::OpenAiChat => chat_stop(),
            ProviderKind::OpenAiResponses => responses_completed(),
            ProviderKind::Anthropic => unreachable!("covered by the Anthropic test"),
        };
        for effort in ["minimal", "low", "medium", "high", "xhigh", "max"] {
            let mut model = ModelSpec::new("gpt-5");
            model.reasoning.enabled = true;
            model.reasoning.effort = Some(effort.into());
            let (captured, requests) = capture_with_count(
                kind.clone(),
                events.clone(),
                model,
                vec![],
                "conversation",
                Some(4096),
            )
            .await;
            let (events, body, _) = captured;
            assert!(
                events.iter().all(Result::is_ok),
                "{kind:?} {effort}: {events:?}"
            );
            assert_eq!(requests, 1, "{kind:?} {effort}");
            match kind {
                ProviderKind::OpenAiChat => assert_eq!(body["reasoning_effort"], effort),
                ProviderKind::OpenAiResponses => assert_eq!(body["reasoning"]["effort"], effort),
                ProviderKind::Anthropic => unreachable!(),
            }
        }
    }
}

#[tokio::test]
async fn openai_unsupported_effort_fails_before_http() {
    for kind in [ProviderKind::OpenAiChat, ProviderKind::OpenAiResponses] {
        let events = match kind {
            ProviderKind::OpenAiChat => chat_stop(),
            ProviderKind::OpenAiResponses => responses_completed(),
            ProviderKind::Anthropic => unreachable!("covered by the Anthropic test"),
        };
        // `turbo` is not a provider effort value; `off` is an axis-level
        // disable and must never be serialized as a provider enum. Both fail
        // locally, before the recorder or any HTTP request.
        for effort in ["turbo", "off"] {
            let mut model = ModelSpec::new("gpt-5");
            model.reasoning.enabled = true;
            model.reasoning.effort = Some(effort.into());
            let (captured, requests) = capture_with_count(
                kind.clone(),
                events.clone(),
                model,
                vec![],
                "conversation",
                Some(4096),
            )
            .await;
            let (events, body, _) = captured;
            let message = events
                .iter()
                .find_map(|event| match event {
                    Err(crate::Error::Config(message)) => Some(message.as_str()),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("{kind:?} {effort}: {events:?}"));
            assert!(
                message.contains(effort)
                    && message.contains("unsupported OpenAI effort")
                    && message.contains("max"),
                "{kind:?} {effort}: {message}"
            );
            assert!(
                !message.contains("sk-provider-unique"),
                "config error must not leak the API key: {message}"
            );
            assert_eq!(requests, 0, "{kind:?} {effort} must not reach HTTP");
            assert_eq!(body, Value::Null, "{kind:?} {effort}");
        }
    }
}

#[tokio::test]
async fn openai_manual_invalid_axis_fails_before_http() {
    for kind in [ProviderKind::OpenAiChat, ProviderKind::OpenAiResponses] {
        let events = match kind {
            ProviderKind::OpenAiChat => chat_stop(),
            ProviderKind::OpenAiResponses => responses_completed(),
            ProviderKind::Anthropic => unreachable!("covered by the Anthropic test"),
        };
        // An old/manual invalid axis member is kept for the adapter and fails
        // the final request-body check before HTTP.
        let config = ModelConfig {
            model_type: ModelType::OpenAi,
            effort_options: vec!["turbo".into()],
            default_effort: Some("turbo".into()),
            ..Default::default()
        };
        let mut model = ModelSpec::new("gpt-5");
        config.configure(&mut model);
        assert_eq!(model.reasoning.effort.as_deref(), Some("turbo"));
        let (captured, requests) = capture_with_count(
            kind.clone(),
            events.clone(),
            model,
            vec![],
            "conversation",
            Some(4096),
        )
        .await;
        let (events, body, _) = captured;
        assert!(
            events.iter().any(|event| matches!(
                event,
                Err(crate::Error::Config(message)) if message.contains("turbo")
            )),
            "{kind:?} invalid axis: {events:?}"
        );
        assert_eq!(requests, 0, "{kind:?} invalid axis must not reach HTTP");
        assert_eq!(body, Value::Null, "{kind:?} invalid axis");
    }
}

#[tokio::test]
async fn openai_extra_effort_values_are_validated_before_http() {
    for kind in [ProviderKind::OpenAiChat, ProviderKind::OpenAiResponses] {
        let events = match kind {
            ProviderKind::OpenAiChat => chat_stop(),
            ProviderKind::OpenAiResponses => responses_completed(),
            ProviderKind::Anthropic => unreachable!("covered by the Anthropic test"),
        };
        let invalid_extra = match kind {
            ProviderKind::OpenAiChat => json!({"reasoning_effort":"turbo","temperature":0.2}),
            ProviderKind::OpenAiResponses => {
                json!({"reasoning":{"effort":"turbo"},"temperature":0.2})
            }
            ProviderKind::Anthropic => unreachable!(),
        };
        let mut model = ModelSpec::new("gpt-5");
        model.extra_params = invalid_extra;
        let (captured, requests) = capture_with_count(
            kind.clone(),
            events.clone(),
            model,
            vec![],
            "conversation",
            Some(4096),
        )
        .await;
        let (output, body, _) = captured;
        let message = output
            .iter()
            .find_map(|event| match event {
                Err(crate::Error::Config(message)) => Some(message.as_str()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("{kind:?} extra invalid: {output:?}"));
        assert!(message.contains("turbo"), "{kind:?}: {message}");
        assert_eq!(requests, 0, "{kind:?} extra invalid must not reach HTTP");
        assert_eq!(body, Value::Null, "{kind:?} extra invalid");

        let wrong_type = match kind {
            ProviderKind::OpenAiChat => json!({"reasoning_effort":123}),
            ProviderKind::OpenAiResponses => json!({"reasoning":{"effort":123}}),
            ProviderKind::Anthropic => unreachable!(),
        };
        let mut model = ModelSpec::new("gpt-5");
        model.extra_params = wrong_type;
        let (captured, requests) = capture_with_count(
            kind.clone(),
            events.clone(),
            model,
            vec![],
            "conversation",
            Some(4096),
        )
        .await;
        let (output, body, _) = captured;
        assert!(
            output
                .iter()
                .any(|event| matches!(event, Err(crate::Error::Config(_)))),
            "{kind:?} wrong type: {output:?}"
        );
        assert_eq!(requests, 0, "{kind:?} wrong type must not reach HTTP");
        assert_eq!(body, Value::Null, "{kind:?} wrong type");

        if kind == ProviderKind::OpenAiResponses {
            let mut model = ModelSpec::new("gpt-5");
            model.extra_params = json!({"reasoning":"turbo"});
            let (captured, requests) = capture_with_count(
                kind.clone(),
                events.clone(),
                model,
                vec![],
                "conversation",
                Some(4096),
            )
            .await;
            let (output, body, _) = captured;
            assert!(
                output
                    .iter()
                    .any(|event| matches!(event, Err(crate::Error::Config(_)))),
                "responses reasoning must be an object: {output:?}"
            );
            assert_eq!(requests, 0);
            assert_eq!(body, Value::Null);
        }
    }
}

#[tokio::test]
async fn openai_valid_extra_overrides_the_model_effort() {
    for kind in [ProviderKind::OpenAiChat, ProviderKind::OpenAiResponses] {
        let events = match kind {
            ProviderKind::OpenAiChat => chat_stop(),
            ProviderKind::OpenAiResponses => responses_completed(),
            ProviderKind::Anthropic => unreachable!("covered by the Anthropic test"),
        };
        let valid_extra = match kind {
            ProviderKind::OpenAiChat => json!({"reasoning_effort":"high","temperature":0.2}),
            ProviderKind::OpenAiResponses => {
                json!({"reasoning":{"effort":"high"},"temperature":0.2})
            }
            ProviderKind::Anthropic => unreachable!(),
        };
        let mut model = ModelSpec::new("gpt-5");
        model.reasoning.enabled = true;
        model.reasoning.effort = Some("low".into());
        model.extra_params = valid_extra;
        let (captured, requests) = capture_with_count(
            kind.clone(),
            events,
            model,
            vec![],
            "conversation",
            Some(4096),
        )
        .await;
        let (output, body, _) = captured;
        assert!(output.iter().all(Result::is_ok), "{kind:?}: {output:?}");
        assert_eq!(requests, 1);
        match kind {
            ProviderKind::OpenAiChat => {
                assert_eq!(body["reasoning_effort"], "high");
                assert_eq!(body["temperature"], 0.2);
            }
            ProviderKind::OpenAiResponses => {
                assert_eq!(body["reasoning"]["effort"], "high");
                assert_eq!(body["temperature"], 0.2);
            }
            ProviderKind::Anthropic => unreachable!(),
        }
    }
}

#[tokio::test]
async fn openai_extra_params_merge_into_the_generated_reasoning_object() {
    let mut model = ModelSpec::new("gpt-5");
    model.reasoning.enabled = true;
    model.reasoning.effort = Some("high".into());
    model.extra_params = json!({"reasoning": {"summary": "detailed"}});
    let (captured, requests) = capture_with_count(
        ProviderKind::OpenAiResponses,
        responses_completed(),
        model,
        vec![],
        "conversation",
        Some(4096),
    )
    .await;
    let (output, body, _) = captured;
    assert!(output.iter().all(Result::is_ok), "{output:?}");
    assert_eq!(requests, 1);
    assert_eq!(
        body["reasoning"],
        json!({"summary": "detailed", "effort": "high"})
    );
}

#[tokio::test]
async fn openai_null_effort_is_an_unset_not_a_config_error() {
    // Chat `reasoning_effort: Optional[ReasoningEffort]` accepts an explicit null.
    let mut model = ModelSpec::new("gpt-5");
    model.reasoning.enabled = true;
    model.reasoning.effort = Some("low".into());
    model.extra_params = json!({"reasoning_effort": null, "temperature": 0.2});
    let (captured, requests) = capture_with_count(
        ProviderKind::OpenAiChat,
        chat_stop(),
        model,
        vec![],
        "conversation",
        Some(4096),
    )
    .await;
    let (events, body, _) = captured;
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(requests, 1, "null is a valid provider value");
    assert_eq!(body["reasoning_effort"], Value::Null);
    assert_eq!(body["temperature"], 0.2);

    // Responses `reasoning: Optional[Reasoning]` accepts an explicit null.
    let mut model = ModelSpec::new("gpt-5");
    model.reasoning.enabled = true;
    model.reasoning.effort = Some("low".into());
    model.extra_params = json!({"reasoning": null, "temperature": 0.2});
    let (captured, requests) = capture_with_count(
        ProviderKind::OpenAiResponses,
        responses_completed(),
        model,
        vec![],
        "conversation",
        Some(4096),
    )
    .await;
    let (events, body, _) = captured;
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(requests, 1);
    assert_eq!(body["reasoning"], Value::Null);
    assert_eq!(body["temperature"], 0.2);

    // Responses `reasoning.effort: Optional[ReasoningEffort]` accepts null too.
    let mut model = ModelSpec::new("gpt-5");
    model.reasoning.enabled = true;
    model.reasoning.effort = Some("low".into());
    model.extra_params = json!({"reasoning": {"effort": null}});
    let (captured, requests) = capture_with_count(
        ProviderKind::OpenAiResponses,
        responses_completed(),
        model,
        vec![],
        "conversation",
        Some(4096),
    )
    .await;
    let (events, body, _) = captured;
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(requests, 1);
    assert_eq!(body["reasoning"]["effort"], Value::Null);
}

#[tokio::test]
async fn explicit_reasoning_disable_cannot_be_reenabled_by_extra_params() {
    for (kind, extra) in [
        (
            ProviderKind::OpenAiChat,
            json!({"reasoning_effort": "turbo"}),
        ),
        (ProviderKind::OpenAiChat, json!({"reasoning_effort": null})),
        (
            ProviderKind::OpenAiResponses,
            json!({"reasoning": {"effort": "turbo"}}),
        ),
        (ProviderKind::OpenAiResponses, json!({"reasoning": null})),
    ] {
        let events = match kind {
            ProviderKind::OpenAiChat => chat_stop(),
            ProviderKind::OpenAiResponses => responses_completed(),
            ProviderKind::Anthropic => unreachable!(),
        };
        let mut model = ModelSpec::new("gpt-5");
        model.reasoning.explicitly_disabled = true;
        model.extra_params = extra;
        let (captured, requests) = capture_with_count(
            kind.clone(),
            events,
            model,
            vec![],
            "conversation",
            Some(4096),
        )
        .await;
        let (output, body, _) = captured;
        assert!(output.iter().all(Result::is_ok), "{kind:?}: {output:?}");
        assert_eq!(requests, 1, "{kind:?}: disable still sends a request");
        match kind {
            ProviderKind::OpenAiChat => assert!(
                body.get("reasoning_effort").is_none(),
                "extra must not re-enable a disabled reasoning axis: {body}"
            ),
            ProviderKind::OpenAiResponses => assert!(
                body.get("reasoning").is_none(),
                "extra must not re-enable a disabled reasoning axis: {body}"
            ),
            ProviderKind::Anthropic => unreachable!(),
        }
    }
}

#[tokio::test]
async fn valid_extra_can_override_an_invalid_model_effort() {
    for kind in [ProviderKind::OpenAiChat, ProviderKind::OpenAiResponses] {
        let events = match kind {
            ProviderKind::OpenAiChat => chat_stop(),
            ProviderKind::OpenAiResponses => responses_completed(),
            ProviderKind::Anthropic => unreachable!("covered by the Anthropic test"),
        };
        let valid_extra = match kind {
            ProviderKind::OpenAiChat => json!({"reasoning_effort":"high"}),
            ProviderKind::OpenAiResponses => json!({"reasoning":{"effort":"high"}}),
            ProviderKind::Anthropic => unreachable!(),
        };
        let mut model = ModelSpec::new("gpt-5");
        model.reasoning.enabled = true;
        // `turbo` would fail on its own, but the final request body is valid.
        model.reasoning.effort = Some("turbo".into());
        model.extra_params = valid_extra;
        let (captured, requests) = capture_with_count(
            kind.clone(),
            events,
            model,
            vec![],
            "conversation",
            Some(4096),
        )
        .await;
        let (output, body, _) = captured;
        assert!(output.iter().all(Result::is_ok), "{kind:?}: {output:?}");
        assert_eq!(requests, 1);
        match kind {
            ProviderKind::OpenAiChat => assert_eq!(body["reasoning_effort"], "high"),
            ProviderKind::OpenAiResponses => assert_eq!(body["reasoning"]["effort"], "high"),
            ProviderKind::Anthropic => unreachable!(),
        }
    }
}

#[tokio::test]
async fn saved_effort_reaches_the_provider_after_two_configure_passes() {
    let input: crate::model::ModelConfigInput = serde_json::from_value(json!({
        "display_name": "test",
        "type": "openai",
        "base_url": "https://example.invalid",
        "api_key": "test",
        "tooltip_data": "test",
        "model_id": "gpt-5",
        "default_context": null,
        "default_effort": "high",
        "effort_options": ["low", "high"],
        "context_options": ["200k"],
        "openai_endpoint": "",
        "context_window_tokens": null,
        "max_completion_tokens": null,
        "anthropic_max_tokens": null,
        "thinking_budget_tokens": null
    }))
    .unwrap();
    let normalized = crate::model::normalize_model_input(&input).unwrap();
    let config = crate::model::ModelConfig {
        model_type: normalized.model_type,
        effort_options: normalized.effort_options,
        default_effort: normalized.default_effort,
        ..Default::default()
    };
    for kind in [ProviderKind::OpenAiChat, ProviderKind::OpenAiResponses] {
        let events = match kind {
            ProviderKind::OpenAiChat => chat_stop(),
            ProviderKind::OpenAiResponses => responses_completed(),
            ProviderKind::Anthropic => unreachable!("covered by the Anthropic test"),
        };
        let mut model = ModelSpec::new("gpt-5");
        // prepare pass and router pass, same rule, same result.
        config.configure(&mut model);
        config.configure(&mut model);
        assert_eq!(model.reasoning.effort.as_deref(), Some("high"));
        let (captured, requests) = capture_with_count(
            kind.clone(),
            events,
            model,
            vec![],
            "conversation",
            Some(4096),
        )
        .await;
        let (events, body, _) = captured;
        assert!(events.iter().all(Result::is_ok), "{kind:?}: {events:?}");
        assert_eq!(requests, 1);
        match kind {
            ProviderKind::OpenAiChat => assert_eq!(body["reasoning_effort"], "high"),
            ProviderKind::OpenAiResponses => assert_eq!(body["reasoning"]["effort"], "high"),
            ProviderKind::Anthropic => unreachable!(),
        }
    }
}

#[tokio::test]
async fn saved_out_of_axis_effort_falls_back_before_provider() {
    let input: crate::model::ModelConfigInput = serde_json::from_value(json!({
        "display_name": "test",
        "type": "openai",
        "base_url": "https://example.invalid",
        "api_key": "test",
        "tooltip_data": "test",
        "model_id": "gpt-5",
        "default_context": null,
        "default_effort": "max",
        "effort_options": ["low", "high"],
        "context_options": ["200k"],
        "openai_endpoint": "",
        "context_window_tokens": null,
        "max_completion_tokens": null,
        "anthropic_max_tokens": null,
        "thinking_budget_tokens": null
    }))
    .unwrap();
    let normalized = crate::model::normalize_model_input(&input).unwrap();
    assert_eq!(normalized.default_effort.as_deref(), Some("low"));
    let config = crate::model::ModelConfig {
        model_type: normalized.model_type,
        effort_options: normalized.effort_options,
        default_effort: normalized.default_effort,
        ..Default::default()
    };
    for kind in [ProviderKind::OpenAiChat, ProviderKind::OpenAiResponses] {
        let events = match kind {
            ProviderKind::OpenAiChat => chat_stop(),
            ProviderKind::OpenAiResponses => responses_completed(),
            ProviderKind::Anthropic => unreachable!("covered by the Anthropic test"),
        };
        let mut model = ModelSpec::new("gpt-5");
        config.configure(&mut model);
        config.configure(&mut model);
        assert_eq!(model.reasoning.effort.as_deref(), Some("low"));
        let (captured, requests) = capture_with_count(
            kind.clone(),
            events,
            model,
            vec![],
            "conversation",
            Some(4096),
        )
        .await;
        let (events, body, _) = captured;
        assert!(events.iter().all(Result::is_ok), "{kind:?}: {events:?}");
        assert_eq!(requests, 1);
        match kind {
            ProviderKind::OpenAiChat => assert_eq!(body["reasoning_effort"], "low"),
            ProviderKind::OpenAiResponses => assert_eq!(body["reasoning"]["effort"], "low"),
            ProviderKind::Anthropic => unreachable!(),
        }
    }
}

#[tokio::test]
async fn anthropic_fast_mode_sets_speed_and_the_beta_header() {
    let mut model = ModelSpec::new("claude");
    model.latency = ModelLatency::Fast;
    let (events, body, headers) = capture(
        ProviderKind::Anthropic,
        anthropic_tail(),
        model,
        vec![],
        "conversation",
        Some(4096),
    )
    .await;
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(body["speed"], "fast");
    assert_eq!(
        headers.get("anthropic-beta").unwrap(),
        "fast-mode-2026-02-01"
    );
    // An explicit standard choice cannot be resurrected by saved extra params.
    let mut standard = ModelSpec::new("claude");
    standard.extra_params = json!({"speed":"fast"});
    let (_, body, headers) = capture(
        ProviderKind::Anthropic,
        anthropic_tail(),
        standard,
        vec![],
        "conversation",
        Some(4096),
    )
    .await;
    assert!(body.get("speed").is_none(), "{body}");
    assert!(headers.get("anthropic-beta").is_none());
}

#[tokio::test]
async fn anthropic_thinking_budget_from_extra_params_cannot_exceed_max_tokens() {
    let mut model = ModelSpec::new("claude");
    model.reasoning.enabled = true;
    model.extra_params = json!({"thinking":{"type":"enabled","budget_tokens":8192}});
    let (events, body, _) = capture(
        ProviderKind::Anthropic,
        anthropic_tail(),
        model,
        vec![],
        "conversation",
        Some(4096),
    )
    .await;
    assert!(events
        .iter()
        .any(|event| matches!(event, Err(crate::Error::Config(_)))));
    assert_eq!(body, Value::Null, "budget over max must fail before HTTP");
    // The documented minimum also holds when the budget comes from extras.
    let mut too_small = ModelSpec::new("claude");
    too_small.reasoning.enabled = true;
    too_small.extra_params = json!({"thinking":{"type":"enabled","budget_tokens":1024}});
    let (events, body, _) = capture(
        ProviderKind::Anthropic,
        anthropic_tail(),
        too_small,
        vec![],
        "conversation",
        Some(4096),
    )
    .await;
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(body["thinking"]["budget_tokens"], 1024);
}

#[tokio::test]
async fn anthropic_stream_endings_distinguish_length_from_failure() {
    // Truncation is a length signal, not a protocol error.
    let (events, _, _) = capture(
        ProviderKind::Anthropic,
        vec![
            json!({"type":"message_delta","delta":{"stop_reason":"max_tokens"}}),
            json!({"type":"message_stop"}),
        ],
        ModelSpec::new("claude"),
        vec![],
        "conversation",
        Some(4096),
    )
    .await;
    assert!(events
        .iter()
        .any(|event| matches!(event, Ok(ModelEvent::Done(FinishReason::Length)))));
    // A context-window stop is a provider failure, never a length finish that
    // would authorize an automatic continuation.
    let (events, _, _) = capture(
        ProviderKind::Anthropic,
        vec![
            json!({"type":"message_delta","delta":{"stop_reason":"model_context_window_exceeded"}}),
        ],
        ModelSpec::new("claude"),
        vec![],
        "conversation",
        Some(4096),
    )
    .await;
    assert!(events
        .iter()
        .any(|event| matches!(event, Err(crate::Error::Provider(_)))));
    assert!(!events
        .iter()
        .any(|event| matches!(event, Ok(ModelEvent::Done(_)))));
    // EOF without message_stop is an explicit failure, not a completed turn.
    let (events, _, _) = capture(
        ProviderKind::Anthropic,
        vec![json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":"partial"}})],
        ModelSpec::new("claude"),
        vec![],
        "conversation",
        Some(4096),
    )
    .await;
    assert!(events
        .iter()
        .any(|event| matches!(event, Err(crate::Error::Provider(message)) if message.contains("without message_stop"))));
    assert!(!events
        .iter()
        .any(|event| matches!(event, Ok(ModelEvent::Done(_)))));
}

fn tool_result(parts: Vec<ToolResultPart>) -> ToolResultContent {
    let mut result = ToolResultContent {
        call_id: "call-1".into(),
        name: "Screenshot".into(),
        parts,
        is_error: false,
        provider_parts: Vec::new(),
    };
    result.provider_parts = result
        .parts
        .iter()
        .filter_map(|part| match part {
            ToolResultPart::Text { text } => Some(ContentPart::Text { text: text.clone() }),
            ToolResultPart::Image { image } => match image {
                ToolResultImage::Data { data, mime_type } => Some(ContentPart::Image {
                    mime_type: mime_type.clone(),
                    data: data.clone(),
                }),
                ToolResultImage::Blob { .. } => None,
            },
        })
        .collect();
    result
}

fn call_round(result: ToolResultContent) -> Vec<ProjectedMessage> {
    vec![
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
                calls: vec![ToolCallContent {
                    raw_arguments: None,
                    index: 0,
                    call_id: "call-1".into(),
                    name: "Screenshot".into(),
                    arguments: json!({}),
                }],
                replay_state: None,
            },
        },
        ProjectedMessage {
            message_id: "tool".into(),
            role: Role::Tool,
            content: ProjectedContent::ToolResult(result),
        },
    ]
}

#[tokio::test]
async fn chat_tool_images_move_to_a_following_user_message() {
    let image = ToolResultPart::image_data(vec![1, 2, 3], "image/png");
    for (parts, expected_text) in [
        (
            vec![ToolResultPart::text("screenshot"), image.clone()],
            "screenshot",
        ),
        (vec![image.clone()], ""),
    ] {
        let (events, body, _) = capture(
            ProviderKind::OpenAiChat,
            chat_stop(),
            ModelSpec::new("model"),
            call_round(tool_result(parts)),
            "conversation",
            Some(4096),
        )
        .await;
        assert!(events.iter().all(Result::is_ok), "{events:?}");
        let messages = body["messages"].as_array().unwrap();
        // A Chat tool message is text-only: the image must not be nested in it.
        let tool = &messages[1];
        assert_eq!(tool["role"], "tool");
        assert_eq!(tool["tool_call_id"], "call-1");
        assert_eq!(tool["content"], expected_text);
        assert!(tool.get("content").and_then(Value::as_array).is_none());
        // The image is visible to the model as an ordinary user image part.
        let user = &messages[2];
        assert_eq!(user["role"], "user");
        assert_eq!(user["content"][0]["type"], "image_url");
        assert_eq!(
            user["content"][0]["image_url"]["url"],
            "data:image/png;base64,AQID"
        );
    }
}

#[tokio::test]
async fn responses_tool_output_carries_images_as_input_image_parts() {
    let result = tool_result(vec![
        ToolResultPart::text("screenshot"),
        ToolResultPart::image_data(vec![1, 2, 3], "image/png"),
    ]);
    let (events, body, _) = capture(
        ProviderKind::OpenAiResponses,
        responses_completed(),
        ModelSpec::new("model"),
        call_round(result),
        "conversation",
        Some(4096),
    )
    .await;
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(
        body["input"][1],
        json!({
            "type": "function_call_output",
            "call_id": "call-1",
            "output": [
                {"type": "input_text", "text": "screenshot"},
                {
                    "type": "input_image",
                    "detail": "auto",
                    "image_url": "data:image/png;base64,AQID",
                },
            ],
        })
    );
}

#[tokio::test]
async fn responses_failed_event_is_a_terminal_provider_error() {
    let (events, _, _) = capture(
        ProviderKind::OpenAiResponses,
        vec![json!({"type":"response.failed","response":{"error":{"message":"boom"}}})],
        ModelSpec::new("model"),
        vec![],
        "conversation",
        Some(4096),
    )
    .await;
    assert!(events.iter().any(
        |event| matches!(event, Err(crate::Error::Provider(message)) if message.contains("boom"))
    ));
    assert!(!events
        .iter()
        .any(|event| matches!(event, Ok(ModelEvent::Done(_)))));
}

#[tokio::test]
async fn chat_tool_delta_without_index_is_a_protocol_error() {
    let (events, _, _) = capture(
        ProviderKind::OpenAiChat,
        vec![json!({"choices":[{"delta":{"tool_calls":[{"id":"call","function":{"name":"Read","arguments":"{}"}}]}}]})],
        ModelSpec::new("model"),
        vec![],
        "conversation",
        Some(4096),
    )
    .await;
    assert!(events
        .iter()
        .any(|event| matches!(event, Err(crate::Error::Protocol(_)))));
    assert!(!events
        .iter()
        .any(|event| matches!(event, Ok(ModelEvent::Done(_)))));
}

#[tokio::test]
async fn anthropic_tool_results_keep_the_committed_error_flag() {
    let mut result = tool_result(vec![ToolResultPart::text("Command failed")]);
    result.is_error = true;
    result.provider_parts = vec![ContentPart::Text {
        text: "Command failed".into(),
    }];
    let (events, body, _) = capture(
        ProviderKind::Anthropic,
        anthropic_tail(),
        ModelSpec::new("claude"),
        call_round(result),
        "conversation",
        Some(4096),
    )
    .await;
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    let tool_result = &body["messages"][1]["content"][0];
    assert_eq!(tool_result["type"], "tool_result");
    assert_eq!(tool_result["is_error"], true);
}

#[tokio::test]
async fn chat_content_filter_is_a_refusal_not_a_retryable_stop() {
    let (events, _, _) = capture(
        ProviderKind::OpenAiChat,
        vec![json!({"choices":[{"delta":{},"finish_reason":"content_filter"}]})],
        ModelSpec::new("model"),
        vec![],
        "conversation",
        Some(4096),
    )
    .await;
    assert!(events
        .iter()
        .any(|event| matches!(event, Err(crate::Error::ProviderRefusal(_)))));
    assert!(!events
        .iter()
        .any(|event| matches!(event, Ok(ModelEvent::Done(_)))));
}

fn chat_usage_payload() -> Value {
    json!({
        "prompt_tokens": 11,
        "completion_tokens": 2,
        "total_tokens": 13,
        "prompt_tokens_details": {"cached_tokens": 3, "cache_write_tokens": 5},
        "completion_tokens_details": {"reasoning_tokens": 1},
    })
}

fn chat_usage() -> Usage {
    Usage {
        input_tokens: Some(11),
        context_input_tokens: Some(11),
        output_tokens: Some(2),
        total_tokens: Some(13),
        cache_read_tokens: Some(3),
        cache_write_tokens: Some(5),
        reasoning_tokens: Some(1),
    }
}

fn chat_usage_events(events: &[crate::Result<ModelEvent>]) -> Vec<Usage> {
    events
        .iter()
        .filter_map(|event| match event {
            Ok(ModelEvent::Usage(usage)) => Some(*usage),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn chat_content_filter_preserves_captured_usage_exactly_once() {
    // Usage on the content-filter chunk itself must be emitted before the refusal.
    let (events, _, _) = capture(
        ProviderKind::OpenAiChat,
        vec![json!({
            "choices":[{"delta":{},"finish_reason":"content_filter"}],
            "usage": chat_usage_payload(),
        })],
        ModelSpec::new("model"),
        vec![],
        "conversation",
        Some(4096),
    )
    .await;
    assert_eq!(chat_usage_events(&events), vec![chat_usage()], "{events:?}");
    let usage = events
        .iter()
        .position(|event| matches!(event, Ok(ModelEvent::Usage(_))));
    let refusal = events
        .iter()
        .position(|event| matches!(event, Err(crate::Error::ProviderRefusal(_))));
    assert!(
        matches!((usage, refusal), (Some(usage), Some(refusal)) if usage < refusal),
        "{events:?}"
    );
    assert_eq!(refusal, Some(events.len() - 1), "{events:?}");
    assert!(!events
        .iter()
        .any(|event| matches!(event, Ok(ModelEvent::Done(_)))));

    // Usage captured from an earlier chunk must also survive the later refusal.
    let (events, _, _) = capture(
        ProviderKind::OpenAiChat,
        vec![
            json!({
                "choices":[{"delta":{"content":"partial"}}],
                "usage": chat_usage_payload(),
            }),
            json!({"choices":[{"delta":{},"finish_reason":"content_filter"}]}),
        ],
        ModelSpec::new("model"),
        vec![],
        "conversation",
        Some(4096),
    )
    .await;
    assert_eq!(chat_usage_events(&events), vec![chat_usage()], "{events:?}");
    assert!(matches!(
        events.last(),
        Some(Err(crate::Error::ProviderRefusal(_)))
    ));
    assert!(!events
        .iter()
        .any(|event| matches!(event, Ok(ModelEvent::Done(_)))));

    // A refusal without usage must not fabricate a usage event.
    let (events, _, _) = capture(
        ProviderKind::OpenAiChat,
        vec![json!({"choices":[{"delta":{},"finish_reason":"content_filter"}]})],
        ModelSpec::new("model"),
        vec![],
        "conversation",
        Some(4096),
    )
    .await;
    assert!(chat_usage_events(&events).is_empty(), "{events:?}");
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, Err(crate::Error::ProviderRefusal(_))))
            .count(),
        1
    );
    assert!(matches!(
        events.last(),
        Some(Err(crate::Error::ProviderRefusal(_)))
    ));
}

#[tokio::test]
async fn chat_normal_finish_still_emits_usage_exactly_once() {
    let (events, _, _) = capture(
        ProviderKind::OpenAiChat,
        vec![
            json!({"choices":[{"delta":{"content":"done"}}]}),
            json!({
                "choices":[{"delta":{},"finish_reason":"stop"}],
                "usage": chat_usage_payload(),
            }),
        ],
        ModelSpec::new("model"),
        vec![],
        "conversation",
        Some(4096),
    )
    .await;
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(chat_usage_events(&events), vec![chat_usage()], "{events:?}");
    let usage = events
        .iter()
        .position(|event| matches!(event, Ok(ModelEvent::Usage(_))));
    let done = events
        .iter()
        .position(|event| matches!(event, Ok(ModelEvent::Done(FinishReason::Stop))));
    assert!(
        matches!((usage, done), (Some(usage), Some(done)) if usage < done),
        "{events:?}"
    );
    assert_eq!(events.len(), done.map_or(0, |done| done + 1), "{events:?}");
}

#[tokio::test]
async fn responses_usage_reports_cache_write_tokens_and_is_stateless() {
    let (events, body, _) = capture(
        ProviderKind::OpenAiResponses,
        vec![json!({
            "type": "response.completed",
            "response": {"usage": {
                "input_tokens": 11,
                "output_tokens": 2,
                "total_tokens": 13,
                "input_tokens_details": {"cached_tokens": 3, "cache_write_tokens": 5},
                "output_tokens_details": {"reasoning_tokens": 1}
            }}
        })],
        ModelSpec::new("gpt-5"),
        vec![],
        "conversation",
        Some(4096),
    )
    .await;
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(
        body["store"], false,
        "encrypted reasoning replay is the stateless Responses mode"
    );
    let usage = chat_usage_events(&events);
    assert_eq!(
        usage,
        vec![Usage {
            input_tokens: Some(11),
            context_input_tokens: Some(11),
            output_tokens: Some(2),
            total_tokens: Some(13),
            cache_read_tokens: Some(3),
            cache_write_tokens: Some(5),
            reasoning_tokens: Some(1),
        }],
        "{events:?}"
    );
}

#[tokio::test]
async fn prompt_cache_key_is_scoped_to_the_openai_conversation() {
    for kind in [ProviderKind::OpenAiChat, ProviderKind::OpenAiResponses] {
        let events = match kind {
            ProviderKind::OpenAiChat => chat_stop(),
            ProviderKind::OpenAiResponses => responses_completed(),
            ProviderKind::Anthropic => unreachable!("covered by the Anthropic tests"),
        };
        let (_, first, _) = capture(
            kind.clone(),
            events.clone(),
            ModelSpec::new("gpt-5"),
            vec![],
            "conversation-a",
            Some(4096),
        )
        .await;
        let (_, second, _) = capture(
            kind.clone(),
            events.clone(),
            ModelSpec::new("gpt-5"),
            vec![],
            "conversation-b",
            Some(4096),
        )
        .await;
        assert_eq!(first["prompt_cache_key"], "conversation-a");
        assert_eq!(second["prompt_cache_key"], "conversation-b");
        // Non-OpenAI-compatible model names never receive an OpenAI cache key.
        let (_, foreign, _) = capture(
            kind,
            events,
            ModelSpec::new("deepseek-chat"),
            vec![],
            "conversation-a",
            Some(4096),
        )
        .await;
        assert!(foreign.get("prompt_cache_key").is_none(), "{foreign}");
    }
}

#[tokio::test]
async fn openai_fast_tier_uses_the_documented_service_tier() {
    for kind in [ProviderKind::OpenAiChat, ProviderKind::OpenAiResponses] {
        let mut model = ModelSpec::new("gpt-5");
        model.latency = ModelLatency::Fast;
        let events = match kind {
            ProviderKind::OpenAiChat => chat_stop(),
            ProviderKind::OpenAiResponses => responses_completed(),
            ProviderKind::Anthropic => unreachable!("covered by the Anthropic tests"),
        };
        let (_, body, _) = capture(kind, events, model, vec![], "conversation", Some(4096)).await;
        assert_eq!(body["service_tier"], "fast");
    }
}

#[tokio::test]
async fn anthropic_uses_the_documented_version_and_custom_headers_win() {
    let mut model = ModelSpec::new("claude");
    model.latency = ModelLatency::Fast;

    let (events, _, headers) = capture_with_headers(
        ProviderKind::Anthropic,
        anthropic_tail(),
        model.clone(),
        &[],
    )
    .await;
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(headers["anthropic-version"], "2026-10-21");
    assert_eq!(
        headers["anthropic-beta"], "fast-mode-2026-02-01",
        "fast mode keeps its documented beta header"
    );

    let (events, _, headers) = capture_with_headers(
        ProviderKind::Anthropic,
        anthropic_tail(),
        model,
        &[
            ("anthropic-version", "2099-01-01"),
            ("anthropic-beta", "custom-beta"),
        ],
    )
    .await;
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(
        headers["anthropic-version"], "2099-01-01",
        "an explicit custom header keeps its priority"
    );
    assert_eq!(headers["anthropic-beta"], "custom-beta");
}
