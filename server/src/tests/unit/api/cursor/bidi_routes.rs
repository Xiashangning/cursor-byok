use super::*;
use crate::cursor::transport::TransportRoute;
use crate::{
    model::{ModelConfigInput, ModelInvocation, OPENAI_CHAT_ENDPOINT},
    provider::{Provider, ProviderStream},
    store::Store,
};
use tokio_util::sync::CancellationToken;

struct NoProvider;
impl Provider for NoProvider {
    fn stream(&self, _: ModelInvocation, _: CancellationToken) -> ProviderStream {
        panic!("route resolution must not call the provider")
    }
}

fn model_input(model_id: &str) -> ModelConfigInput {
    ModelConfigInput {
        sort_order: 0,
        display_name: "Test Model".into(),
        group_name: None,
        base_url: "https://example.com/v1/chat/completions".into(),
        use_full_url: true,
        api_key: "test-key".into(),
        tooltip_data: model_id.into(),
        model_id: model_id.into(),
        fast_model_id: String::new(),
        default_context: None,
        default_effort: None,
        effort_options: Vec::new(),
        context_options: Vec::new(),
        openai_endpoint: OPENAI_CHAT_ENDPOINT.into(),
        openai_extra_params_enabled: false,
        openai_extra_params: serde_json::json!({}),
        custom_headers_enabled: false,
        custom_headers: serde_json::json!({}),
        context_window_tokens: None,
        max_completion_tokens: None,
        supports_images: false,
    }
}

fn model_input_with_variant_axes() -> ModelConfigInput {
    let mut input = model_input("upstream-model");
    input.context_options = vec!["1m".into()];
    input.effort_options = vec!["low".into()];
    input
}

async fn setup() -> (tempfile::TempDir, Store, TransportRegistry, String) {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("routes.db").display()
    ))
    .await
    .unwrap();
    let model =
        crate::model_catalog::test_support::create_model(&store, &model_input_with_variant_axes())
            .await
            .unwrap()
            .model_hash;
    let registry = TransportRegistry::test_new(store.clone(), std::sync::Arc::new(NoProvider));
    (directory, store, registry, model)
}

fn append(conversation_id: &str, requested: Option<&str>, details: Option<&str>) -> DecodedAppend {
    let request = agent::AgentRunRequest {
        conversation_id: Some(conversation_id.into()),
        requested_model: requested.map(|id| agent::RequestedModel {
            model_id: id.into(),
            ..Default::default()
        }),
        model_details: details.map(|id| agent::ModelDetails {
            model_id: id.into(),
            ..Default::default()
        }),
        ..Default::default()
    };
    let message = agent::AgentClientMessage {
        message: Some(agent::agent_client_message::Message::RunRequest(request)),
    };
    DecodedAppend {
        request_id: format!("request-{conversation_id}"),
        seqno: 0,
        payload: message.encode_to_vec(),
        message,
        encoding: AppendEncoding::Binary,
        parent_request_id: None,
        parent_tool_call_id: None,
    }
}

#[tokio::test]
async fn requested_and_details_only_models_resolve_to_the_canonical_local_id() {
    let (_directory, _store, registry, model) = setup().await;
    for decoded in [
        append("conversation-a", Some(&model), None),
        append("conversation-b", None, Some(&model)),
    ] {
        let target = resolve_target(&registry, &decoded).await.unwrap();
        assert_eq!(target.route(), crate::store::RouteKind::Local);
        assert_eq!(target.selection.id(), model);
        assert!(matches!(target.dispatch, DispatchDecision::Ordinary(_)));
    }
}

#[tokio::test]
async fn a_corrupt_incomplete_run_request_is_rejected_before_dispatch() {
    let (_directory, store, registry, _model) = setup().await;
    let incomplete =
        crate::model_catalog::test_support::create_model(&store, &model_input("incomplete-target"))
            .await
            .unwrap();
    sqlx::query("UPDATE model_configs SET model_id = '' WHERE model_hash = ?")
        .bind(&incomplete.model_hash)
        .execute(store.pool())
        .await
        .unwrap();

    let error = resolve_target(
        &registry,
        &append(
            "conversation-incomplete",
            Some(&incomplete.model_hash),
            None,
        ),
    )
    .await
    .unwrap_err();

    assert!(error.to_string().contains("model ID"), "{error}");
    assert!(registry
        .local("request-conversation-incomplete")
        .await
        .is_none());
}

