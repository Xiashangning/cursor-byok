//! Focused Local Turn owner lifecycle state tests.
//!
//! Real Node/HTTP behavior remains covered by the local-loop integration
//! suites; these tests pin the owner's state transitions and gates directly.

use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex as StdMutex,
    },
    time::Duration,
};

use serde_json::json;
use tokio::sync::{mpsc, oneshot, watch, Mutex, Notify, OnceCell};

use crate::{
    local_loop::{
        bridge::{clear_rpc_state, SwitchBlob},
        inference::InferenceService,
        ipc::{self, Direction, Frame, FrameType},
        turn::{
            admit_turn, evaluate_shutdown, evaluate_shutdown_with_known, finish_exit_state,
            is_terminal_kind, remove_turn, route_frame, synthesized_turn_end, wait_for_recovery,
            AdmissionRejection, DrainStatus, RecoveryGate, RecoveryWait, ShutdownAck,
            ShutdownAckStatus, ShutdownEvaluation, ShutdownTurn, TurnCancelAckStatus,
            TurnCancellation, TurnIdentity, TurnOutcome, TurnOwner, TurnRegistry, TurnRemoval,
            TurnRoute, TurnSettlement, TurnSlot,
        },
        LocalLoop, Options as LocalLoopOptions,
    },
    model::ModelInvocation,
    provider::{Provider, ProviderStream},
    store::Store,
};

struct NoProvider;

impl Provider for NoProvider {
    fn stream(&self, _: ModelInvocation, _: tokio_util::sync::CancellationToken) -> ProviderStream {
        panic!("focused lifecycle state tests do not invoke a provider")
    }
}

fn slot(
    request_id: &str,
    session_id: &str,
    turn_id: &str,
    capacity: usize,
) -> (TurnSlot, mpsc::Receiver<Frame>, Arc<TurnCancellation>) {
    let (sender, receiver) = mpsc::channel(capacity);
    let cancellation = Arc::new(TurnCancellation::default());
    let slot = TurnSlot::new(
        TurnIdentity::new(request_id, session_id, turn_id),
        sender,
        Arc::new(OnceCell::new()),
        Arc::clone(&cancellation),
    );
    (slot, receiver, cancellation)
}

fn frame(kind: FrameType, request_id: &str, turn_id: &str) -> Frame {
    let value = match kind {
        FrameType::ServerMessage => json!({
            "protocol_version": 2,
            "type": "server_message",
            "lifecycle_id": "lifecycle-1",
            "request_id": request_id,
            "session_id": "session-1",
            "turn_id": turn_id,
            "event_id": "1",
            "data_base64": ""
        }),
        FrameType::TurnEnd => json!({
            "protocol_version": 2,
            "type": "turn_end",
            "lifecycle_id": "lifecycle-1",
            "request_id": request_id,
            "session_id": "session-1",
            "turn_id": turn_id,
            "event_id": "2",
            "outcome": "completed",
            "reason": "completed",
            "drain": {"status": "drained", "pending_exec_ids": []},
            "usage": null,
            "error": null
        }),
        other => panic!("unsupported test frame kind: {other:?}"),
    };
    let body = serde_json::to_vec(&value).unwrap();
    let mut wire = Vec::with_capacity(body.len() + 4);
    wire.extend_from_slice(&(body.len() as u32).to_be_bytes());
    wire.extend_from_slice(&body);
    ipc::decode_frame(&wire, Direction::NodeToRust).expect("valid test frame")
}

