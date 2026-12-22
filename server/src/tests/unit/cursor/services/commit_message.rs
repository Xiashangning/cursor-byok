use super::*;

#[test]
fn invocation_uses_saved_identity_and_independent_parameters() {
    let settings = CommitSettings {
        model_id: "1234abcd".into(),
        parameters: crate::model::SelectionParameters {
            context: Some("1m".into()),
            reasoning: Some("low".into()),
            fast: Some(true),
        },
        ..Default::default()
    };
    let invocation = build_invocation(&settings, &settings.model_id, "diff".into());
    assert_eq!(invocation.request.model.model_id, "1234abcd");
    assert_eq!(
        invocation.request.model.context_window_tokens,
        Some(1_000_000)
    );
    assert_eq!(
        invocation.request.model.reasoning.effort.as_deref(),
        Some("low")
    );
    assert_eq!(
        invocation.request.model.latency,
        crate::model::ModelLatency::Fast
    );
}

#[test]
fn invocation_leaves_output_budget_to_the_configured_provider() {
    let settings = CommitSettings {
        model_id: "local".into(),
        ..Default::default()
    };
    let invocation = build_invocation(&settings, "local", "diff".into());
    assert_eq!(invocation.request.model.max_output_tokens, None);
}

#[test]
fn explicit_context_truncates_fields_before_serializing_json() {
    let context = ai::ExplicitContext {
        context: "\"\\😀".repeat(20_000),
        repo_context: Some("repository".repeat(20_000)),
        rules: Vec::new(),
        mode_specific_context: None,
        mcp_instructions: Vec::new(),
    };
    let encoded = explicit_context_json(&context);
    let decoded: serde_json::Value = serde_json::from_str(&encoded).expect("complete JSON object");
    let values = decoded
        .as_object()
        .unwrap()
        .values()
        .map(|v| v.as_str().unwrap())
        .collect::<Vec<_>>();
    assert!(
        encoded.len() <= 20_000,
        "the entire escaped JSON must fit: {} bytes",
        encoded.len()
    );
    assert!(values.iter().map(|v| v.chars().count()).sum::<usize>() <= 20_000);
    assert!(decoded["repo_context"]
        .as_str()
        .unwrap()
        .starts_with("repository"));
    assert!(decoded["repo_context"]
        .as_str()
        .unwrap()
        .ends_with("[truncated]"));
    assert!(decoded["context"].as_str().unwrap().starts_with("\"\\😀"));
}

#[test]
fn previous_commit_messages_have_single_and_total_character_limits() {
    let previous = truncate_previous_commits(&vec!["😀".repeat(20_000); 12], 12);
    assert_eq!(previous.len(), 4);
    assert!(previous.iter().all(|v| v.chars().count() <= 1_000));
    assert_eq!(previous.join("\n").chars().count(), 4_000);
}

struct ScriptedProvider {
    events: Vec<ModelEvent>,
    wait_after_events: bool,
    token: std::sync::Mutex<Option<CancellationToken>>,
}

impl Provider for ScriptedProvider {
    fn stream(
        &self,
        _: ModelInvocation,
        cancellation: CancellationToken,
    ) -> crate::provider::ProviderStream {
        *self.token.lock().unwrap() = Some(cancellation);
        let events = futures_util::stream::iter(self.events.clone().into_iter().map(Ok));
        if self.wait_after_events {
            Box::pin(events.chain(futures_util::stream::pending()))
        } else {
            Box::pin(events)
        }
    }
}

async fn scripted_generation(
    events: Vec<ModelEvent>,
    wait_after_events: bool,
) -> (Result<String>, Arc<ScriptedProvider>) {
    let provider = Arc::new(ScriptedProvider {
        events,
        wait_after_events,
        token: Default::default(),
    });
    let settings = CommitSettings::default();
    let invocation = build_invocation(&settings, "local", "diff".into());
    let timeout = wait_after_events.then_some(Duration::from_millis(800));
    let result = tokio::time::timeout(
        Duration::from_secs(2),
        generate(provider.clone(), invocation, timeout),
    )
    .await
    .expect("Commit's own deadline must terminate the stream");
    (result, provider)
}

#[tokio::test]
async fn deadline_never_returns_partial_commit_as_success_and_cancels_provider() {
    let (result, provider) =
        scripted_generation(vec![ModelEvent::TextDelta("feat: unfinished".into())], true).await;
    assert!(result.unwrap_err().to_string().contains("timed out"));
    assert!(provider
        .token
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .is_cancelled());
}