#[tokio::test]
async fn incomplete_built_in_run_requests_fail_closed() {
    for (case, column, value, expected) in [
        ("model-id", "model_id", "", "model ID"),
        ("base-url", "base_url", "", "base URL"),
        ("api-key", "api_key", "", "API key"),
        ("request-url", "base_url", "not a url", "request URL"),
    ] {
        let (_directory, store, registry, _model) = setup().await;
        let model = crate::model_catalog::test_support::create_model(
            &store,
            &model_input(&format!("upstream-{case}")),
        )
        .await
        .unwrap();
        sqlx::query(&format!(
            "UPDATE model_configs SET {column} = ? WHERE model_hash = ?"
        ))
        .bind(value)
        .bind(&model.model_hash)
        .execute(store.pool())
        .await
        .unwrap();

        let error = resolve_target(
            &registry,
            &append(
                &format!("conversation-{case}"),
                Some(&model.model_hash),
                None,
            ),
        )
        .await
        .unwrap_err();

        assert!(error.to_string().contains(expected), "{case}: {error}");
        assert!(registry
            .local(&format!("request-conversation-{case}"))
            .await
            .is_none());
    }
}

#[tokio::test]
async fn simulated_parallel_build_requires_a_configured_local_target() {
    let (_directory, store, registry, model) = setup().await;
    let session = "parallel-build-route";
    let classify = |requested: Option<&str>, details: Option<&str>| {
        let mut decoded = append(session, requested, details);
        let Some(agent::agent_client_message::Message::RunRequest(request)) =
            decoded.message.message.as_mut()
        else {
            unreachable!("append builds a RunRequest");
        };
        request.action = Some(agent::ConversationAction {
            action: Some(agent::conversation_action::Action::UserMessageAction(
                agent::UserMessageAction {
                    user_message: Some(agent::UserMessage {
                        simulated_msg_reason: Some(
                            agent::SimulatedMsgReason::BuildInParallel as i32,
                        ),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )),
            ..Default::default()
        });
        decoded.payload = decoded.message.encode_to_vec();
        let registry = &registry;
        async move {
            simulated_parallel_build_session(registry, &decoded)
                .await
                .unwrap()
        }
    };
    assert_eq!(classify(None, None).await, None);
    assert_eq!(classify(None, Some(&model)).await.as_deref(), Some(session));

    store
        .claim_conversation_route(&crate::store::ConversationRoute {
            conversation_id: session.into(),
            route: crate::store::RouteKind::Local,
            model_selection: ModelSelection::Local {
                id: model.clone(),
                parameters: Default::default(),
            },
            subagent_kind: None,
        })
        .await
        .unwrap();
    assert_eq!(classify(None, None).await.as_deref(), Some(session));
    assert_eq!(classify(Some("gpt-5"), Some(&model)).await, None);
}

#[tokio::test]
async fn variant_slug_resolves_to_canonical_id_and_parameters() {
    let (_directory, _store, registry, model) = setup().await;
    let slug = format!("{model}-1m-low");
    let target = resolve_target(
        &registry,
        &append("conversation-variant", Some(&slug), None),
    )
    .await
    .unwrap();
    assert_eq!(target.route(), crate::store::RouteKind::Local);
    assert_eq!(target.selection.id(), model);
    assert_eq!(target.selection.parameters().context.as_deref(), Some("1m"));
    assert_eq!(
        target.selection.parameters().reasoning.as_deref(),
        Some("low")
    );
    assert_eq!(target.selection.parameters().fast, Some(false));
}

#[tokio::test]
async fn wire_selection_uses_exact_variant_or_bare_id_with_submitted_parameters() {
    let (_temp, store, _, base) = setup().await;
    let directory = ModelDirectory::new(&store.models().await.unwrap(), &[]).unwrap();
    let variant = format!("{base}-1m-off");
    for (id, details, expected_id, context, reasoning, fast) in [
        (
            variant.as_str(),
            "official",
            base.as_str(),
            Some("1m"),
            "off",
            false,
        ),
        (
            base.as_str(),
            "official",
            base.as_str(),
            Some("1m"),
            "high",
            true,
        ),
        ("official", base.as_str(), "official", None, "high", true),
        (
            "",
            variant.as_str(),
            base.as_str(),
            Some("1m"),
            "off",
            false,
        ),
    ] {
        let request = agent::AgentRunRequest {
            requested_model: Some(agent::RequestedModel {
                model_id: id.into(),
                parameters: [("reasoning", "high"), ("fast", "true")]
                    .map(|(id, value)| agent::requested_model::ModelParameterValue {
                        id: id.into(),
                        value: value.into(),
                    })
                    .into(),
                ..Default::default()
            }),
            model_details: Some(agent::ModelDetails {
                model_id: details.into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        let selected = requested_selection(&directory, &request).unwrap().unwrap();
        assert_eq!(selected.id(), expected_id, "{id} / {details}");
        assert_eq!(
            selected.parameters(),
            &crate::model::SelectionParameters {
                context: context.map(str::to_owned),
                reasoning: Some(reasoning.into()),
                fast: Some(fast)
            }
        );
    }
}

#[tokio::test]
async fn unconfigured_local_identity_is_rejected_without_official_fallback() {
    let (_directory, _store, registry, _model) = setup().await;
    for identity in ["0a1b2c", "0a1b2c-1m-low"] {
        let error = resolve_target(&registry, &append("conversation-c", Some(identity), None))
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("not configured"),
            "{identity}: {error}"
        );
    }
}

#[tokio::test]
async fn cursor_auto_continuation_without_legacy_details_uses_the_saved_local_route() {
    let (_directory, store, registry, model) = setup().await;
    let route = crate::store::ConversationRoute {
        conversation_id: "conversation-default-resume".into(),
        route: crate::store::RouteKind::Local,
        model_selection: crate::model::ModelSelection::Local {
            id: model.clone(),
            parameters: crate::model::SelectionParameters {
                context: Some("400k".into()),
                reasoning: Some("max".into()),
                fast: Some(false),
            },
        },
        subagent_kind: None,
    };
    store.claim_conversation_route(&route).await.unwrap();

    let resumed = append("conversation-default-resume", Some("default"), None);
    let target = resolve_target(&registry, &resumed).await.unwrap();

    assert_eq!(target.route(), crate::store::RouteKind::Local);
    assert_eq!(target.selection, route.model_selection);
    assert!(matches!(target.dispatch, DispatchDecision::Ordinary(_)));
}

#[tokio::test]
async fn auto_on_a_new_submission_remains_an_official_selection() {
    let (_directory, _store, registry, _model) = setup().await;
    let target = resolve_target(
        &registry,
        &append("conversation-new-auto", Some("default"), None),
    )
    .await
    .unwrap();

    assert_eq!(target.route(), crate::store::RouteKind::Official);
    assert_eq!(target.selection.id(), "default");
}

#[tokio::test]
async fn auto_on_a_concrete_official_route_remains_a_model_switch() {
    let (_directory, store, registry, _model) = setup().await;
    store
        .claim_conversation_route(&crate::store::ConversationRoute {
            conversation_id: "conversation-official-auto".into(),
            route: crate::store::RouteKind::Official,
            model_selection: crate::model::ModelSelection::Official {
                model: "gpt-5".into(),
                parameters: Default::default(),
            },
            subagent_kind: None,
        })
        .await
        .unwrap();

    let target = resolve_target(
        &registry,
        &append("conversation-official-auto", Some("default"), None),
    )
    .await
    .unwrap();

    assert_eq!(target.route(), crate::store::RouteKind::Official);
    assert_eq!(target.selection.id(), "default");
    assert!(matches!(target.dispatch, DispatchDecision::Switch(_)));
}

#[tokio::test]
async fn saved_projection_continues_and_a_different_configured_model_is_a_switch() {
    let (_directory, store, registry, model) = setup().await;
    let claimed = crate::store::ConversationRoute {
        conversation_id: "conversation-d".into(),
        route: crate::store::RouteKind::Local,
        model_selection: crate::model::ModelSelection::Local {
            id: model.clone(),
            parameters: Default::default(),
        },
        subagent_kind: None,
    };
    store.claim_conversation_route(&claimed).await.unwrap();

    let target = resolve_target(&registry, &append("conversation-d", None, None))
        .await
        .unwrap();
    assert_eq!(target.route(), crate::store::RouteKind::Local);
    assert_eq!(target.selection.id(), model);
    assert!(matches!(target.dispatch, DispatchDecision::Ordinary(_)));
    drop(target);

    let other =
        crate::model_catalog::test_support::create_model(&store, &model_input("other-model"))
            .await
            .unwrap()
            .model_hash;
    let target = resolve_target(&registry, &append("conversation-d", Some(&other), None))
        .await
        .unwrap();
    assert_eq!(target.route(), crate::store::RouteKind::Local);
    assert_eq!(target.selection.id(), other);
    assert!(matches!(target.dispatch, DispatchDecision::Switch(_)));
}

#[tokio::test]
async fn a_retry_required_conversation_rejects_a_request_without_a_model() {
    let (_directory, store, registry, model) = setup().await;
    let claimed = crate::store::ConversationRoute {
        conversation_id: "conversation-retry".into(),
        route: crate::store::RouteKind::Local,
        model_selection: crate::model::ModelSelection::Local {
            id: model.clone(),
            parameters: Default::default(),
        },
        subagent_kind: None,
    };
    store.claim_conversation_route(&claimed).await.unwrap();
    registry
        .switches()
        .begin(
            "conversation-retry",
            crate::model::ModelSelection::Local {
                id: model,
                parameters: Default::default(),
            },
        )
        .unwrap();
    registry
        .switches()
        .fail_retry("conversation-retry", "switch-retry-required".into());
    let error = resolve_target(&registry, &append("conversation-retry", None, None))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("model-selection-required"));
}

#[tokio::test]
async fn retry_required_makes_even_the_same_model_an_explicit_switch() {
    let (_directory, store, registry, model) = setup().await;
    let route = crate::store::ConversationRoute {
        conversation_id: "conversation-retry-same".into(),
        route: crate::store::RouteKind::Local,
        model_selection: crate::model::ModelSelection::Local {
            id: model.clone(),
            parameters: Default::default(),
        },
        subagent_kind: None,
    };
    store.claim_conversation_route(&route).await.unwrap();
    let ticket = registry
        .switches()
        .begin("conversation-retry-same", route.model_selection.clone())
        .unwrap();
    registry
        .switches()
        .fail_retry("conversation-retry-same", "switch-retry-required".into());
    let error = resolve_target(&registry, &append("conversation-retry-same", None, None))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("model-selection-required"));
    let target = resolve_target(
        &registry,
        &append("conversation-retry-same", Some(&model), None),
    )
    .await
    .unwrap();
    match &target.dispatch {
        DispatchDecision::Switch(retried) => {
            assert_eq!(retried.switch_id, ticket.switch_id);
            assert_eq!(retried.revision, 2);
        }
        DispatchDecision::Ordinary(_) => panic!("a retry is always an explicit switch"),
    }
    // Once the explicit retry starts, the no-model rule is the in-progress
    // switch conflict, still an explicit-model error.
    let error = resolve_target(&registry, &append("conversation-retry-same", None, None))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("switch-conflict"));
    drop(target);
}

#[tokio::test]
async fn an_in_progress_switch_blocks_even_a_same_model_turn() {
    let (_directory, store, registry, model) = setup().await;
    let route = crate::store::ConversationRoute {
        conversation_id: "conversation-busy".into(),
        route: crate::store::RouteKind::Local,
        model_selection: crate::model::ModelSelection::Local {
            id: model.clone(),
            parameters: Default::default(),
        },
        subagent_kind: None,
    };
    store.claim_conversation_route(&route).await.unwrap();
    registry
        .switches()
        .begin("conversation-busy", route.model_selection.clone())
        .unwrap();
    let error = resolve_target(&registry, &append("conversation-busy", Some(&model), None))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("switch-conflict"));
    let error = resolve_target(&registry, &append("conversation-busy", None, None))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("switch-conflict"));
}

#[tokio::test]
async fn missing_model_identity_without_projection_requires_a_selection() {
    let (_directory, _store, registry, _model) = setup().await;
    let error = resolve_target(&registry, &append("conversation-e", None, None))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("model-selection-required"));
}

#[tokio::test]
async fn official_marker_expires_and_remove_is_idempotent() {
    let (_directory, _store, registry, _model) = setup().await;
    let registry = registry.with_retention(std::time::Duration::from_millis(25));
    registry.mark_official("official-retained").await;
    assert!(matches!(
        registry.route("official-retained").await,
        TransportRoute::Official
    ));
    let response = axum::response::Response::new(axum::body::Body::empty());
    let response = registry
        .keep_official_active("official-retained", response)
        .await;
    let removed_while_active = tokio::time::timeout(std::time::Duration::from_millis(75), async {
        while registry.is_official("official-retained").await {
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(removed_while_active.is_err());
    drop(response);
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while registry.is_official("official-retained").await {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(!registry.remove_official("official-retained").await);
}