#[tokio::test]
async fn admission_rejects_shutdown_and_duplicate_request_ids() {
    let shutting_down = AtomicBool::new(false);
    let turns = Mutex::new(TurnRegistry::default());
    let (first, _first_frames, _) = slot("request-1", "session-1", "turn-1", 1);
    assert_eq!(admit_turn(&shutting_down, &turns, first).await, Ok(()));
    let (duplicate, _duplicate_frames, _) = slot("request-1", "session-1", "turn-2", 1);
    assert_eq!(
        admit_turn(&shutting_down, &turns, duplicate).await,
        Err(AdmissionRejection::Duplicate)
    );
    assert_eq!(turns.lock().await.len(), 1);

    shutting_down.store(true, Ordering::Release);
    let (rejected, _rejected_frames, _) = slot("request-2", "session-1", "turn-3", 1);
    assert_eq!(
        admit_turn(&shutting_down, &turns, rejected).await,
        Err(AdmissionRejection::ShuttingDown)
    );
    assert_eq!(turns.lock().await.len(), 1);
}

#[test]
fn cancellation_is_delivered_once() {
    let cancellation = TurnCancellation::default();
    assert!(!cancellation.is_requested());
    assert!(cancellation.request());
    assert!(cancellation.is_requested());
    assert!(!cancellation.request());
    cancellation.release();
    assert!(cancellation.request());
}

#[tokio::test]
async fn turn_slot_owns_the_single_cancellation_state() {
    let mut turns = TurnRegistry::default();
    let (entry, _frames, handle_cancellation) = slot("request-1", "session-1", "turn-1", 1);
    assert!(turns.admit(entry).is_ok());
    let slot_cancellation = turns
        .cancellation("request-1", "turn-1")
        .expect("admitted turn owns cancellation state");
    assert!(Arc::ptr_eq(&slot_cancellation, &handle_cancellation));
    assert!(slot_cancellation.request());
    assert!(!handle_cancellation.request());
    assert!(turns.cancellation("request-1", "wrong-turn").is_none());
}

#[test]
fn only_turn_end_is_terminal() {
    assert!(is_terminal_kind(FrameType::TurnEnd));
    assert!(!is_terminal_kind(FrameType::Error));
    assert!(!is_terminal_kind(FrameType::ServerMessage));
    assert!(!is_terminal_kind(FrameType::ExecEvent));
}

#[tokio::test]
async fn admission_gates_live_delivery_until_accepted() {
    let mut turns = TurnRegistry::default();
    let (entry, mut receiver, _) = slot("request-1", "session-1", "turn-1", 2);
    assert!(turns.admit(entry).is_ok());
    assert!(turns
        .sender("request-1", Some("turn-1"), Some("session-1"))
        .is_none());
    let turns = Mutex::new(turns);
    let changed = Notify::new();
    let message = frame(FrameType::ServerMessage, "request-1", "turn-1");
    assert_eq!(
        route_frame(
            &turns,
            &changed,
            "request-1",
            Some("turn-1"),
            message,
            false
        )
        .await,
        TurnRoute::Unknown
    );
    assert_eq!(turns.lock().await.len(), 1);
    assert!(turns.lock().await.mark_admitted("request-1", "turn-1"));
    let message = frame(FrameType::ServerMessage, "request-1", "turn-1");
    assert_eq!(
        route_frame(
            &turns,
            &changed,
            "request-1",
            Some("turn-1"),
            message,
            false
        )
        .await,
        TurnRoute::Delivered
    );
    assert_eq!(
        receiver.recv().await.unwrap().kind(),
        FrameType::ServerMessage
    );
}

