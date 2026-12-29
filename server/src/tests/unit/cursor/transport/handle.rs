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

#[tokio::test(start_paused = true)]
async fn checkpoint_blob_activity_extends_the_first_output_idle_deadline() {
    use sha2::{Digest, Sha256};
    use std::time::Duration;

    let handle =
        TransportHandle::pending("request-hydration", "session-hydration", "turn-hydration");
    let mut output = handle.subscribe().expect("replay is available");
    let waiting = {
        let handle = handle.clone();
        tokio::spawn(async move { handle.wait_first_output_idle(Duration::from_secs(30)).await })
    };
    let hydration = {
        let handle = handle.clone();
        tokio::spawn(async move {
            for byte in [1_u8, 2, 3] {
                tokio::time::sleep(Duration::from_secs(20)).await;
                let bytes = vec![byte];
                let hash = hex::encode(Sha256::digest(&bytes));
                let request = {
                    let handle = handle.clone();
                    tokio::spawn(async move { handle.request_client_blob(&hash).await })
                };
                let frame = output.recv().await.expect("client KV request is emitted");
                let message: pb::AgentServerMessage = connect::decode_unary(&frame).unwrap();
                let Some(pb::agent_server_message::Message::KvServerMessage(kv)) = message.message
                else {
                    panic!("expected a KV server message");
                };
                handle
                    .send_client_message(blob_response(kv.id, Some(bytes.clone())))
                    .await
                    .unwrap();
                assert_eq!(request.await.unwrap().unwrap(), bytes);
            }
            tokio::time::sleep(Duration::from_secs(20)).await;
            handle.mark_first_output();
        })
    };
    hydration.await.unwrap();
    assert!(
        waiting.await.unwrap(),
        "active checkpoint hydration must not hit the first-output idle deadline"
    );

    let inactive =
        TransportHandle::pending("request-inactive", "session-inactive", "turn-inactive");
    assert!(
        !inactive
            .wait_first_output_idle(Duration::from_secs(30))
            .await,
        "a route with no output or hydration activity must still time out"
    );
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
    handle.fail_terminal("switch-retry-required").await;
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

struct CatalogOnce(std::sync::atomic::AtomicUsize);
impl crate::provider::Provider for CatalogOnce {
    fn plugin_catalog(
        &self,
    ) -> futures_util::future::BoxFuture<'_, crate::Result<Vec<crate::model::PluginModelDescriptor>>>
    {
        Box::pin(async {
            if self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                Ok(vec![])
            } else {
                Err(crate::Error::Config(
                    "plugin unavailable after RunReady".into(),
                ))
            }
        })
    }
    fn stream(
        &self,
        _: crate::model::ModelInvocation,
        _: tokio_util::sync::CancellationToken,
    ) -> crate::provider::ProviderStream {
        panic!("no inference expected")
    }
}

struct ReadySink(std::sync::Mutex<Vec<String>>);
impl crate::local_loop::inference::FrameSink for ReadySink {
    fn id(&self) -> &str {
        "l"
    }
    fn send(
        &self,
        frame: crate::local_loop::OutboundFrame,
    ) -> futures_util::future::BoxFuture<'_, Result<(), crate::local_loop::ipc::Error>> {
        Box::pin(async move {
            use crate::local_loop::{ipc, FrameType};
            let frame = ipc::decode_frame(&frame.encode()?, ipc::Direction::RustToNode)?;
            if frame.kind() == FrameType::InferenceRunReady {
                let ready = crate::cursor::protocol::proto::inference::aiserver::v1::RunInferenceRunReady::decode(frame.binary().unwrap()).unwrap();
                *self.0.lock().unwrap() = ready
                    .prompt_model_metadata
                    .unwrap()
                    .subagent_model_config
                    .unwrap()
                    .models
                    .into_iter()
                    .map(|m| m.slug)
                    .collect();
            }
            Ok(())
        })
    }
}

