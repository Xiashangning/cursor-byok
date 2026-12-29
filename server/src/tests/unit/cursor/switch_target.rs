use std::sync::Arc;

use base64::Engine;
use bytes::Bytes;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::{
    barrier_evidence, barrier_open, discard_pre_dispatch, expected_cancellation, is_stale_session,
    pre_dispatch_handle, validate_local_target_checkpoint, validate_official_target_checkpoint,
    ClientCheckpoint, PreparedTarget, TargetInput,
};
use crate::{
    cursor::{
        switch::{SourceContext, SourceTurn, SwitchPhase, SwitchTicket},
        transport::TransportRegistry,
    },
    local_loop::{bridge::SwitchBlob, ipc::Direction, Frame, FrameType, OutboundFrame},
    model::{ModelInvocation, ModelSelection, SelectionParameters},
    provider::{Provider, ProviderStream},
    store::{ConversationRoute, NewWorktree, RouteKind, Store, WorktreeState},
    worktree::WorktreeManager,
    Error, Result,
};

struct NoProvider;

impl Provider for NoProvider {
    fn stream(&self, _: ModelInvocation, _: tokio_util::sync::CancellationToken) -> ProviderStream {
        panic!("switch target preparation must not call the provider")
    }
}

fn local(id: &str) -> ModelSelection {
    ModelSelection::Local {
        id: id.into(),
        parameters: SelectionParameters::default(),
    }
}

fn official(id: &str) -> ModelSelection {
    ModelSelection::Official {
        model: id.into(),
        parameters: SelectionParameters::default(),
    }
}

fn source(route: RouteKind) -> SourceTurn {
    SourceTurn {
        request_id: "old-request".into(),
        turn_id: "old-turn".into(),
        route,
    }
}

fn ticket() -> SwitchTicket {
    SwitchTicket {
        switch_id: "switch-1".into(),
        revision: 1,
    }
}

fn target_input(selection: ModelSelection, checkpoint: ClientCheckpoint) -> TargetInput {
    TargetInput {
        request_id: "new-request".into(),
        session_id: "conversation".into(),
        turn_id: "new-turn".into(),
        seqno: 0,
        selection,
        checkpoint,
        conversation_identity: json!({
            "subagent_kind": null,
            "parent_conversation_id": null,
            "parent_tool_call_id": null,
            "root_conversation_id": null,
        }),
    }
}

fn varint(mut value: u64) -> Vec<u8> {
    let mut bytes = Vec::new();
    while value >= 0x80 {
        bytes.push((value as u8 & 0x7f) | 0x80);
        value >>= 7;
    }
    bytes.push(value as u8);
    bytes
}

fn field(number: u64, value: &[u8]) -> Vec<u8> {
    let mut bytes = varint((number << 3) | 2);
    bytes.extend(varint(value.len() as u64));
    bytes.extend_from_slice(value);
    bytes
}

fn checkpoint(request_id: &str) -> ClientCheckpoint {
    let step = Vec::new();
    let step_hash = Sha256::digest(&step).to_vec();
    let user = Vec::new();
    let user_hash = Sha256::digest(&user).to_vec();
    let agent = [
        field(1, &user_hash),
        field(2, &step_hash),
        field(3, request_id.as_bytes()),
    ]
    .concat();
    let turn = field(1, &agent);
    let hash = Sha256::digest(&turn).to_vec();
    let mut state = Vec::new();
    state.extend(varint((8 << 3) | 2));
    state.extend(varint(hash.len() as u64));
    state.extend_from_slice(&hash);
    ClientCheckpoint {
        history: Some(state),
        blobs: vec![(hash, turn), (user_hash, user), (step_hash, step)],
    }
}

fn checkpoint_frame(history: Option<Vec<u8>>, last_event_id: Option<&str>) -> Frame {
    let mut frame = OutboundFrame::from_node(FrameType::CheckpointResult, "lifecycle")
        .value("response_to", json!(1))
        .value("request_id", json!("new-request"))
        .string("switch_id", "switch-1")
        .value("switch_revision", json!(1))
        .string("mode", "export_latest")
        .value("session_id", json!("conversation"))
        .value("last_event_id", json!(last_event_id))
        .value("error", Value::Null);
    if let Some(history) = history {
        frame = frame.binary(history);
    }
    let wire = frame.encode().unwrap();
    crate::local_loop::ipc::decode_frame(&wire, Direction::NodeToRust).unwrap()
}