#[test]
fn cancel_ack_observes_identity_without_settling_the_turn() {
    let mut turns = TurnRegistry::default();
    let (entry, _receiver, _) = slot("request-1", "session-1", "turn-1", 1);
    assert!(turns.admit(entry).is_ok());
    assert!(turns.mark_admitted("request-1", "turn-1"));
    {
        let slot = turns.slot_mut("request-1", "turn-1").unwrap();
        assert!(slot.claim_cancellation());
        assert!(!slot.claim_cancellation());
        slot.set_cancel_correlation(7);
        assert!(!slot.apply_cancel_ack(8, "request-1", "turn-1", TurnCancelAckStatus::Accepted));
        assert!(!slot.apply_cancel_ack(7, "other-request", "turn-1", TurnCancelAckStatus::Stale));
        assert!(!slot.apply_cancel_ack(7, "request-1", "other-turn", TurnCancelAckStatus::Stale));
        assert!(slot.apply_cancel_ack(
            7,
            "request-1",
            "turn-1",
            TurnCancelAckStatus::AlreadySettled
        ));
        assert_eq!(slot.cancel_ack(), Some(TurnCancelAckStatus::AlreadySettled));
        slot.clear_cancel_correlation();
        slot.release_cancellation();
        assert!(!slot.apply_cancel_ack(7, "request-1", "turn-1", TurnCancelAckStatus::Accepted));
        assert!(
            slot.claim_cancellation(),
            "a failed delivery rollback allows a retry"
        );
        slot.set_cancel_correlation(9);
        assert!(slot.apply_cancel_ack(9, "request-1", "turn-1", TurnCancelAckStatus::Accepted));
        assert_eq!(slot.cancel_ack(), Some(TurnCancelAckStatus::Accepted));
    }
    assert_eq!(turns.len(), 1);
    assert!(turns.identity("request-1", "turn-1").is_some());
}

#[tokio::test]
async fn accepted_output_buffers_before_live_commit_and_delivers_once() {
    let mut turns = TurnRegistry::default();
    let (entry, mut receiver, _) = slot("request-1", "session-1", "turn-1", 4);
    assert!(turns.admit(entry).is_ok());
    assert!(
        !turns.mark_live("request-1", "turn-1"),
        "a reserved turn is not admitted"
    );
    let turns = Mutex::new(turns);
    let changed = Notify::new();
    let message = frame(FrameType::ServerMessage, "request-1", "turn-1");
    assert_eq!(
        route_frame(
            &turns,
            &changed,
            "request-1",
            Some("turn-1"),
            message,
            false
        )
        .await,
        TurnRoute::Unknown
    );
    assert!(turns.lock().await.mark_admitted("request-1", "turn-1"));
    assert!(turns.lock().await.mark_live("request-1", "turn-1"));
    assert!(!turns.lock().await.mark_live("request-1", "turn-1"));
    assert!(turns.lock().await.is_live("request-1", "turn-1"));
    let buffered = frame(FrameType::ServerMessage, "request-1", "turn-1");
    assert_eq!(
        route_frame(
            &turns,
            &changed,
            "request-1",
            Some("turn-1"),
            buffered,
            false
        )
        .await,
        TurnRoute::Delivered
    );
    let terminal = frame(FrameType::TurnEnd, "request-1", "turn-1");
    assert_eq!(
        route_frame(
            &turns,
            &changed,
            "request-1",
            Some("turn-1"),
            terminal,
            true
        )
        .await,
        TurnRoute::Delivered
    );
    assert!(turns.lock().await.is_empty());
    assert_eq!(
        receiver.recv().await.unwrap().kind(),
        FrameType::ServerMessage
    );
    assert_eq!(receiver.recv().await.unwrap().kind(), FrameType::TurnEnd);
    assert!(receiver.try_recv().is_err());
}

#[tokio::test]
async fn server_messages_precede_terminal_delivery_and_terminal_removes_the_turn() {
    let turns = Mutex::new(TurnRegistry::default());
    let changed = Notify::new();
    let (entry, mut receiver, _) = slot("request-1", "session-1", "turn-1", 4);
    assert!(turns.lock().await.admit(entry).is_ok());
    assert!(turns.lock().await.mark_admitted("request-1", "turn-1"));
    let removed = changed.notified();
    tokio::pin!(removed);

    let message = frame(FrameType::ServerMessage, "request-1", "turn-1");
    assert_eq!(
        route_frame(
            &turns,
            &changed,
            "request-1",
            Some("turn-1"),
            message,
            false,
        )
        .await,
        TurnRoute::Delivered
    );
    assert_eq!(turns.lock().await.len(), 1);

    let terminal = frame(FrameType::TurnEnd, "request-1", "turn-1");
    assert_eq!(
        route_frame(
            &turns,
            &changed,
            "request-1",
            Some("turn-1"),
            terminal,
            true,
        )
        .await,
        TurnRoute::Delivered
    );
    assert!(turns.lock().await.is_empty());
    assert_eq!(
        receiver.recv().await.unwrap().kind(),
        FrameType::ServerMessage
    );
    assert_eq!(receiver.recv().await.unwrap().kind(), FrameType::TurnEnd);
    assert!(receiver.try_recv().is_err());
    tokio::time::timeout(Duration::from_secs(1), removed)
        .await
        .expect("terminal removal notifies drain waiters");
}