#[tokio::test]
async fn task_launch_uses_the_catalog_advertised_before_model_settings_changed() {
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    let config = crate::model::ModelConfig {
        model_id: "normal".into(),
        fast_model_id: "fast-upstream".into(),
        base_url: "https://example.org".into(),
        api_key: "test".into(),
        display_name: "Child".into(),
        tooltip_data: "Child model".into(),
        context_options: vec!["200k".into(), "1m".into()],
        effort_options: vec!["none".into(), "high".into()],
        ..Default::default()
    };
    let config = crate::model_catalog::test_support::create_model(&store, &config.into_input())
        .await
        .unwrap();
    let id = config.model_hash.clone();
    let provider = Arc::new(CatalogOnce(Default::default()));
    let service =
        crate::local_loop::inference::InferenceService::new(store.clone(), provider.clone());
    let registry = TransportRegistry::test_new(store.clone(), provider.clone());
    let (turn, _frames) = crate::local_loop::bridge::test::turn(
        registry.bridge().clone(),
        "r",
        "s",
        "t",
        Arc::new(|_| Box::pin(async { Ok(()) })),
    );
    use crate::local_loop::{ipc, FrameType, OutboundFrame};
    let selection = crate::model::ModelSelection::Local {
        id: id.clone(),
        parameters: Default::default(),
    };
    let fingerprint =
        crate::local_loop::metadata::ResolvedModel::builtin(selection.clone(), &config).fingerprint;
    let frame = OutboundFrame::from_node(FrameType::InferenceRunRequest, "l")
        .value("correlation_id", serde_json::json!(1))
        .string("inference_run_id", "run")
        .string("request_id", "r")
        .string("session_id", "s")
        .value("model_selection", serde_json::to_value(selection).unwrap())
        .string("model_config_fingerprint", fingerprint)
        .binary(
            crate::cursor::protocol::proto::inference::aiserver::v1::RunInferenceRunRequest {
                conversation_id: "s".into(),
                agent_mode: Some("agent".into()),
                ..Default::default()
            }
            .encode_to_vec(),
        );
    let ready = Arc::new(ReadySink(Default::default()));
    service
        .handle_run_request(
            &ipc::decode_frame(&frame.encode().unwrap(), ipc::Direction::NodeToRust).unwrap(),
            ready.clone(),
            Some(&turn.model_directory),
        )
        .await
        .unwrap();
    let mut updated = config.into_input();
    updated.context_options = vec!["200k".into()];
    updated.effort_options = vec!["none".into()];
    updated.fast_model_id.clear();
    crate::model_catalog::test_support::update_model(&store, &id, &updated)
        .await
        .unwrap();
    for (model, resume, context, effort, fast) in [
        (format!("{id}-1m-high-fast"), None, "1m", "high", "true"),
        (
            format!("{id}-200k-none"),
            Some("child"),
            "200k",
            "none",
            "false",
        ),
    ] {
        assert!(ready.0.lock().unwrap().contains(&model));
        let message = pb::AgentServerMessage {
            message: Some(pb::agent_server_message::Message::ExecServerMessage(
                pb::ExecServerMessage {
                    message: Some(pb::exec_server_message::Message::SubagentArgs(
                        pb::SubagentArgs {
                            model_id: model,
                            resume_agent_id: resume.map(str::to_owned),
                            prompt: "keep this".into(),
                            ..Default::default()
                        },
                    )),
                    ..Default::default()
                },
            )),
            ..Default::default()
        };
        let wire = super::encode_client_output(&turn, message).unwrap();
        let decoded: pb::AgentServerMessage = connect::decode_unary(&wire).unwrap();
        let Some(pb::agent_server_message::Message::ExecServerMessage(exec)) = decoded.message
        else {
            panic!("expected exec")
        };
        let Some(pb::exec_server_message::Message::SubagentArgs(child)) = exec.message else {
            panic!("expected child")
        };
        assert_eq!(child.model_id, id);
        assert_eq!(
            child
                .model_parameters
                .iter()
                .map(|p| (p.id.as_str(), p.value.as_str()))
                .collect::<Vec<_>>(),
            [("context", context), ("reasoning", effort), ("fast", fast)]
        );
        assert_eq!(child.resume_agent_id.as_deref(), resume);
        assert_eq!(child.prompt, "keep this");
    }
    assert_eq!(provider.0.load(std::sync::atomic::Ordering::SeqCst), 1);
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
            .string("session_id", "s")
            .string("turn_id", "t")
            .string("event_id", "1")
            .string("outcome", "error")
            .string("reason", "provider-failure")
            .value(
                "drain",
                serde_json::json!({"status": "drained", "pending_exec_ids": []}),
            )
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

#[tokio::test]
async fn send_client_message_keeps_cancel_action_bytes_and_skips_a_control_cancel() {
    let handle = TransportHandle::pending("request-attach", "session-attach", "turn-attach");
    let sent = Arc::new(std::sync::Mutex::new(Vec::new()));
    let send = {
        let sent = Arc::clone(&sent);
        Arc::new(
            move |bytes: Vec<u8>| -> futures_util::future::BoxFuture<'static, crate::Result<()>> {
                let sent = Arc::clone(&sent);
                Box::pin(async move {
                    sent.lock().unwrap().push(bytes);
                    Ok(())
                })
            },
        ) as crate::local_loop::bridge::test::ClientSend
    };
    let (turn, _frames) = test_turn(send).await;
    handle.attach(Arc::new(turn)).await;

    let bytes = pb::AgentClientMessage {
        message: Some(pb::agent_client_message::Message::ConversationAction(
            pb::ConversationAction {
                action: Some(pb::conversation_action::Action::CancelAction(
                    pb::CancelAction {
                        reason: "user".into(),
                        interrupted_pending_tool_call_resolutions: Some(
                            pb::InterruptedPendingToolCallResolutions {
                                resolutions: vec![pb::InterruptedPendingToolCallResolution {
                                    tool_call_id: "task-call-1".into(),
                                    resolution: Some(
                                        pb::interrupted_pending_tool_call_resolution::Resolution::TaskResult(
                                            pb::TaskResult {
                                                result: Some(pb::task_result::Result::Success(
                                                    pb::TaskSuccess::default(),
                                                )),
                                            },
                                        ),
                                    ),
                                }],
                            },
                        ),
                    },
                )),
                ..Default::default()
            },
        )),
    }
    .encode_to_vec();

    handle.send_client_message(bytes.clone()).await.unwrap();

    assert_eq!(*sent.lock().unwrap(), [bytes]);
    assert!(
        handle.cancel_reasons_for_test().is_empty(),
        "client CancelAction bytes must not enter the control-cancel path"
    );
}