async fn in_memory_registry() -> TransportRegistry {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    TransportRegistry::test_new(store, Arc::new(NoProvider))
}

async fn temporary_workspace() -> (tempfile::TempDir, Store, TransportRegistry, WorktreeManager) {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("switch.db").display()
    ))
    .await
    .unwrap();
    let registry = TransportRegistry::test_new(store.clone(), Arc::new(NoProvider));
    let worktrees = WorktreeManager::new(store.clone(), directory.path().to_path_buf(), None);
    (directory, store, registry, worktrees)
}

async fn active_official(
    registry: &TransportRegistry,
    request_id: &str,
) -> tokio::task::JoinHandle<()> {
    registry.mark_official(request_id).await;
    let response = registry
        .keep_official_active(
            request_id,
            axum::response::Response::new(axum::body::Body::from_stream(
                futures_util::stream::pending::<std::result::Result<Bytes, std::io::Error>>(),
            )),
        )
        .await;
    assert!(registry.official_busy(request_id).await);
    tokio::spawn(async move {
        let _ = http_body_util::BodyExt::collect(response.into_body()).await;
    })
}

#[test]
fn expected_cancellation_identifies_the_cancelled_source() {
    let ticket = ticket();
    assert_eq!(expected_cancellation(&ticket, None), None);
    assert_eq!(
        expected_cancellation(&ticket, Some(&source(RouteKind::Official))),
        Some(json!({
            "switch_id": "switch-1",
            "request_id": "old-request",
            "turn_id": "old-turn",
            "reason": "model-switch",
        }))
    );
}

#[test]
fn recorded_source_validation_selects_the_cancelled_request_id() {
    let matching = checkpoint("old-request");
    let recorded = source(RouteKind::Official);
    assert_eq!(
        validate_official_target_checkpoint(Some(&recorded), &matching).unwrap(),
        Some("old-request".into())
    );
    assert_eq!(
        validate_official_target_checkpoint(None, &matching).unwrap(),
        Some("old-request".into())
    );
    let other = SourceTurn {
        request_id: "other-request".into(),
        ..recorded.clone()
    };
    let mismatch = validate_official_target_checkpoint(Some(&other), &matching).unwrap_err();
    assert!(
        mismatch
            .to_string()
            .contains("does not end with the cancelled request"),
        "{mismatch}"
    );

    let idle = SourceContext {
        recorded: Some(recorded.clone()),
        active: None,
        completion: None,
    };
    validate_local_target_checkpoint(&idle, &matching).unwrap();
    let wrong = SourceContext {
        recorded: Some(other),
        active: None,
        completion: None,
    };
    assert!(validate_local_target_checkpoint(&wrong, &matching)
        .unwrap_err()
        .to_string()
        .contains("does not end with the cancelled request"));
    let active = SourceContext {
        recorded: Some(recorded),
        active: Some(source(RouteKind::Official)),
        completion: None,
    };
    validate_local_target_checkpoint(&active, &ClientCheckpoint::default()).unwrap();
}

#[test]
fn barrier_input_construction_keeps_the_client_checkpoint_and_identity() {
    let selection = json!({"kind": "local", "id": "model-b"});
    let identity = json!({
        "subagent_kind": null,
        "parent_conversation_id": null,
        "parent_tool_call_id": null,
        "root_conversation_id": null,
    });
    assert_eq!(
        barrier_open(
            true,
            "switch",
            b"history",
            &selection,
            "fingerprint",
            &identity,
        ),
        json!({
            "allow_create": true,
            "retry_context": "switch",
            "data_base64": base64::engine::general_purpose::STANDARD.encode(b"history"),
            "model_selection": selection,
            "model_config_fingerprint": "fingerprint",
            "conversation_identity": identity,
            "workspace_override": Value::Null,
        })
    );
}