#[tokio::test]
async fn unknown_and_late_terminals_do_not_remove_a_different_turn() {
    let turns = Mutex::new(TurnRegistry::default());
    let changed = Notify::new();
    let missing = frame(FrameType::TurnEnd, "missing", "turn-1");
    assert_eq!(
        route_frame(&turns, &changed, "missing", Some("turn-1"), missing, true,).await,
        TurnRoute::Unknown
    );

    let (entry, _receiver, _) = slot("request-1", "session-1", "turn-new", 2);
    assert!(turns.lock().await.admit(entry).is_ok());
    assert!(turns.lock().await.mark_admitted("request-1", "turn-new"));
    let late = frame(FrameType::TurnEnd, "request-1", "turn-old");
    assert_eq!(
        route_frame(&turns, &changed, "request-1", Some("turn-old"), late, true,).await,
        TurnRoute::Unknown
    );
    assert_eq!(
        turns.lock().await.len(),
        1,
        "a late terminal removed the active turn"
    );

    let current = frame(FrameType::TurnEnd, "request-1", "turn-new");
    assert_eq!(
        route_frame(
            &turns,
            &changed,
            "request-1",
            Some("turn-new"),
            current,
            true,
        )
        .await,
        TurnRoute::Delivered
    );
    assert!(turns.lock().await.is_empty());
}

#[tokio::test]
async fn failed_delivery_and_rollback_removal_remove_the_turn() {
    let turns = Mutex::new(TurnRegistry::default());
    let changed = Notify::new();

    let (entry, receiver, _) = slot("request-closed", "session-1", "turn-1", 1);
    drop(receiver);
    assert!(turns.lock().await.admit(entry).is_ok());
    assert!(turns.lock().await.mark_admitted("request-closed", "turn-1"));
    let message = frame(FrameType::ServerMessage, "request-closed", "turn-1");
    assert_eq!(
        route_frame(
            &turns,
            &changed,
            "request-closed",
            Some("turn-1"),
            message,
            false,
        )
        .await,
        TurnRoute::ReceiverClosed
    );
    assert!(turns.lock().await.is_empty());

    let (entry, _receiver, _) = slot("request-send-failed", "session-1", "turn-2", 1);
    assert!(turns.lock().await.admit(entry).is_ok());
    assert!(turns
        .lock()
        .await
        .mark_admitted("request-send-failed", "turn-2"));
    let notified = changed.notified();
    tokio::pin!(notified);
    assert_eq!(
        remove_turn(&turns, &changed, "request-send-failed", Some("turn-2")).await,
        TurnRemoval::Removed
    );
    tokio::time::timeout(Duration::from_secs(1), notified)
        .await
        .expect("rollback removal notifies drain waiters");
    assert!(turns.lock().await.is_empty());
    assert_eq!(
        remove_turn(&turns, &changed, "request-send-failed", Some("turn-2")).await,
        TurnRemoval::Missing
    );
}

