//! Exec subscriber fan-out tests for `local_loop::bridge`.

use super::*;

#[test]
fn generate_image_has_a_longer_deadline_than_web_tools() {
    assert_eq!(
        tool_deadline(WebTool::GenerateImage),
        Duration::from_secs(125)
    );
    assert_eq!(tool_deadline(WebTool::Search), Duration::from_secs(60));
    assert_eq!(tool_deadline(WebTool::Fetch), Duration::from_secs(60));
}

fn exec_event(id: u8) -> ExecEvent {
    ExecEvent {
        session_id: "session-1".into(),
        request_id: "request-1".into(),
        turn_id: "turn-1".into(),
        event_id: id.to_string(),
        direction: "to_client".into(),
        data: vec![id],
    }
}

#[tokio::test]
async fn exec_subscribers_receive_every_event_with_backpressure() {
    let subscribers = Arc::new(StdMutex::new(Vec::new()));
    let (sender, mut receiver) = mpsc::channel(1);
    subscribers.lock().expect("exec subscribers").push(sender);
    let publisher = Arc::clone(&subscribers);
    let handle = tokio::spawn(async move {
        for id in 0..3 {
            publish_exec(&publisher, exec_event(id)).await;
        }
    });
    for id in 0..3 {
        let event = receiver.recv().await.expect("subscriber stays open");
        assert_eq!(event.event_id, id.to_string());
        assert_eq!(event.data, vec![id]);
    }
    handle.await.unwrap();
}

#[tokio::test]
async fn a_closed_exec_subscriber_is_removed_without_dropping_others() {
    let subscribers = StdMutex::new(Vec::new());
    let (closed, receiver) = mpsc::channel(1);
    drop(receiver);
    let (open, mut open_receiver) = mpsc::channel(1);
    subscribers.lock().expect("exec subscribers").push(closed);
    subscribers.lock().expect("exec subscribers").push(open);
    publish_exec(&subscribers, exec_event(1)).await;
    assert_eq!(open_receiver.recv().await.unwrap().event_id, "1");
    assert_eq!(subscribers.lock().expect("exec subscribers").len(), 1);
}
