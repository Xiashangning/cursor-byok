use crate::{
    cursor::switch::{SwitchCoordinator, SwitchPhase},
    model::{ModelSelection, SelectionParameters},
};

fn local(id: &str) -> ModelSelection {
    ModelSelection::Local {
        id: id.into(),
        parameters: SelectionParameters::default(),
    }
}

#[tokio::test]
async fn a_second_switch_conflicts_and_a_retry_reuses_the_id_with_a_new_revision() {
    let coordinator = SwitchCoordinator::new();
    let first = coordinator.begin("conversation", local("model-a")).unwrap();
    assert_eq!(first.revision, 1);
    let error = coordinator
        .begin("conversation", local("model-b"))
        .unwrap_err();
    assert!(error.to_string().contains("switch-conflict"));

    coordinator.fail_retry("conversation", "switch-retry-required".into());
    assert!(coordinator.retry_required("conversation"));
    assert_eq!(
        coordinator.state("conversation").unwrap().phase,
        SwitchPhase::RetryRequired
    );

    let retry = coordinator.begin("conversation", local("model-b")).unwrap();
    assert_eq!(retry.switch_id, first.switch_id);
    assert_eq!(retry.revision, 2);

    coordinator.finish("conversation");
    assert!(coordinator.state("conversation").is_none());
    assert!(!coordinator.retry_required("conversation"));
}

#[tokio::test]
async fn an_ordinary_dispatch_claim_and_a_switch_are_mutually_exclusive() {
    let coordinator = SwitchCoordinator::new();
    let claim = coordinator.claim_dispatch("conversation").unwrap();
    let error = coordinator
        .begin("conversation", local("model-a"))
        .unwrap_err();
    assert!(error.to_string().contains("switch-conflict"));
    drop(claim);

    let ticket = coordinator.begin("conversation", local("model-a")).unwrap();
    let error = coordinator.claim_dispatch("conversation").unwrap_err();
    assert!(error.to_string().contains("switch-conflict"));
    coordinator.fail_retry("conversation", "switch-retry-required".into());
    assert!(coordinator.state("conversation").is_some());
    coordinator.finish("conversation");
    assert!(coordinator.state("conversation").is_none());
    assert_eq!(ticket.revision, 1);
}

#[tokio::test]
async fn a_switch_adopts_the_recorded_source_only_once() {
    let coordinator = SwitchCoordinator::new();
    let ticket = coordinator.begin("conversation", local("model-a")).unwrap();
    coordinator.record_source(
        "conversation",
        crate::cursor::switch::SourceTurn {
            request_id: "old-request".into(),
            turn_id: "old-turn".into(),
            route: crate::store::RouteKind::Official,
        },
    );
    let state = coordinator.state("conversation").unwrap();
    assert_eq!(
        state
            .source
            .as_ref()
            .map(|source| source.request_id.as_str()),
        Some("old-request")
    );
    coordinator.record_source(
        "conversation",
        crate::cursor::switch::SourceTurn {
            request_id: "new-request".into(),
            turn_id: "new-turn".into(),
            route: crate::store::RouteKind::Official,
        },
    );
    let state = coordinator.state("conversation").unwrap();
    assert_eq!(
        state
            .source
            .as_ref()
            .map(|source| source.request_id.as_str()),
        Some("old-request"),
        "a switch keeps the source it started from"
    );
    assert_eq!(ticket.revision, 1);
}

#[tokio::test]
async fn every_mid_switch_phase_fails_into_retry_required() {
    for phase in [
        SwitchPhase::Cancelling,
        SwitchPhase::Draining,
        SwitchPhase::Barrier,
        SwitchPhase::Dispatching,
    ] {
        let coordinator = SwitchCoordinator::new();
        let ticket = coordinator
            .begin("conversation-phase", local("model-a"))
            .unwrap();
        coordinator.set_phase("conversation-phase", phase);
        coordinator.fail_retry("conversation-phase", "switch-retry-required".into());
        assert_eq!(
            coordinator.state("conversation-phase").unwrap().phase,
            SwitchPhase::RetryRequired
        );
        let retry = coordinator
            .begin("conversation-phase", local("model-b"))
            .unwrap();
        assert_eq!(retry.switch_id, ticket.switch_id);
        assert_eq!(retry.revision, 2);
    }
}