#[test]
fn stale_session_classification_matches_stale_request_errors() {
    assert!(is_stale_session(&Error::Protocol(
        "stale-request: export session is gone".into()
    )));
    assert!(!is_stale_session(&Error::Protocol(
        "switch-retry-required: export failed".into()
    )));
}

#[test]
fn export_latest_evidence_keeps_history_blobs_and_cursor() {
    let history = b"evidence".to_vec();
    let hash = hex::encode(Sha256::digest(&history));
    let blobs = vec![SwitchBlob {
        hash: hash.clone(),
        bytes: history.clone(),
    }];
    let frame = checkpoint_frame(Some(history.clone()), Some("42"));
    let evidence = barrier_evidence(&frame, blobs, "missing history").unwrap();
    assert_eq!(evidence.history, history);
    assert_eq!(evidence.blobs.len(), 1);
    assert_eq!(evidence.blobs[0].hash, hash);
    assert_eq!(evidence.last_event_id.as_deref(), Some("42"));

    let missing = barrier_evidence(
        &checkpoint_frame(None, None),
        Vec::new(),
        "switch-retry-required: export returned no history",
    )
    .unwrap_err();
    assert!(missing
        .to_string()
        .contains("switch-retry-required: export returned no history"));
    let invalid = barrier_evidence(
        &frame,
        vec![SwitchBlob {
            hash,
            bytes: b"different".to_vec(),
        }],
        "missing history",
    )
    .unwrap_err();
    assert!(
        invalid.to_string().contains("checkpoint-blob-invalid"),
        "{invalid}"
    );
}

#[tokio::test]
async fn pre_dispatch_cleanup_fails_and_removes_the_temporary_route() {
    let registry = in_memory_registry().await;
    let handle = pre_dispatch_handle(&registry, "new-request", "conversation", "new-turn", 0).await;
    assert!(registry.local("new-request").await.is_some());
    discard_pre_dispatch(&registry, "new-request", &handle, "switch failed").await;
    assert!(handle.is_terminal());
    assert!(registry.local("new-request").await.is_none());
}

#[tokio::test]
async fn failed_local_prepare_cleans_pre_dispatch_and_blob_route_and_marks_retry() {
    let (_directory, store, registry, worktrees) = temporary_workspace().await;
    let conversation = "conversation";
    let old_selection = official("official-a");
    store
        .claim_conversation_route(&ConversationRoute {
            conversation_id: conversation.into(),
            route: RouteKind::Official,
            model_selection: old_selection.clone(),
            subagent_kind: None,
        })
        .await
        .unwrap();
    let official_task = active_official(&registry, "old-request").await;
    let switches = registry.switches();
    switches.record_source(conversation, source(RouteKind::Official));
    let current = switches
        .begin(conversation, local("missing-model"))
        .unwrap();
    let result: Result<()> = switches
        .execute(
            &registry,
            &worktrees,
            conversation,
            false,
            current,
            target_input(local("missing-model"), ClientCheckpoint::default()),
            |_prepared, _acceptance| async {
                Err::<(), Error>(Error::Protocol("unexpected-dispatch".into()))
            },
        )
        .await;
    let error = result.unwrap_err();
    assert!(error.to_string().contains("missing-model"), "{error}");
    assert!(registry.local("new-request").await.is_none());
    assert!(switches.blob_handle().is_none());
    let state = switches.state(conversation).unwrap();
    assert_eq!(state.phase, SwitchPhase::RetryRequired);
    assert_eq!(state.error.as_deref(), Some(error.to_string().as_str()));
    assert!(!registry.official_busy("old-request").await);
    let route = store
        .conversation_route(conversation)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(route.model_selection, old_selection);
    let _ = official_task.await;
}