fn node_turn_frame(value: serde_json::Value) -> crate::local_loop::Frame {
    let body = serde_json::to_vec(&value).unwrap();
    let mut wire = Vec::with_capacity(body.len() + 4);
    wire.extend_from_slice(&(body.len() as u32).to_be_bytes());
    wire.extend_from_slice(&body);
    crate::local_loop::ipc::decode_frame(&wire, crate::local_loop::ipc::Direction::NodeToRust)
        .unwrap()
}

#[tokio::test]
async fn a_generic_control_error_during_a_live_turn_is_not_terminal() {
    let handle = TransportHandle::pending("request-live", "session-live", "turn-live");
    let mut output = handle.subscribe().unwrap();
    let send = Arc::new(|_| {
        Box::pin(async { Ok(()) }) as futures_util::future::BoxFuture<'static, crate::Result<()>>
    }) as crate::local_loop::bridge::test::ClientSend;
    let (turn, sender) = test_turn(send).await;
    handle.attach(Arc::new(turn)).await;

    let error = node_turn_frame(serde_json::json!({
        "protocol_version": 2,
        "type": "error",
        "lifecycle_id": "l",
        "code": "protocol-error",
        "message": "control only",
        "retry": "never",
        "request_id": "request-live",
        "turn_id": "turn-live"
    }));
    sender.send(error).await.unwrap();
    let message = node_turn_frame(serde_json::json!({
        "protocol_version": 2,
        "type": "server_message",
        "lifecycle_id": "l",
        "request_id": "request-live",
        "session_id": "session-live",
        "turn_id": "turn-live",
        "event_id": "1",
        "data_base64": ""
    }));
    sender.send(message).await.unwrap();
    let terminal = node_turn_frame(serde_json::json!({
        "protocol_version": 2,
        "type": "turn_end",
        "lifecycle_id": "l",
        "request_id": "request-live",
        "session_id": "session-live",
        "turn_id": "turn-live",
        "event_id": "2",
        "outcome": "completed",
        "reason": "completed",
        "drain": {"status": "drained", "pending_exec_ids": []},
        "usage": null,
        "error": null
    }));
    sender.send(terminal).await.unwrap();

    let mut frames = Vec::new();
    while let Ok(Some(frame)) =
        tokio::time::timeout(std::time::Duration::from_secs(1), output.recv()).await
    {
        frames.push(frame);
        if connect::is_end_stream(frames.last().unwrap()) {
            break;
        }
    }
    assert!(
        frames.len() >= 2,
        "the server message must be delivered before the terminal"
    );
    let last = frames.last().unwrap();
    assert!(connect::is_end_stream(last));
    assert_eq!(handle.terminal().as_deref(), Some(last.as_ref()));
}

