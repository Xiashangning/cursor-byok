use super::*;

fn pending_stream(host: &HostContext, request_id: &str, id: &str) -> tokio::task::AbortHandle {
    let task = tokio::spawn(async {
        std::future::pending::<()>().await;
    });
    let abort = task.abort_handle();
    let (_lines, receiver) = mpsc::channel::<Result<String>>(1);
    let mut streams = host.streams.try_lock().expect("streams are idle");
    streams.insert(
        id.to_owned(),
        HostStream {
            request_id: request_id.to_owned(),
            lines: Arc::new(Mutex::new(receiver)),
            task,
        },
    );
    abort
}

/// The Result path removes only this invocation: its network streams are
/// aborted, other invocations keep their streams until they finish or stop.
#[tokio::test]
async fn result_completion_closes_only_that_invocations_network_streams() {
    let (_directory, store, recorder) = recorder(false, "stream-result").await;
    let host = host_with_recorder(store, recorder).await;
    let (sender, mut other_receiver) = mpsc::unbounded_channel();
    host.invocations.lock().await.insert(
        "other-invocation".into(),
        Arc::new(InvocationState {
            method: "provider.invoke".into(),
            generation: "test".into(),
            sender,
            cancellation: CancellationToken::new(),
            network_cancellation: CancellationToken::new(),
            recorder: None,
        }),
    );
    let own = pending_stream(&host, "invocation", "own-stream");
    let other = pending_stream(&host, "other-invocation", "other-stream");

    host.complete_invocation("invocation").await.unwrap();

    assert!(own.is_finished(), "the completed invocation stream aborts");
    assert!(!other.is_finished(), "unrelated streams keep running");
    assert_eq!(host.streams.lock().await.len(), 1);

    // stop() converges every remaining invocation through fail_generation(None).
    host.fail_generation(None, "plugin worker stopped").await;
    assert!(other.is_finished(), "stop aborts every remaining stream");
    assert!(host.streams.lock().await.is_empty());
    assert!(matches!(
        other_receiver.try_recv(),
        Ok(WorkerStreamItem::Result(Err(_)))
    ));
}