#[tokio::test]
async fn shutdown_rejects_further_process_lifecycle_admission() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let inference = Arc::new(InferenceService::new(store, Arc::new(NoProvider)));
    let directory = tempfile::tempdir().unwrap();
    let local_loop = LocalLoop::new(LocalLoopOptions::new(
        directory.path().to_path_buf(),
        crate::local_loop::assets_dir(),
    ));
    let owner = TurnOwner::new(local_loop, "byok".into(), inference);
    owner.shutdown().await.unwrap();
    let error = match owner
        .ensure_process(|_, _| panic!("a shut-down owner must not spawn a lifecycle"))
        .await
    {
        Ok(_) => panic!("shutdown must close process admission"),
        Err(error) => error,
    };
    assert!(
        error.to_string().contains("shutdown-in-progress"),
        "unexpected error: {error}"
    );
    owner.shutdown().await.unwrap();
}

#[tokio::test]
async fn recovery_gate_blocks_until_released() {
    let gate = RecoveryGate::default();
    gate.block();
    let wait = gate.wait();
    tokio::pin!(wait);
    assert!(
        tokio::time::timeout(Duration::from_millis(50), &mut wait)
            .await
            .is_err(),
        "blocked recovery completed before release"
    );
    gate.release();
    tokio::time::timeout(Duration::from_secs(1), wait)
        .await
        .expect("release must wake recovery waiters");
}

#[tokio::test]
async fn recovery_wait_blocks_and_times_out_without_starting_new_work() {
    let (release, mut recovery) = watch::channel(false);
    let wait = wait_for_recovery(&mut recovery, Duration::from_secs(1));
    tokio::pin!(wait);
    assert!(
        tokio::time::timeout(Duration::from_millis(50), &mut wait)
            .await
            .is_err(),
        "blocked recovery completed before release"
    );
    release.send(true).unwrap();
    assert_eq!(wait.await, RecoveryWait::Ready);

    let (_sender, mut recovery) = watch::channel(false);
    assert_eq!(
        wait_for_recovery(&mut recovery, Duration::from_millis(20)).await,
        RecoveryWait::TimedOut
    );
}

#[tokio::test]
async fn exit_tail_publishes_recovery_without_an_existing_receiver() {
    let turns = Mutex::new(TurnRegistry::default());
    let changed = Notify::new();
    let (recovery, _) = watch::channel(false);
    finish_exit_state(&turns, &changed, &recovery, || {}, |_| None).await;
    assert!(
        *recovery.subscribe().borrow(),
        "recovery must stay complete for the next lifecycle even when no receiver was active"
    );
}

#[tokio::test]
async fn exit_tail_clears_turns_and_rpc_state_idempotently() {
    let turns = Mutex::new(TurnRegistry::default());
    let changed = Notify::new();
    let (entry, _turn_frames, _) = slot("request-1", "session-1", "turn-1", 1);
    assert!(turns.lock().await.admit(entry).is_ok());
    assert!(turns.lock().await.mark_admitted("request-1", "turn-1"));
    let pending: Arc<StdMutex<HashMap<u64, oneshot::Sender<Frame>>>> =
        Arc::new(StdMutex::new(HashMap::new()));
    pending
        .lock()
        .unwrap()
        .insert(1, oneshot::channel::<Frame>().0);
    let switch_blobs: Arc<StdMutex<HashMap<u64, Vec<SwitchBlob>>>> =
        Arc::new(StdMutex::new(HashMap::new()));
    switch_blobs.lock().unwrap().insert(
        2,
        vec![SwitchBlob {
            hash: "hash".into(),
            bytes: vec![1, 2, 3],
        }],
    );
    let (recovery, recovered) = watch::channel(false);
    let drained = changed.notified();
    tokio::pin!(drained);
    let rpc_pending = Arc::clone(&pending);
    let rpc_switch_blobs = Arc::clone(&switch_blobs);
    finish_exit_state(
        &turns,
        &changed,
        &recovery,
        move || {
            clear_rpc_state(&rpc_pending, &rpc_switch_blobs);
        },
        |_| None,
    )
    .await;
    tokio::time::timeout(Duration::from_secs(1), drained)
        .await
        .expect("exit cleanup notifies drain waiters");
    assert!(turns.lock().await.is_empty());
    assert!(pending.lock().unwrap().is_empty());
    assert!(switch_blobs.lock().unwrap().is_empty());
    assert!(*recovered.borrow());

    let (entry, _turn_frames, _) = slot("request-2", "session-1", "turn-2", 1);
    assert!(turns.lock().await.admit(entry).is_ok());
    assert!(turns.lock().await.mark_admitted("request-2", "turn-2"));
    pending
        .lock()
        .unwrap()
        .insert(3, oneshot::channel::<Frame>().0);
    switch_blobs.lock().unwrap().insert(
        4,
        vec![SwitchBlob {
            hash: "again".into(),
            bytes: vec![4],
        }],
    );
    let rpc_pending = Arc::clone(&pending);
    let rpc_switch_blobs = Arc::clone(&switch_blobs);
    finish_exit_state(
        &turns,
        &changed,
        &recovery,
        move || {
            clear_rpc_state(&rpc_pending, &rpc_switch_blobs);
        },
        |_| None,
    )
    .await;
    assert!(turns.lock().await.is_empty());
    assert!(pending.lock().unwrap().is_empty());
    assert!(switch_blobs.lock().unwrap().is_empty());
    assert!(*recovered.borrow());
}