#[tokio::test]
async fn a_claimed_failure_terminal_ignores_a_late_turn_end() {
    let handle = TransportHandle::pending("request-claimed", "session-claimed", "turn-claimed");
    let mut output = handle.subscribe().unwrap();
    handle.fail_terminal("pre-dispatch failure").await;
    let terminal = tokio::time::timeout(std::time::Duration::from_secs(1), output.recv())
        .await
        .expect("failure terminal is emitted")
        .expect("output frame");
    assert_eq!(handle.terminal().as_deref(), Some(terminal.as_ref()));

    let send = Arc::new(|_| {
        Box::pin(async { Ok(()) }) as futures_util::future::BoxFuture<'static, crate::Result<()>>
    }) as crate::local_loop::bridge::test::ClientSend;
    let (turn, sender) = test_turn(send).await;
    handle.attach(Arc::new(turn)).await;
    let late = node_turn_frame(serde_json::json!({
        "protocol_version": 2,
        "type": "turn_end",
        "lifecycle_id": "l",
        "request_id": "request-claimed",
        "session_id": "session-claimed",
        "turn_id": "turn-claimed",
        "event_id": "1",
        "outcome": "completed",
        "reason": "completed",
        "drain": {"status": "drained", "pending_exec_ids": []},
        "usage": null,
        "error": null
    }));
    sender.send(late).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(
        handle.terminal().as_deref(),
        Some(terminal.as_ref()),
        "a late turn_end must not replace the claimed failure terminal"
    );
    match tokio::time::timeout(std::time::Duration::from_millis(100), output.recv()).await {
        Err(_) | Ok(None) => {}
        Ok(Some(_)) => panic!("a second terminal was emitted"),
    }
}

#[tokio::test]
async fn before_terminal_returns_the_worktree_cleanup_outcome() {
    let handle = TransportHandle::pending("request-outcome", "session-outcome", "turn-outcome");
    handle.on_before_terminal(|_, _, _| {
        Box::pin(async { crate::worktree::WorktreeCleanupOutcome::RetainedDirty })
    });
    assert_eq!(
        handle.run_before_terminal(false, false, false).await,
        Some(crate::worktree::WorktreeCleanupOutcome::RetainedDirty)
    );
}