#[tokio::test]
async fn cancelled_local_prepare_removes_the_temporary_route_and_marks_retry() {
    let (_directory, store, registry, worktrees) = temporary_workspace().await;
    let conversation = "conversation";
    let old_selection = official("official-a");
    store
        .claim_conversation_route(&ConversationRoute {
            conversation_id: conversation.into(),
            route: RouteKind::Official,
            model_selection: old_selection,
            subagent_kind: None,
        })
        .await
        .unwrap();
    let official_task = active_official(&registry, "old-request").await;
    let switches = registry.switches();
    switches.record_source(conversation, source(RouteKind::Official));
    let current = switches
        .begin(conversation, local("missing-model"))
        .unwrap();
    let gate = switches.blob_lock().await;
    let mut execute = Box::pin(switches.execute(
        &registry,
        &worktrees,
        conversation,
        false,
        current,
        target_input(local("missing-model"), ClientCheckpoint::default()),
        |_prepared, _acceptance| async {
            Err::<(), Error>(Error::Protocol("unexpected-dispatch".into()))
        },
    ));
    let handle = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Some(handle) = registry.local("new-request").await {
                return handle;
            }
            tokio::select! {
                result = &mut execute => panic!("switch completed before cancellation: {result:?}"),
                _ = tokio::task::yield_now() => {}
            }
        }
    })
    .await
    .expect("local prepare registers its pre-dispatch route");
    drop(execute);
    drop(gate);
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while registry.local("new-request").await.is_some() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("cancelled local prepare removes the temporary route");
    assert!(handle.is_terminal());
    assert!(switches.blob_handle().is_none());
    let state = switches.state(conversation).unwrap();
    assert_eq!(state.phase, SwitchPhase::RetryRequired);
    assert!(
        state
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("cancelled"),
        "{:?}",
        state.error
    );
    assert!(!registry.official_busy("old-request").await);
    let _ = official_task.await;
}

#[tokio::test]
async fn pause_failure_stops_the_switch_before_source_cancellation() {
    let (_directory, store, registry, worktrees) = temporary_workspace().await;
    let conversation = "child";
    let official_task = active_official(&registry, "old-request").await;
    let switches = registry.switches();
    switches.record_source(conversation, source(RouteKind::Official));
    let current = switches
        .begin(conversation, official("official-b"))
        .unwrap();
    let result: Result<()> = switches
        .execute(
            &registry,
            &worktrees,
            conversation,
            true,
            current,
            target_input(official("official-b"), ClientCheckpoint::default()),
            |_prepared, _acceptance| async {
                Err::<(), Error>(Error::Protocol("unexpected-dispatch".into()))
            },
        )
        .await;
    let error = result.unwrap_err();
    assert!(error.to_string().contains("worktree for child"), "{error}");
    assert!(
        registry.official_busy("old-request").await,
        "source cancellation must not run before pause succeeds"
    );
    assert_eq!(
        switches.state(conversation).unwrap().phase,
        SwitchPhase::RetryRequired
    );
    assert!(store
        .conversation_route(conversation)
        .await
        .unwrap()
        .is_none());
    official_task.abort();
}