#[tokio::test]
async fn blob_routes_are_serialized_per_request() {
    let coordinator = std::sync::Arc::new(SwitchCoordinator::new());
    let first = crate::cursor::transport::TransportHandle::pending("r1", "s1", "t1");
    let second = crate::cursor::transport::TransportHandle::pending("r2", "s2", "t2");
    let guard = coordinator
        .open_blob_route(crate::cursor::switch::BlobRoute {
            handle: first.clone(),
        })
        .await;
    assert!(std::sync::Arc::ptr_eq(
        &coordinator.blob_handle().unwrap(),
        &first
    ));
    let waiter = {
        let coordinator = std::sync::Arc::clone(&coordinator);
        let second = second.clone();
        tokio::spawn(async move {
            let _guard = coordinator
                .open_blob_route(crate::cursor::switch::BlobRoute { handle: second })
                .await;
            coordinator.blob_handle()
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    assert!(std::sync::Arc::ptr_eq(
        &coordinator.blob_handle().unwrap(),
        &first
    ));
    drop(guard);
    let second_handle = tokio::time::timeout(std::time::Duration::from_secs(1), waiter)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(std::sync::Arc::ptr_eq(&second_handle, &second));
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

struct CancellationFixture {
    state: Vec<u8>,
    blobs: Vec<(Vec<u8>, Vec<u8>)>,
}

/// One canonical turn whose agent turn references a user-message blob and one
/// user-message step blob, plus the turn wrapper itself.
fn cancellation_fixture(request_id: &str) -> CancellationFixture {
    use sha2::{Digest, Sha256};
    let step: Vec<u8> = Vec::new();
    let step_hash = Sha256::digest(&step).to_vec();
    let user: Vec<u8> = Vec::new();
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
    CancellationFixture {
        state,
        blobs: vec![(hash, turn), (user_hash, user), (step_hash, step)],
    }
}

fn subagent_fixture(request_id: &str) -> CancellationFixture {
    use sha2::{Digest, Sha256};
    let nested = cancellation_fixture(request_id);
    let persisted = field(1, &nested.state);
    let persisted_hash = Sha256::digest(&persisted).to_vec();
    let entry = [field(1, b"child"), field(2, &persisted_hash)].concat();
    let state = field(31, &entry);
    let mut blobs = nested.blobs;
    blobs.push((persisted_hash, persisted));
    CancellationFixture { state, blobs }
}

#[test]
fn subagent_persisted_state_requires_its_nested_conversation_closure() {
    use crate::cursor::switch::checkpoint::validate_canonical_checkpoint;

    let fixture = subagent_fixture("nested-request");
    let last = validate_canonical_checkpoint(&fixture.state, &fixture.blobs, None).unwrap();
    assert_eq!(last, None);

    let turn_id = fixture.blobs[0].0.clone();
    let without_turn: Vec<_> = fixture
        .blobs
        .iter()
        .filter(|(id, _)| id.as_slice() != turn_id.as_slice())
        .cloned()
        .collect();
    let error = validate_canonical_checkpoint(&fixture.state, &without_turn, None).unwrap_err();
    assert!(
        error.to_string().contains("checkpoint-blob-missing"),
        "{error}"
    );
}

#[test]
fn the_expected_cancellation_requires_the_complete_recursive_closure() {
    use crate::cursor::switch::checkpoint::validate_canonical_checkpoint;

    let fixture = cancellation_fixture("old-request");
    let last =
        validate_canonical_checkpoint(&fixture.state, &fixture.blobs, Some("old-request")).unwrap();
    assert_eq!(last.as_deref(), Some("old-request"));

    let error =
        validate_canonical_checkpoint(&fixture.state, &fixture.blobs, Some("other")).unwrap_err();
    assert!(error.to_string().contains("cancelled request"));

    // A missing inner blob is a missing closure, not an accepted history.
    let without_user: Vec<_> = fixture
        .blobs
        .iter()
        .filter(|(id, _)| id.as_slice() != fixture.blobs[1].0.as_slice())
        .cloned()
        .collect();
    let error = validate_canonical_checkpoint(&fixture.state, &without_user, Some("old-request"))
        .unwrap_err();
    assert!(
        error.to_string().contains("checkpoint-blob-missing"),
        "{error}"
    );

    // A provided blob whose bytes do not match its hash fails before the walk.
    let mut corrupt = fixture.blobs.clone();
    corrupt[0].1[0] ^= 0xff;
    let error =
        validate_canonical_checkpoint(&fixture.state, &corrupt, Some("old-request")).unwrap_err();
    assert!(error.to_string().contains("checkpoint-blob-invalid"));

    // Same hash with different bytes cannot be tolerated.
    let mut conflicting = fixture.blobs.clone();
    conflicting.push((fixture.blobs[0].0.clone(), vec![9, 9, 9]));
    let error = validate_canonical_checkpoint(&fixture.state, &conflicting, Some("old-request"))
        .unwrap_err();
    assert!(error.to_string().contains("checkpoint-blob-invalid"));

    // Duplicate identical prefetched bytes keep the first position.
    let mut duplicate = fixture.blobs.clone();
    duplicate.push(fixture.blobs[1].clone());
    validate_canonical_checkpoint(&fixture.state, &duplicate, Some("old-request")).unwrap();

    // No turn blob at all is still a missing closure.
    let error =
        validate_canonical_checkpoint(&fixture.state, &[], Some("old-request")).unwrap_err();
    assert!(error.to_string().contains("checkpoint-blob-missing"));
}