#[tokio::test(start_paused = true)]
async fn a_hanging_before_terminal_callback_is_bounded_on_the_failure_path() {
    let handle = TransportHandle::pending("request-cleanup", "session-cleanup", "turn-cleanup");
    let mut output = handle.subscribe().unwrap();
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    handle.on_before_terminal(move |_, _, _| {
        counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::pin(std::future::pending::<
            crate::worktree::WorktreeCleanupOutcome,
        >())
    });
    let started = tokio::time::Instant::now();
    handle.fail_terminal("pre-dispatch failure").await;
    assert!(started.elapsed() >= crate::worktree::WORKTREE_CLEANUP_BUDGET);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    let terminal = output
        .recv()
        .await
        .expect("terminal is published after the bound");
    assert!(connect::is_end_stream(&terminal));
    handle.fail_terminal("second failure").await;
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_hanging_before_terminal_callback_is_bounded_on_the_normal_pump() {
    let handle = TransportHandle::pending("request-pump", "session-pump", "turn-pump");
    handle.set_before_terminal_budget_for_test(std::time::Duration::from_millis(20));
    let mut output = handle.subscribe().unwrap();
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    handle.on_before_terminal(move |_, _, _| {
        counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::pin(std::future::pending::<
            crate::worktree::WorktreeCleanupOutcome,
        >())
    });
    let send = Arc::new(|_| {
        Box::pin(async { Ok(()) }) as futures_util::future::BoxFuture<'static, crate::Result<()>>
    }) as crate::local_loop::bridge::test::ClientSend;
    let (turn, sender) = test_turn(send).await;
    handle.attach(Arc::new(turn)).await;
    let terminal = node_turn_frame(serde_json::json!({
        "protocol_version": 2,
        "type": "turn_end",
        "lifecycle_id": "l",
        "request_id": "request-pump",
        "session_id": "session-pump",
        "turn_id": "turn-pump",
        "event_id": "1",
        "outcome": "completed",
        "reason": "completed",
        "drain": {"status": "drained", "pending_exec_ids": []},
        "usage": null,
        "error": null
    }));
    let started = tokio::time::Instant::now();
    sender.send(terminal).await.unwrap();
    let mut last = None;
    while let Some(frame) = output.recv().await {
        let ended = connect::is_end_stream(&frame);
        last = Some(frame);
        if ended {
            break;
        }
    }
    assert!(
        last.is_some(),
        "a terminal must still be published after the bound"
    );
    assert!(started.elapsed() >= std::time::Duration::from_millis(20));
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[tokio::test]
async fn turn_end_drain_controls_cleanup_safety_through_the_real_pump() {
    for (outcome, reason, error, drain, expected_completed, expected_safe) in [
        (
            "cancelled",
            "user",
            serde_json::json!({"code": "request-cancelled", "message": "cancelled", "retry": "never"}),
            serde_json::json!({"status": "drained", "pending_exec_ids": []}),
            false,
            true,
        ),
        (
            "cancelled",
            "lifecycle-ended",
            serde_json::json!({"code": "request-cancelled", "message": "cancelled", "retry": "never"}),
            serde_json::json!({"status": "timeout", "pending_exec_ids": [7]}),
            false,
            false,
        ),
        (
            "cancelled",
            "client-disconnected",
            serde_json::json!({"code": "client-disconnected", "message": "client disconnected", "retry": "never"}),
            serde_json::json!({"status": "disconnected", "pending_exec_ids": [7]}),
            false,
            false,
        ),
        (
            "completed",
            "completed",
            serde_json::Value::Null,
            serde_json::json!({"status": "timeout", "pending_exec_ids": [7]}),
            true,
            false,
        ),
    ] {
        let handle = TransportHandle::pending("request-drain", "session-drain", "turn-drain");
        let mut output = handle.subscribe().unwrap();
        let seen = Arc::new(std::sync::Mutex::new(None));
        let observed = Arc::clone(&seen);
        handle.on_before_terminal(move |completed, process_lost, cleanup_safe| {
            *observed.lock().unwrap() = Some((completed, process_lost, cleanup_safe));
            Box::pin(async { crate::worktree::WorktreeCleanupOutcome::Cleaned })
        });
        let send = Arc::new(|_| {
            Box::pin(async { Ok(()) })
                as futures_util::future::BoxFuture<'static, crate::Result<()>>
        }) as crate::local_loop::bridge::test::ClientSend;
        let (turn, sender) = test_turn(send).await;
        handle.attach(Arc::new(turn)).await;
        let terminal = node_turn_frame(serde_json::json!({
            "protocol_version": 2,
            "type": "turn_end",
            "lifecycle_id": "l",
            "request_id": "request-drain",
            "session_id": "session-drain",
            "turn_id": "turn-drain",
            "event_id": "1",
            "outcome": outcome,
            "reason": reason,
            "drain": drain,
            "usage": null,
            "error": error
        }));
        sender.send(terminal).await.unwrap();
        let mut framed = false;
        while let Some(frame) = output.recv().await {
            if connect::is_end_stream(&frame) {
                framed = true;
                break;
            }
        }
        assert!(framed, "terminal was not published for {drain}");
        assert_eq!(
            *seen.lock().unwrap(),
            Some((expected_completed, false, expected_safe)),
            "{drain}"
        );
        assert_eq!(handle.turn_end_cleanup_safe(), expected_safe, "{drain}");
    }
}

fn turn_end_value(
    outcome: &str,
    reason: &str,
    drain: serde_json::Value,
    error: serde_json::Value,
) -> crate::local_loop::Frame {
    node_turn_frame(serde_json::json!({
        "protocol_version": 2,
        "type": "turn_end",
        "lifecycle_id": "l",
        "request_id": "r",
        "session_id": "s",
        "turn_id": "t",
        "event_id": "1",
        "outcome": outcome,
        "reason": reason,
        "drain": drain,
        "usage": null,
        "error": error
    }))
}

#[test]
fn turn_end_external_mapping_stays_frozen_for_reasons_and_drain() {
    for drain in [
        serde_json::json!({"status": "drained", "pending_exec_ids": []}),
        serde_json::json!({"status": "timeout", "pending_exec_ids": [7]}),
        serde_json::json!({"status": "disconnected", "pending_exec_ids": [7]}),
    ] {
        let frame = turn_end_value("completed", "completed", drain, serde_json::Value::Null);
        assert_eq!(
            super::terminal_frame(&frame, false),
            connect::encode_end_stream()
        );
    }
    for reason in [
        "user",
        "client-disconnected",
        "model-switch",
        "shutdown",
        "superseded",
        "lifecycle-ended",
        "timeout",
    ] {
        let frame = turn_end_value(
            "cancelled",
            reason,
            serde_json::json!({"status": "drained", "pending_exec_ids": []}),
            serde_json::json!({"code": "request-cancelled", "message": "cancelled", "retry": "never"}),
        );
        let terminal = super::terminal_frame(&frame, false);
        let value: serde_json::Value = serde_json::from_slice(&terminal[5..]).unwrap();
        assert_eq!(value["error"]["code"], "canceled", "{reason}");
    }
    for (reason, code, expected) in [
        ("provider-failure", "unavailable", "unavailable"),
        ("protocol-failure", "protocol-error", "internal"),
        ("recovery-timeout", "unavailable", "unavailable"),
        ("internal-error", "internal", "internal"),
    ] {
        let error = serde_json::json!({
            "code": code, "message": "failed", "retry": "new-request"
        });
        let frame = turn_end_value(
            "error",
            reason,
            serde_json::json!({"status": "drained", "pending_exec_ids": []}),
            error,
        );
        let terminal = super::terminal_frame(&frame, false);
        let value: serde_json::Value = serde_json::from_slice(&terminal[5..]).unwrap();
        assert_eq!(value["error"]["code"], expected, "{reason}");
        assert_eq!(value["error"]["message"], "failed", "{reason}");
    }
    let provider = turn_end_value(
        "error",
        "provider-failure",
        serde_json::json!({"status": "drained", "pending_exec_ids": []}),
        serde_json::json!({"code": "unavailable", "message": "upstream", "retry": "new-request"}),
    );
    assert!(!super::is_process_loss_terminal(&provider));
    let process_loss = turn_end_value(
        "error",
        "protocol-failure",
        serde_json::json!({"status": "not_applicable", "pending_exec_ids": []}),
        serde_json::json!({"code": "unavailable", "message": "local-loop-unavailable", "retry": "new-request"}),
    );
    assert!(super::is_process_loss_terminal(&process_loss));
    let shutdown_timeout = turn_end_value(
        "error",
        "protocol-failure",
        serde_json::json!({"status": "not_applicable", "pending_exec_ids": []}),
        serde_json::json!({"code": "unavailable", "message": "local-loop-shutdown-timeout", "retry": "new-request"}),
    );
    assert!(super::is_process_loss_terminal(&shutdown_timeout));
}
