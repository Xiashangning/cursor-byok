use super::*;

#[test]
fn parses_multiplexed_host_call_and_events() {
    let message: WorkerMessage = serde_json::from_value(serde_json::json!({
        "type": "host_call",
        "id": "host-2",
        "requestId": "request-1",
        "method": "network.fetch",
        "params": { "url": "https://example.com" }
    }))
    .unwrap();
    match message {
        WorkerMessage::HostCall {
            id,
            request_id,
            method,
            ..
        } => {
            assert_eq!(id, "host-2");
            assert_eq!(request_id, "request-1");
            assert_eq!(method, "network.fetch");
        }
        _ => panic!("expected host call"),
    }

    let message: WorkerMessage = serde_json::from_value(serde_json::json!({
        "type": "event",
        "id": "request-1",
        "event": { "type": "text-delta", "text": "hi" }
    }))
    .unwrap();
    match message {
        WorkerMessage::Event { id, event } => {
            assert_eq!(id, "request-1");
            assert_eq!(event["type"], "text-delta");
        }
        _ => panic!("expected event"),
    }
}
