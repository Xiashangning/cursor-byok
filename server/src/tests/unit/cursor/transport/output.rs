use super::*;
use crate::cursor::protocol::{connect, proto::agent::v1 as pb};

fn data_frame() -> Bytes {
    connect::encode_message(&pb::AgentServerMessage::default()).unwrap()
}

#[tokio::test]
async fn closed_terminal_replays_until_explicit_release() {
    let hub = OutputHub::default();
    let data = data_frame();
    let terminal = connect::encode_end_stream();
    assert!(hub.emit(data.clone()));
    hub.emit(terminal.clone());
    hub.close();

    let mut replay = hub.subscribe().expect("complete replay remains available");
    assert_eq!(replay.recv().await, Some(data));
    assert_eq!(replay.recv().await, Some(terminal.clone()));
    assert_eq!(hub.terminal(), Some(terminal));

    hub.release().await;
    assert_eq!(hub.terminal(), None);
    let mut released = hub.subscribe().expect("empty history is still complete");
    assert_eq!(released.recv().await, None);
}

#[tokio::test]
async fn replay_over_512_frames_fails_instead_of_returning_a_suffix() {
    let hub = OutputHub::default();
    let frame = data_frame();
    for _ in 0..MAX_REPLAY_FRAMES {
        assert!(hub.emit(frame.clone()));
    }
    assert!(hub.subscribe().is_some());
    assert!(hub.emit(frame));
    assert!(hub.subscribe().is_none());
    let state = hub.state.lock();
    assert!(!state.replayable);
    assert!(state.history.is_empty());
    assert!(state.data_history.is_empty());
}

#[test]
fn replay_over_64_mib_fails_instead_of_retaining_an_unbounded_history() {
    let hub = OutputHub::default();
    let mut frame = Vec::with_capacity(MAX_REPLAY_BYTES);
    frame.push(0);
    frame.extend_from_slice(&((MAX_REPLAY_BYTES - 5) as u32).to_be_bytes());
    frame.resize(MAX_REPLAY_BYTES, 0);
    assert!(hub.emit(Bytes::from(frame)));
    hub.emit(connect::encode_end_stream());
    assert!(hub.subscribe().is_none());
    assert_eq!(hub.state.lock().history_bytes, 0);
}

#[tokio::test]
async fn idle_poll_expiry_uses_the_tokio_clock() {
    let hub = OutputHub::default();
    let (poll, first) = hub.subscribe_poll(true).unwrap();
    assert!(first);
    assert!(poll.receiver.is_some());
    drop(poll);
    tokio::time::pause();
    let expired = tokio::spawn({
        let hub = Arc::new(hub);
        async move { hub.expire_idle_poll(POLL_IDLE_TIMEOUT).await }
    });
    tokio::task::yield_now().await;
    tokio::time::advance(POLL_IDLE_TIMEOUT).await;
    assert!(expired.await.unwrap());
}