#[tokio::test]
async fn uncommitted_admitted_turns_are_collected_without_terminal_synthesis() {
    let mut turns = TurnRegistry::default();
    let (live, _live_frames, _) = slot("request-live", "session-1", "turn-live", 1);
    assert!(turns.admit(live).is_ok());
    assert!(turns.mark_admitted("request-live", "turn-live"));
    assert!(turns.mark_live("request-live", "turn-live"));
    let (accepted, mut accepted_frames, _) =
        slot("request-accepted", "session-1", "turn-accepted", 1);
    assert!(turns.admit(accepted).is_ok());
    assert!(turns.mark_admitted("request-accepted", "turn-accepted"));
    let (reserved, _reserved_frames, _) = slot("request-reserved", "session-1", "turn-reserved", 1);
    assert!(turns.admit(reserved).is_ok());

    let drained = turns.take_admitted();
    assert_eq!(drained.len(), 1);
    assert_eq!(drained[0].0.turn_id, "turn-live");
    let uncommitted = turns.take_uncommitted();
    assert_eq!(uncommitted.len(), 1);
    assert_eq!(uncommitted[0].turn_id, "turn-accepted");
    assert!(accepted_frames.try_recv().is_err());
    assert_eq!(turns.len(), 1, "only the un-admitted reservation remains");
    turns.clear();
    assert!(turns.is_empty());
}

#[tokio::test]
async fn exit_tail_synthesizes_one_missing_turn_end_for_admitted_turns() {
    let turns = Mutex::new(TurnRegistry::default());
    let changed = Notify::new();
    let (entry, mut receiver, _) = slot("request-1", "session-1", "turn-1", 2);
    assert!(turns.lock().await.admit(entry).is_ok());
    assert!(turns.lock().await.mark_admitted("request-1", "turn-1"));
    assert!(turns.lock().await.mark_live("request-1", "turn-1"));
    let (accepted_only, mut accepted_receiver, _) = slot("request-2", "session-1", "turn-2", 1);
    assert!(turns.lock().await.admit(accepted_only).is_ok());
    assert!(turns.lock().await.mark_admitted("request-2", "turn-2"));
    let (recovery, _) = watch::channel(false);
    finish_exit_state(
        &turns,
        &changed,
        &recovery,
        || {},
        |identity| {
            synthesized_turn_end(
                "lifecycle-1",
                identity,
                "3",
                "protocol-failure",
                "local-loop-unavailable",
            )
        },
    )
    .await;
    let frame = receiver.recv().await.expect("synthesized terminal");
    assert_eq!(frame.kind(), FrameType::TurnEnd);
    assert_eq!(frame.string("outcome"), Some("error"));
    assert_eq!(frame.string("reason"), Some("protocol-failure"));
    assert_eq!(
        frame
            .field("error")
            .and_then(|error| error.get("code"))
            .and_then(|code| code.as_str()),
        Some("unavailable")
    );
    assert!(turns.lock().await.is_empty());
    assert_eq!(frame.string("event_id"), Some("3"));
    assert_eq!(
        frame
            .field("error")
            .and_then(|error| error.get("retry"))
            .and_then(|retry| retry.as_str()),
        Some("new-request")
    );
    assert_eq!(
        frame
            .field("drain")
            .and_then(|drain| drain.get("status"))
            .and_then(|status| status.as_str()),
        Some("not_applicable")
    );
    assert!(receiver.try_recv().is_err());
    assert!(accepted_receiver.try_recv().is_err());
}

