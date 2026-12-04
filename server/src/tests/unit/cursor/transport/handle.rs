use crate::cursor::{
    protocol::{connect, proto::agent::v1 as pb},
    transport::{TransportHandle, TransportRegistry},
};
use prost::Message;
use std::sync::Arc;
use tokio::sync::{mpsc, Notify};

struct NoProvider;

impl crate::provider::Provider for NoProvider {
    fn stream(
        &self,
        _: crate::model::ModelInvocation,
        _: tokio_util::sync::CancellationToken,
    ) -> crate::provider::ProviderStream {
        panic!("the test turn uses an isolated client-message sender")
    }
}

async fn test_turn(
    send: crate::local_loop::bridge::test::ClientSend,
) -> (
    crate::local_loop::LocalTurn,
    mpsc::Sender<crate::local_loop::Frame>,
) {
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    let registry = TransportRegistry::test_new(store, Arc::new(NoProvider));
    crate::local_loop::bridge::test::turn(
        registry.bridge().clone(),
        "request-attach",
        "session-attach",
        "turn-attach",
        send,
    )
}

fn blob_response(id: u32, bytes: Option<Vec<u8>>) -> Vec<u8> {
    pb::AgentClientMessage {
        message: Some(pb::agent_client_message::Message::KvClientMessage(
            pb::KvClientMessage {
                id,
                message: Some(if let Some(bytes) = bytes {
                    pb::kv_client_message::Message::GetBlobResult(pb::GetBlobResult {
                        blob_data: Some(bytes),
                        error: None,
                    })
                } else {
                    pb::kv_client_message::Message::GetBlobResult(pb::GetBlobResult {
                        blob_data: None,
                        error: Some(pb::Error {
                            message: "not found".into(),
                        }),
                    })
                }),
            },
        )),
    }
    .encode_to_vec()
}

#[tokio::test]
async fn a_pending_route_answers_one_client_kv_get() {
    let handle = TransportHandle::pending("request-blob", "session-blob", "turn-blob");
    let mut output = handle.subscribe().expect("replay is available");
    use sha2::{Digest, Sha256};
    let hash = hex::encode(Sha256::digest([1u8, 2, 3]));
    let request = {
        let handle = handle.clone();
        let hash = hash.clone();
        tokio::spawn(async move { handle.request_client_blob(&hash).await })
    };
    let frame = output.recv().await.expect("client KV request is emitted");
    let message: pb::AgentServerMessage = connect::decode_unary(&frame).unwrap();
    let Some(pb::agent_server_message::Message::KvServerMessage(kv)) = message.message else {
        panic!("expected a KV server message");
    };
    assert!(matches!(
        kv.message,
        Some(pb::kv_server_message::Message::GetBlobArgs(_))
    ));
    handle
        .send_client_message(blob_response(kv.id, Some(vec![1, 2, 3])))
        .await
        .unwrap();
    assert_eq!(request.await.unwrap().unwrap(), vec![1, 2, 3]);
}

#[tokio::test]
async fn a_client_kv_error_is_a_missing_blob_not_a_fabricated_closure() {
    let handle = TransportHandle::pending("request-blob", "session-blob", "turn-blob");
    let mut output = handle.subscribe().unwrap();
    let request = {
        let handle = handle.clone();
        let hash = "cd".repeat(32);
        tokio::spawn(async move { handle.request_client_blob(&hash).await })
    };
    let frame = output.recv().await.unwrap();
    let message: pb::AgentServerMessage = connect::decode_unary(&frame).unwrap();
    let Some(pb::agent_server_message::Message::KvServerMessage(kv)) = message.message else {
        panic!("expected a KV server message");
    };
    handle
        .send_client_message(blob_response(kv.id, None))
        .await
        .unwrap();
    let error = request.await.unwrap().unwrap_err();
    assert!(error.to_string().contains("checkpoint-blob-missing"));
}