#[tokio::test]
async fn switch_execute_pauses_drains_prepares_dispatches_then_publishes() {
    let (_directory, store, registry, worktrees) = temporary_workspace().await;
    let conversation = "conversation";
    let old_selection = official("official-a");
    store
        .claim_conversation_route(&ConversationRoute {
            conversation_id: conversation.into(),
            route: RouteKind::Official,
            model_selection: old_selection.clone(),
            subagent_kind: None,
        })
        .await
        .unwrap();
    store
        .insert_worktree(&NewWorktree {
            conversation_id: conversation.into(),
            parent_conversation_id: "parent".into(),
            parent_tool_call_id: "tool".into(),
            current_parent_tool_call_id: "tool".into(),
            repo_root: "/tmp/repo".into(),
            worktree_path: "/tmp/worktree".into(),
            branch: "branch".into(),
            base_commit: "a".repeat(40),
            remote: false,
            active_request_id: Some("old-request".into()),
            created_at_ms: 1,
        })
        .await
        .unwrap();
    let official_task = active_official(&registry, "old-request").await;
    let switches = registry.switches();
    switches.record_source(conversation, source(RouteKind::Official));
    let current = switches
        .begin(conversation, official("official-b"))
        .unwrap();
    let registry_for_dispatch = registry.clone();
    let store_for_dispatch = store.clone();
    let result: Result<()> = switches
        .execute(
            &registry,
            &worktrees,
            conversation,
            true,
            current,
            target_input(official("official-b"), checkpoint("old-request")),
            move |prepared, acceptance| {
                let registry = registry_for_dispatch.clone();
                let store = store_for_dispatch.clone();
                async move {
                    let PreparedTarget::Official(target) = prepared else {
                        panic!("expected an Official target");
                    };
                    assert_eq!(target.model, "official-b");
                    assert_eq!(
                        registry.switches().state(conversation).unwrap().phase,
                        SwitchPhase::Dispatching
                    );
                    assert!(!registry.official_busy("old-request").await);
                    let row = store.worktree(conversation).await.unwrap().unwrap();
                    assert_eq!(row.state(), WorktreeState::Paused);
                    let before = store
                        .conversation_route(conversation)
                        .await
                        .unwrap()
                        .unwrap();
                    assert_eq!(before.model_selection, old_selection);
                    acceptance
                        .publish(
                            ConversationRoute {
                                conversation_id: conversation.into(),
                                route: RouteKind::Official,
                                model_selection: official("official-b"),
                                subagent_kind: None,
                            },
                            source(RouteKind::Official),
                        )
                        .await?;
                    let after = store
                        .conversation_route(conversation)
                        .await
                        .unwrap()
                        .unwrap();
                    assert_eq!(after.model_selection.id(), "official-b");
                    Ok(())
                }
            },
        )
        .await;
    result.unwrap();
    let _ = official_task.await;
    assert!(switches.state(conversation).is_none());
}

#[tokio::test]
async fn execute_requires_acceptance_and_preserves_the_retry_gate() {
    let (_directory, store, registry, worktrees) = temporary_workspace().await;
    let conversation = "conversation";
    let switches = registry.switches();
    let first = switches
        .begin(conversation, official("official-b"))
        .unwrap();
    let switch_id = first.switch_id.clone();
    let result: Result<()> = switches
        .execute(
            &registry,
            &worktrees,
            conversation,
            false,
            first,
            target_input(official("official-b"), ClientCheckpoint::default()),
            |_prepared, _acceptance| async { Ok(()) },
        )
        .await;
    result.unwrap();
    let state = switches.state(conversation).unwrap();
    assert_eq!(state.phase, SwitchPhase::RetryRequired);
    assert_eq!(
        state.error.as_deref(),
        Some("switch-retry-required: target response was not accepted")
    );
    assert!(store
        .conversation_route(conversation)
        .await
        .unwrap()
        .is_none());
    let retry = switches
        .begin(conversation, official("official-b"))
        .unwrap();
    assert_eq!(retry.switch_id, switch_id);
    assert_eq!(retry.revision, 2);
}

#[tokio::test]
async fn execute_records_dispatch_errors_for_the_same_retry_identity() {
    let (_directory, store, registry, worktrees) = temporary_workspace().await;
    let conversation = "conversation";
    let switches = registry.switches();
    let first = switches
        .begin(conversation, official("official-b"))
        .unwrap();
    let switch_id = first.switch_id.clone();
    let result: Result<()> = switches
        .execute(
            &registry,
            &worktrees,
            conversation,
            false,
            first,
            target_input(official("official-b"), ClientCheckpoint::default()),
            |_prepared, _acceptance| async {
                Err::<(), Error>(Error::Protocol(
                    "switch-retry-required: official dispatch failed".into(),
                ))
            },
        )
        .await;
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("official dispatch failed"));
    let state = switches.state(conversation).unwrap();
    assert_eq!(state.phase, SwitchPhase::RetryRequired);
    assert_eq!(
        state.error.as_deref(),
        Some("protocol error: switch-retry-required: official dispatch failed")
    );
    assert!(store
        .conversation_route(conversation)
        .await
        .unwrap()
        .is_none());
    let retry = switches
        .begin(conversation, official("official-b"))
        .unwrap();
    assert_eq!(retry.switch_id, switch_id);
    assert_eq!(retry.revision, 2);
}