#[tokio::test]
async fn eof_without_done_is_an_error_and_cancels_the_provider() {
    let (result, provider) =
        scripted_generation(vec![ModelEvent::TextDelta("partial".into())], false).await;
    assert!(result.unwrap_err().to_string().contains("without Done"));
    assert!(provider
        .token
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .is_cancelled());
}

#[tokio::test]
async fn dropping_generation_cancels_its_provider_without_waiting_for_the_deadline() {
    let provider = Arc::new(ScriptedProvider {
        events: vec![ModelEvent::TextDelta("partial".into())],
        wait_after_events: true,
        token: Default::default(),
    });
    let invocation = build_invocation(&CommitSettings::default(), "local", "diff".into());
    let mut generation = Box::pin(generate(provider.clone(), invocation, None));
    assert!(matches!(
        futures_util::poll!(generation.as_mut()),
        std::task::Poll::Pending
    ));
    let token = provider
        .token
        .lock()
        .unwrap()
        .clone()
        .expect("provider was polled");
    assert!(!token.is_cancelled());
    drop(generation);
    assert!(token.is_cancelled());
}

#[tokio::test]
async fn only_normal_stop_completes_commit_generation() {
    for finish in [
        crate::provider::FinishReason::Length,
        crate::provider::FinishReason::ToolUse,
    ] {
        let (result, _) = scripted_generation(
            vec![
                ModelEvent::TextDelta("partial".into()),
                ModelEvent::Done(finish),
            ],
            false,
        )
        .await;
        assert!(result.is_err(), "{finish:?} is not a complete commit");
    }
    let (result, _) = scripted_generation(
        vec![
            ModelEvent::TextDelta("feat: complete".into()),
            ModelEvent::Done(crate::provider::FinishReason::Stop),
        ],
        false,
    )
    .await;
    assert_eq!(result.unwrap(), "feat: complete");
}

#[test]
fn tiny_text_budgets_have_a_visible_truncation_marker() {
    for limit in [1, 2, 13] {
        let value = truncate_text("long input requiring truncation", limit);
        assert_eq!(value, "…");
        assert!(value.chars().count() <= limit);
    }
}

#[tokio::test]
async fn zero_deadline_is_an_explicit_invalid_connect_argument() {
    let provider = Arc::new(ScriptedProvider {
        events: vec![],
        wait_after_events: false,
        token: Default::default(),
    });
    let invocation = build_invocation(&CommitSettings::default(), "local", "diff".into());
    let result = generate(provider.clone(), invocation, Some(Duration::ZERO)).await;
    assert!(matches!(result, Err(Error::Protocol(_))));
    assert!(
        provider.token.lock().unwrap().is_none(),
        "invalid input must not start a provider"
    );
}

#[tokio::test]
async fn empty_stop_is_rejected_and_provider_errors_are_preserved() {
    let (result, _) = scripted_generation(
        vec![ModelEvent::Done(crate::provider::FinishReason::Stop)],
        false,
    )
    .await;
    assert!(result.unwrap_err().to_string().contains("empty"));
    struct Failing;
    impl Provider for Failing {
        fn stream(
            &self,
            _: ModelInvocation,
            _: CancellationToken,
        ) -> crate::provider::ProviderStream {
            Box::pin(futures_util::stream::iter([Err(Error::Provider(
                "precise upstream failure".into(),
            ))]))
        }
    }
    let result = generate(
        Arc::new(Failing),
        build_invocation(&CommitSettings::default(), "local", "diff".into()),
        None,
    )
    .await;
    assert_eq!(
        result.unwrap_err().to_string(),
        "provider error: precise upstream failure"
    );
}

#[tokio::test]
async fn zero_timeout_header_is_rejected_before_model_resolution() {
    use axum::response::IntoResponse;
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    let provider = Arc::new(ScriptedProvider {
        events: vec![],
        wait_after_events: false,
        token: Default::default(),
    });
    let registry = TransportRegistry::test_new(store.clone(), provider.clone());
    for value in ["0", "-1", "abc", "10000000000"] {
        let request = Request::post("/aiserver.v1.AiService/WriteGitCommitMessage")
            .header("connect-timeout-ms", value)
            .body(Body::empty())
            .unwrap();
        let error = generate_local(&registry, request, CommitSettings::default())
            .await
            .unwrap_err();
        assert_eq!(
            error.into_response().status(),
            StatusCode::BAD_REQUEST,
            "{value}"
        );
        assert!(provider.token.lock().unwrap().is_none());
    }
    registry.shutdown().await.unwrap();
    store.pool.close().await;
}