#[tokio::test]
async fn a_late_client_kv_reply_is_dropped_and_not_forwarded() {
    use sha2::{Digest, Sha256};
    let handle = TransportHandle::pending("request-late", "session-late", "turn-late");
    handle.set_blob_timeout_for_test(std::time::Duration::from_millis(20));
    let mut output = handle.subscribe().expect("replay is available");
    let hash = hex::encode(Sha256::digest([7u8, 8, 9]));
    let request = {
        let handle = handle.clone();
        let hash = hash.clone();
        tokio::spawn(async move { handle.request_client_blob(&hash).await })
    };
    let frame = output.recv().await.expect("client KV request is emitted");
    let message: pb::AgentServerMessage = connect::decode_unary(&frame).unwrap();
    let Some(pb::agent_server_message::Message::KvServerMessage(kv)) = message.message else {
        panic!("expected a KV server message");
    };
    let error = request.await.unwrap().unwrap_err();
    assert!(error.to_string().contains("checkpoint-blob-timeout"));

    // The late reply is consumed by the expired record, never forwarded to the
    // runtime, and a second copy is an explicit protocol error.
    handle
        .send_client_message(blob_response(kv.id, Some(vec![7, 8, 9])))
        .await
        .unwrap();
    let error = handle
        .send_client_message(blob_response(kv.id, Some(vec![7, 8, 9])))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("unknown client KV response id"));

    // An id this request never allocated belongs to the runtime's own KV
    // protocol and is forwarded, not rejected.
    handle
        .send_client_message(blob_response(7, None))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_terminal_old_turn_marks_the_route_terminal() {
    let handle = TransportHandle::pending("request-terminal", "session", "turn");
    assert!(!handle.is_terminal());
    handle.fail_terminal("switch-retry-required");
    assert!(handle.is_terminal());
    tokio::time::timeout(std::time::Duration::from_secs(1), handle.wait_terminal())
        .await
        .unwrap();
    let terminal = handle.terminal().expect("terminal frame is retained");
    assert!(crate::cursor::protocol::connect::is_end_stream(&terminal));
}

#[tokio::test]
async fn losing_the_last_output_consumer_releases_pending_blob_requests() {
    let handle = TransportHandle::pending("disconnected-blob", "blob-session", "blob-turn");
    let mut receiver = handle.subscribe().unwrap();
    let request = {
        let handle = handle.clone();
        tokio::spawn(async move { handle.request_client_blob(&"ab".repeat(32)).await })
    };
    let frame = receiver.recv().await.expect("blob request reaches client");
    let message: pb::AgentServerMessage = connect::decode_unary(&frame).unwrap();
    let Some(pb::agent_server_message::Message::KvServerMessage(kv)) = message.message else {
        panic!("expected a KV request")
    };
    drop(receiver);
    handle.cancel_if_unobserved();
    handle
        .send_client_message(blob_response(kv.id, None))
        .await
        .expect("late replies to a detached request are ignored");
    let error = tokio::time::timeout(std::time::Duration::from_secs(1), request)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert!(error.to_string().contains("checkpoint-blob-unavailable"));
    let error = handle
        .request_client_blob(&"cd".repeat(32))
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("checkpoint-blob-unavailable"),
        "a disconnected pending route must not issue another unanswerable request"
    );
}

#[test]
fn runtime_connect_errors_retain_category_and_details_on_the_client_stream() {
    use crate::local_loop::ipc::{decode_frame, Direction, FrameType, OutboundFrame};
    for code in [
        "permission_denied",
        "resource_exhausted",
        "deadline_exceeded",
        "unavailable",
        "data_loss",
    ] {
        let wire = OutboundFrame::from_node(FrameType::TurnEnd, "l")
            .string("request_id", "r")
            .string("turn_id", "t")
            .string("event_id", "1")
            .string("status", "error")
            .value("usage", serde_json::Value::Null)
            .value(
                "error",
                serde_json::json!({
                    "code": code, "message": "upstream detail", "retry": "never",
                    "details": [{"type":"test.RetryInfo", "value":"CAI="}]
                }),
            )
            .encode()
            .unwrap();
        let frame = decode_frame(&wire, Direction::NodeToRust).unwrap();
        let terminal = super::terminal_frame(&frame, false);
        assert!(connect::is_end_stream(&terminal));
        let value: serde_json::Value = serde_json::from_slice(&terminal[5..]).unwrap();
        assert_eq!(value["error"]["code"], code);
        assert_eq!(
            value["error"]["details"][0],
            serde_json::json!({"type":"test.RetryInfo", "value":"CAI="})
        );
        let switched = super::terminal_frame(&frame, true);
        let value: serde_json::Value = serde_json::from_slice(&switched[5..]).unwrap();
        assert_eq!(value["error"]["code"], "canceled");
    }
}