#[test]
fn shutdown_evaluation_reports_clean_forced_and_failed_outcomes() {
    let identity = TurnIdentity::new("request-1", "session-1", "turn-1");
    let key = ("request-1".to_string(), "turn-1".to_string());
    let snapshot = vec![identity.clone()];
    let mut observed = HashMap::new();
    observed.insert(
        key.clone(),
        TurnSettlement {
            outcome: crate::local_loop::turn::TurnOutcome::Completed,
            drain: DrainStatus::Drained,
        },
    );
    let clean = ShutdownAck {
        status: ShutdownAckStatus::Clean,
        turns: vec![ShutdownTurn {
            request_id: "request-1".into(),
            turn_id: "turn-1".into(),
            settled: true,
            drain_status: DrainStatus::Drained,
        }],
        error_message: None,
    };
    assert_eq!(
        evaluate_shutdown(&snapshot, &observed, Some(&clean), None),
        ShutdownEvaluation::Clean
    );
    assert!(matches!(
        evaluate_shutdown(&snapshot, &observed, None, None),
        ShutdownEvaluation::Failed(_)
    ));
    let forced = ShutdownAck {
        status: ShutdownAckStatus::Forced,
        turns: clean.turns.clone(),
        error_message: Some("forced close".into()),
    };
    assert!(matches!(
        evaluate_shutdown(&snapshot, &observed, Some(&forced), None),
        ShutdownEvaluation::Forced(_)
    ));
    let mut non_drained = observed.clone();
    non_drained.insert(
        key.clone(),
        TurnSettlement {
            outcome: crate::local_loop::turn::TurnOutcome::Cancelled,
            drain: DrainStatus::Timeout,
        },
    );
    assert!(matches!(
        evaluate_shutdown(&snapshot, &non_drained, Some(&clean), None),
        ShutdownEvaluation::Forced(_)
    ));
    assert!(matches!(
        evaluate_shutdown(&snapshot, &HashMap::new(), Some(&clean), None),
        ShutdownEvaluation::Failed(_)
    ));
    let unknown = ShutdownAck {
        status: ShutdownAckStatus::Clean,
        turns: vec![ShutdownTurn {
            request_id: "other".into(),
            turn_id: "other".into(),
            settled: true,
            drain_status: DrainStatus::Drained,
        }],
        error_message: None,
    };
    assert!(matches!(
        evaluate_shutdown(&snapshot, &observed, Some(&unknown), None),
        ShutdownEvaluation::Failed(_)
    ));
    let failed = ShutdownAck {
        status: ShutdownAckStatus::Failed,
        turns: clean.turns.clone(),
        error_message: Some("close failed".into()),
    };
    assert!(matches!(
        evaluate_shutdown(&snapshot, &observed, Some(&failed), None),
        ShutdownEvaluation::Failed(_)
    ));
}