#[tokio::test]
async fn custom_model_with_missing_endpoint_fields_fails_closed() {
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    let input: crate::model::ModelConfigInput = serde_json::from_value(serde_json::json!({
        "display_name": "Commit endpoint",
        "base_url": "https://commit.example/v1",
        "api_key": "key",
        "tooltip_data": "Commit endpoint",
        "model_id": "commit-model"
    }))
    .unwrap();
    let model = crate::model_catalog::test_support::create_model(&store, &input)
        .await
        .unwrap();
    let registry = TransportRegistry::test_new(
        store.clone(),
        Arc::new(ScriptedProvider {
            events: vec![],
            wait_after_events: false,
            token: Default::default(),
        }),
    );
    for model_id in ["", "official-cursor-model"] {
        let error = ensure_configured_model(&registry, model_id)
            .await
            .unwrap_err();
        assert!(matches!(error, Error::Config(_)), "{error}");
    }
    for (column, expected) in [("base_url", "base URL"), ("api_key", "API key")] {
        sqlx::query(&format!(
            "UPDATE model_configs SET {column} = '' WHERE model_hash = ?"
        ))
        .bind(&model.model_hash)
        .execute(store.pool())
        .await
        .unwrap();
        let error = ensure_configured_model(&registry, &model.model_hash)
            .await
            .unwrap_err();
        assert!(
            matches!(&error, Error::Config(message) if message.contains(expected)),
            "{error}"
        );
        sqlx::query(&format!(
            "UPDATE model_configs SET {column} = ? WHERE model_hash = ?"
        ))
        .bind(if column == "base_url" {
            "https://commit.example/v1"
        } else {
            "key"
        })
        .bind(&model.model_hash)
        .execute(store.pool())
        .await
        .unwrap();
    }
    registry.shutdown().await.unwrap();
    store.pool().close().await;
}

/// A plugin model is a `custom` destination: the request path resolves it from
/// the transport's configured plugin directory, not from the built-in table.
/// Without a configured plugin directory the same id must fail closed instead of
/// falling back to direct.
#[tokio::test]
async fn a_plugin_model_resolves_only_through_the_configured_plugin_directory() {
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    let plugin_id =
        crate::model::ModelDirectory::plugin_model_id("dev.i5", "openai", "upstream-model");
    // No plugin registry attached: the id cannot be resolved, and that is a
    // refusal, not a silent `direct` fallback.
    let registry = TransportRegistry::test_new(
        store.clone(),
        Arc::new(ScriptedProvider {
            events: vec![],
            wait_after_events: false,
            token: Default::default(),
        }),
    );
    let error = ensure_configured_model(&registry, &plugin_id)
        .await
        .expect_err("a plugin id without a plugin directory cannot be resolved");
    assert!(matches!(error, Error::Config(_)), "{error}");
    assert!(
        error.to_string().contains("not configured or is disabled"),
        "{error}"
    );
    registry.shutdown().await.unwrap();
    store.pool().close().await;
}

#[test]
fn mode_is_the_only_destination_signal() {
    assert!(CommitSettings::default().is_direct());
    assert!(
        CommitSettings {
            model_id: "abc".into(),
            ..CommitSettings::default()
        }
        .is_direct(),
        "a non-empty model id must not imply a custom destination"
    );
    assert!(!CommitSettings {
        mode: crate::store::CommitMode::Custom,
        ..CommitSettings::default()
    }
    .is_direct());
}

#[test]
fn truncation_limits_apply_per_diff_and_in_total() {
    let diffs = vec!["a".repeat(20_000), "b".repeat(20_000), "c".repeat(20_000)];
    let truncated = truncate_diffs(&diffs, DIFF_TOTAL_LIMIT, DIFF_SINGLE_LIMIT);
    assert_eq!(truncated.len(), 3);
    let total: usize = truncated.iter().map(|diff| diff.chars().count()).sum();
    assert_eq!(total, 40_000);
    assert_eq!(
        truncated
            .iter()
            .map(|diff| diff.chars().count())
            .collect::<Vec<_>>(),
        [16_000, 16_000, 8_000]
    );
    assert!(truncated
        .iter()
        .all(|diff| diff.ends_with("\n...[truncated]")));
}