#[tokio::test]
async fn attach_serializes_prelude_flush_with_new_client_messages() {
    let handle = TransportHandle::pending("request-attach", "session-attach", "turn-attach");
    handle.send_client_message(b"old".to_vec()).await.unwrap();

    let old_started = Arc::new(Notify::new());
    let release_old = Arc::new(Notify::new());
    let sent = Arc::new(std::sync::Mutex::new(Vec::new()));
    let send = {
        let old_started = Arc::clone(&old_started);
        let release_old = Arc::clone(&release_old);
        let sent = Arc::clone(&sent);
        Arc::new(
            move |bytes: Vec<u8>| -> futures_util::future::BoxFuture<'static, crate::Result<()>> {
                let old_started = Arc::clone(&old_started);
                let release_old = Arc::clone(&release_old);
                let sent = Arc::clone(&sent);
                Box::pin(async move {
                    if bytes == b"old" {
                        old_started.notify_one();
                        release_old.notified().await;
                    }
                    sent.lock().unwrap().push(bytes);
                    Ok(())
                })
            },
        ) as crate::local_loop::bridge::test::ClientSend
    };
    let (turn, _frames) = test_turn(send).await;
    let attaching = {
        let handle = Arc::clone(&handle);
        tokio::spawn(async move { handle.attach(Arc::new(turn)).await })
    };
    tokio::time::timeout(std::time::Duration::from_secs(1), old_started.notified())
        .await
        .expect("the prelude flush must reach the client-message sender");

    let new_message = handle.send_client_message(b"new".to_vec());
    tokio::pin!(new_message);
    assert!(
        futures_util::poll!(new_message.as_mut()).is_pending(),
        "a new message must wait for the older prelude flush"
    );

    release_old.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(1), attaching)
        .await
        .expect("attach must finish after the gated prelude send")
        .unwrap();
    new_message.await.unwrap();
    assert_eq!(*sent.lock().unwrap(), [b"old".to_vec(), b"new".to_vec()]);
}

#[tokio::test]
async fn delivery_queued_before_attach_is_not_lost() {
    let handle = TransportHandle::pending("request-attach", "session-attach", "turn-attach");
    let delivered = Arc::new(Notify::new());
    let sent = Arc::new(std::sync::Mutex::new(Vec::new()));
    let send = {
        let delivered = Arc::clone(&delivered);
        let sent = Arc::clone(&sent);
        Arc::new(
            move |bytes: Vec<u8>| -> futures_util::future::BoxFuture<'static, crate::Result<()>> {
                let delivered = Arc::clone(&delivered);
                let sent = Arc::clone(&sent);
                Box::pin(async move {
                    sent.lock().unwrap().push(bytes);
                    delivered.notify_one();
                    Ok(())
                })
            },
        ) as crate::local_loop::bridge::test::ClientSend
    };
    let (turn, _frames) = test_turn(send).await;
    let send_guard = Arc::clone(&handle.client_send).lock_owned().await;

    let delivery = handle.send_client_message(b"queued".to_vec());
    tokio::pin!(delivery);
    assert!(futures_util::poll!(delivery.as_mut()).is_pending());
    let attach = handle.attach(Arc::new(turn));
    tokio::pin!(attach);
    assert!(futures_util::poll!(attach.as_mut()).is_pending());

    drop(send_guard);
    delivery.await.unwrap();
    attach.await;
    tokio::time::timeout(std::time::Duration::from_secs(1), delivered.notified())
        .await
        .expect("the queued message must be flushed by attach");
    assert_eq!(*sent.lock().unwrap(), [b"queued".to_vec()]);
    assert!(handle.client_input.lock().prelude.is_empty());
}

#[tokio::test]
async fn failed_prelude_flush_releases_delivery_for_new_messages() {
    let handle = TransportHandle::pending("request-attach", "session-attach", "turn-attach");
    handle.send_client_message(b"old".to_vec()).await.unwrap();
    let flush_failed = Arc::new(Notify::new());
    let attempted = Arc::new(std::sync::Mutex::new(Vec::new()));
    let send = {
        let flush_failed = Arc::clone(&flush_failed);
        let attempted = Arc::clone(&attempted);
        Arc::new(
            move |bytes: Vec<u8>| -> futures_util::future::BoxFuture<'static, crate::Result<()>> {
                let flush_failed = Arc::clone(&flush_failed);
                let attempted = Arc::clone(&attempted);
                Box::pin(async move {
                    let is_old = bytes == b"old";
                    attempted.lock().unwrap().push(bytes);
                    if is_old {
                        flush_failed.notify_one();
                        Err(crate::Error::Protocol("send-failed".into()))
                    } else {
                        Ok(())
                    }
                })
            },
        ) as crate::local_loop::bridge::test::ClientSend
    };
    let (turn, _frames) = test_turn(send).await;
    handle.attach(Arc::new(turn)).await;
    tokio::time::timeout(std::time::Duration::from_secs(1), flush_failed.notified())
        .await
        .expect("the prelude send must fail");

    tokio::time::timeout(
        std::time::Duration::from_secs(1),
        handle.send_client_message(b"new".to_vec()),
    )
    .await
    .expect("a failed flush must release the delivery lock")
    .unwrap();
    assert_eq!(
        *attempted.lock().unwrap(),
        [b"old".to_vec(), b"new".to_vec()]
    );
}