#[test]
fn shutdown_evaluation_accepts_recently_settled_ack_identity() {
    let identity = TurnIdentity::new("request-recent", "session-1", "turn-recent");
    let mut observed = HashMap::new();
    observed.insert(
        ("request-recent".into(), "turn-recent".into()),
        TurnSettlement {
            outcome: TurnOutcome::Completed,
            drain: DrainStatus::Drained,
        },
    );
    let ack = ShutdownAck {
        status: ShutdownAckStatus::Clean,
        turns: vec![ShutdownTurn {
            request_id: identity.request_id.clone(),
            turn_id: identity.turn_id.clone(),
            settled: true,
            drain_status: DrainStatus::Drained,
        }],
        error_message: None,
    };
    assert_eq!(
        evaluate_shutdown_with_known(&[], &observed, Some(&ack), None, &[], &[]),
        ShutdownEvaluation::Clean,
        "a turn settled just before the shutdown snapshot is a known ack identity"
    );
}

#[test]
fn shutdown_evaluation_rejects_non_drained_late_and_snapshot_turns() {
    let snapshot_identity = TurnIdentity::new("request-1", "session-1", "turn-1");
    let late_identity = TurnIdentity::new("request-late", "session-1", "turn-late");
    let snapshot = vec![snapshot_identity.clone()];
    let snapshot_key = ("request-1".into(), "turn-1".into());
    let late_key = ("request-late".into(), "turn-late".into());
    let historical_key = ("request-old".into(), "turn-old".into());
    let mut observed = HashMap::new();
    observed.insert(
        snapshot_key.clone(),
        TurnSettlement {
            outcome: TurnOutcome::Completed,
            drain: DrainStatus::Drained,
        },
    );
    observed.insert(
        late_key.clone(),
        TurnSettlement {
            outcome: TurnOutcome::Cancelled,
            drain: DrainStatus::Timeout,
        },
    );
    observed.insert(
        historical_key.clone(),
        TurnSettlement {
            outcome: TurnOutcome::Cancelled,
            drain: DrainStatus::Timeout,
        },
    );
    let ack = ShutdownAck {
        status: ShutdownAckStatus::Clean,
        turns: vec![ShutdownTurn {
            request_id: "request-1".into(),
            turn_id: "turn-1".into(),
            settled: true,
            drain_status: DrainStatus::Drained,
        }],
        error_message: None,
    };
    assert_eq!(
        evaluate_shutdown_with_known(
            &snapshot,
            &observed,
            Some(&ack),
            None,
            &[late_key.clone(), historical_key],
            std::slice::from_ref(&late_key),
        ),
        ShutdownEvaluation::Forced("turn turn-late did not drain during shutdown".into()),
        "a turn cancelled during shutdown with non-drained settlement is forced"
    );
    assert_eq!(
        evaluate_shutdown(&snapshot, &observed, Some(&ack), None),
        ShutdownEvaluation::Clean,
        "historical non-drained turns outside the shutdown snapshot do not force shutdown"
    );
    let mut timed_out = observed.clone();
    timed_out.insert(
        snapshot_key,
        TurnSettlement {
            outcome: TurnOutcome::Completed,
            drain: DrainStatus::Timeout,
        },
    );
    assert_eq!(
        evaluate_shutdown(&snapshot, &timed_out, Some(&ack), None),
        ShutdownEvaluation::Forced("turn turn-1 did not drain during shutdown".into()),
        "a completed turn with drain timeout still forces shutdown failure"
    );
    let late_unsettled_ack = ShutdownAck {
        status: ShutdownAckStatus::Clean,
        turns: vec![
            ack.turns[0].clone(),
            ShutdownTurn {
                request_id: "request-late".into(),
                turn_id: "turn-late".into(),
                settled: false,
                drain_status: DrainStatus::NotApplicable,
            },
        ],
        error_message: None,
    };
    assert!(matches!(
        evaluate_shutdown_with_known(
            &snapshot,
            &observed,
            Some(&late_unsettled_ack),
            None,
            &[(
                late_identity.request_id.clone(),
                late_identity.turn_id.clone()
            )],
            &[],
        ),
        ShutdownEvaluation::Failed(_)
    ));
}
