use super::*;

fn request_usage(inbox: &OrderedInbox) -> (usize, usize) {
    let budget = inbox.budget.lock();
    (budget.frames, budget.bytes)
}

fn process_usage(budget: &ProcessInboxBudget) -> (usize, usize) {
    let state = budget.state.lock();
    (state.frames, state.bytes)
}

fn assert_protocol_error(error: &Error, code: &str) {
    match error {
        Error::Protocol(message) => assert_eq!(message, code),
        other => panic!("expected protocol error {code}, got {other}"),
    }
}

async fn wait_until_accepted(inbox: &OrderedInbox, seqno: i64) {
    tokio::time::timeout(Duration::from_secs(1), async {
        while !inbox.was_accepted(seqno) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[test]
fn contiguous_ready_frames_enforce_the_64_frame_limit() {
    let budget = ProcessInboxBudget::new();
    let inbox = OrderedInbox::with_process_budget(Arc::clone(&budget));
    inbox.mark_initial(0);
    for seqno in 1..=MAX_INBOX_FRAMES as i64 {
        assert_eq!(inbox.insert(seqno, vec![1]).unwrap(), Insert::Ready);
    }
    assert_eq!(request_usage(&inbox), (MAX_INBOX_FRAMES, MAX_INBOX_FRAMES));
    assert_eq!(process_usage(&budget), (MAX_INBOX_FRAMES, MAX_INBOX_FRAMES));

    let error = inbox
        .insert(MAX_INBOX_FRAMES as i64 + 1, vec![1])
        .unwrap_err();
    assert_protocol_error(&error, "local-inbox-overflow");
    assert!(inbox.is_closed());
    assert_eq!(request_usage(&inbox), (0, 0));
    assert_eq!(process_usage(&budget), (0, 0));
}

#[test]
fn ready_frames_enforce_the_exact_request_byte_boundary() {
    let inbox = OrderedInbox::with_limits(MAX_INBOX_FRAMES, 8, None);
    inbox.mark_initial(0);
    assert_eq!(inbox.insert(1, vec![0; 3]).unwrap(), Insert::Ready);
    assert_eq!(inbox.insert(2, vec![0; 5]).unwrap(), Insert::Ready);
    assert_eq!(request_usage(&inbox), (2, 8));

    let error = inbox.insert(3, vec![0]).unwrap_err();
    assert_protocol_error(&error, "local-inbox-overflow");
    assert_eq!(request_usage(&inbox), (0, 0));
}

#[test]
fn process_budget_covers_ready_frame_and_byte_totals() {
    let frame_budget = ProcessInboxBudget::with_limits(2, 10);
    let first = OrderedInbox::with_process_budget(Arc::clone(&frame_budget));
    let second = OrderedInbox::with_process_budget(Arc::clone(&frame_budget));
    first.mark_initial(0);
    second.mark_initial(0);
    first.insert(1, vec![0; 5]).unwrap();
    second.insert(1, vec![0; 5]).unwrap();
    assert_eq!(process_usage(&frame_budget), (2, 10));

    let third = OrderedInbox::with_process_budget(Arc::clone(&frame_budget));
    third.mark_initial(0);
    let error = third.insert(1, Vec::new()).unwrap_err();
    assert_protocol_error(&error, "local-inbox-overflow");
    assert_eq!(process_usage(&frame_budget), (2, 10));
    second.close();
    assert_eq!(process_usage(&frame_budget), (1, 5));
    third.close();

    let byte_budget = ProcessInboxBudget::with_limits(3, 9);
    let first = OrderedInbox::with_process_budget(Arc::clone(&byte_budget));
    let second = OrderedInbox::with_process_budget(Arc::clone(&byte_budget));
    first.mark_initial(0);
    second.mark_initial(0);
    first.insert(1, vec![0; 5]).unwrap();
    let error = second.insert(1, vec![0; 5]).unwrap_err();
    assert_protocol_error(&error, "local-inbox-overflow");
    assert_eq!(process_usage(&byte_budget), (1, 5));
    first.close();
    assert_eq!(process_usage(&byte_budget), (0, 0));
}

#[test]
fn close_releases_ready_and_pending_reservations() {
    let process = ProcessInboxBudget::with_limits(3, 20);
    let inbox = OrderedInbox::with_process_budget(Arc::clone(&process));
    inbox.mark_initial(0);
    inbox.insert(1, vec![0; 4]).unwrap();
    inbox.insert(3, vec![0; 6]).unwrap();
    assert_eq!(request_usage(&inbox), (2, 10));
    assert_eq!(process_usage(&process), (2, 10));

    inbox.close();
    assert_eq!(request_usage(&inbox), (0, 0));
    assert_eq!(process_usage(&process), (0, 0));
}

#[test]
fn out_of_order_frames_are_delivered_once_in_sequence() {
    let inbox = OrderedInbox::default();
    inbox.mark_initial(0);
    assert_eq!(inbox.insert(2, b"two".to_vec()).unwrap(), Insert::Buffered);
    assert_eq!(inbox.insert(1, b"one".to_vec()).unwrap(), Insert::Ready);
    let frames = inbox.drain();
    assert_eq!(
        frames
            .iter()
            .map(|frame| (frame.seqno, frame.bytes.as_slice()))
            .collect::<Vec<_>>(),
        [(1, b"one".as_slice()), (2, b"two".as_slice())]
    );
    assert_eq!(inbox.insert(2, b"two".to_vec()).unwrap(), Insert::Duplicate);
    assert!(inbox.drain().is_empty());
    inbox.close();
    assert_eq!(inbox.insert(2, b"two".to_vec()).unwrap(), Insert::Duplicate);
}

#[test]
fn process_budget_is_shared_and_released_on_close() {
    let budget = ProcessInboxBudget::with_limits(2, 10);
    let first = OrderedInbox::with_process_budget(Arc::clone(&budget));
    let second = OrderedInbox::with_process_budget(Arc::clone(&budget));
    first.mark_initial(0);
    second.mark_initial(0);
    assert_eq!(
        first.insert(2, b"12345".to_vec()).unwrap(),
        Insert::Buffered
    );
    assert_eq!(
        second.insert(2, b"12345".to_vec()).unwrap(),
        Insert::Buffered
    );
    let third = OrderedInbox::with_process_budget(Arc::clone(&budget));
    third.mark_initial(0);
    assert!(third.insert(2, b"x".to_vec()).is_err());
    second.close();
    let fourth = OrderedInbox::with_process_budget(budget);
    fourth.mark_initial(0);
    assert_eq!(fourth.insert(2, b"x".to_vec()).unwrap(), Insert::Buffered);
}

#[test]
fn conflicting_pending_duplicates_and_closed_appends_fail() {
    let inbox = OrderedInbox::default();
    inbox.mark_initial(0);
    assert_eq!(
        inbox.insert(2, b"first".to_vec()).unwrap(),
        Insert::Buffered
    );
    assert_eq!(
        inbox.insert(2, b"first".to_vec()).unwrap(),
        Insert::Duplicate
    );
    assert!(inbox.insert(2, b"different".to_vec()).is_err());
    inbox.close();
    let error = inbox.insert(1, b"late".to_vec()).unwrap_err();
    assert!(error.to_string().contains("stale-request"));
}

#[test]
fn per_request_pending_capacity_fails_closed() {
    let inbox = OrderedInbox::default();
    inbox.mark_initial(0);
    for seqno in 2..=MAX_INBOX_FRAMES as i64 + 1 {
        assert_eq!(
            inbox.insert(seqno, vec![seqno as u8]).unwrap(),
            Insert::Buffered
        );
    }
    let error = inbox
        .insert(MAX_INBOX_FRAMES as i64 + 2, b"overflow".to_vec())
        .unwrap_err();
    assert!(error.to_string().contains("local-inbox-overflow"));
    assert!(inbox.is_closed());
}

#[tokio::test]
async fn successful_delivery_releases_request_and_process_budget() {
    let process = ProcessInboxBudget::with_limits(1, 5);
    let inbox = OrderedInbox::with_limits(1, 5, Some(Arc::clone(&process)));
    inbox.mark_initial(0);
    for seqno in 1..=2 {
        inbox
            .deliver(seqno, vec![0; 5], |_| async { Ok(()) })
            .await
            .unwrap();
        assert_eq!(request_usage(&inbox), (0, 0));
        assert_eq!(process_usage(&process), (0, 0));
    }
}

#[tokio::test]
async fn public_deliver_rejects_the_65th_frame_before_the_gated_send_is_released() {
    let process = ProcessInboxBudget::new();
    let inbox = Arc::new(OrderedInbox::with_process_budget(Arc::clone(&process)));
    inbox.mark_initial(0);
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let first = tokio::spawn({
        let inbox = Arc::clone(&inbox);
        let entered = Arc::clone(&entered);
        let release = Arc::clone(&release);
        async move {
            inbox
                .deliver(1, vec![1], move |_| {
                    let entered = Arc::clone(&entered);
                    let release = Arc::clone(&release);
                    async move {
                        entered.notify_one();
                        release.notified().await;
                        Ok(())
                    }
                })
                .await
        }
    });
    entered.notified().await;

    let mut waiting = Vec::new();
    for seqno in 2..=MAX_INBOX_FRAMES as i64 {
        waiting.push(tokio::spawn({
            let inbox = Arc::clone(&inbox);
            async move {
                inbox
                    .deliver(seqno, vec![1], |_| async {
                        panic!("a frame closed by overflow must not reach send")
                    })
                    .await
            }
        }));
        wait_until_accepted(&inbox, seqno).await;
    }
    assert_eq!(
        process_usage(&process),
        (MAX_INBOX_FRAMES, MAX_INBOX_FRAMES)
    );

    let error = tokio::time::timeout(
        Duration::from_millis(100),
        inbox.deliver(MAX_INBOX_FRAMES as i64 + 1, vec![1], |_| async {
            panic!("the overflowing frame must not reach send")
        }),
    )
    .await
    .expect("overflow is rejected while the first send is still gated")
    .unwrap_err();
    assert_protocol_error(&error, "local-inbox-overflow");
    assert!(inbox.is_closed());
    assert_eq!(request_usage(&inbox), (1, 1));
    assert_eq!(process_usage(&process), (1, 1));

    release.notify_one();
    tokio::time::timeout(Duration::from_secs(1), first)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    for task in waiting {
        let error = tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert_protocol_error(&error, "stale-request");
    }
    assert_eq!(request_usage(&inbox), (0, 0));
    assert_eq!(process_usage(&process), (0, 0));
}

#[tokio::test]
async fn cancelling_an_in_flight_send_releases_its_reservation() {
    let process = ProcessInboxBudget::with_limits(1, 8);
    let inbox = Arc::new(OrderedInbox::with_process_budget(Arc::clone(&process)));
    inbox.mark_initial(0);
    let entered = Arc::new(Notify::new());
    let task = tokio::spawn({
        let inbox = Arc::clone(&inbox);
        let entered = Arc::clone(&entered);
        async move {
            inbox
                .deliver(1, vec![0; 8], move |_| {
                    let entered = Arc::clone(&entered);
                    async move {
                        entered.notify_one();
                        std::future::pending::<Result<()>>().await
                    }
                })
                .await
        }
    });
    entered.notified().await;
    assert_eq!(request_usage(&inbox), (1, 8));
    assert_eq!(process_usage(&process), (1, 8));

    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert_eq!(request_usage(&inbox), (0, 0));
    assert_eq!(process_usage(&process), (0, 0));

    let next = OrderedInbox::with_process_budget(Arc::clone(&process));
    next.mark_initial(0);
    assert_eq!(next.insert(1, vec![0; 8]).unwrap(), Insert::Ready);
    next.close();
}

#[tokio::test]
async fn a_failed_send_releases_budget_and_closes_the_inbox() {
    let process = ProcessInboxBudget::with_limits(1, 8);
    let inbox = OrderedInbox::with_process_budget(Arc::clone(&process));
    inbox.mark_initial(0);
    let error = inbox
        .deliver(1, vec![0; 8], |_| async {
            Err(Error::Protocol("send-failed".into()))
        })
        .await
        .unwrap_err();
    assert_protocol_error(&error, "send-failed");
    assert!(inbox.is_closed());
    assert_eq!(request_usage(&inbox), (0, 0));
    assert_eq!(process_usage(&process), (0, 0));
}

#[tokio::test]
async fn concurrent_appends_send_in_seqno_order() {
    let inbox = Arc::new(OrderedInbox::default());
    inbox.mark_initial(0);
    let sent = Arc::new(std::sync::Mutex::new(Vec::new()));
    let second = tokio::spawn(deliver_recorded(
        Arc::clone(&inbox),
        2,
        b"two".to_vec(),
        Arc::clone(&sent),
    ));
    tokio::time::timeout(Duration::from_secs(1), async {
        while !inbox.was_accepted(2) {
            tokio::task::yield_now().await;
        }
        for _ in 0..4 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let first = tokio::spawn(deliver_recorded(
        Arc::clone(&inbox),
        1,
        b"one".to_vec(),
        Arc::clone(&sent),
    ));
    tokio::time::timeout(Duration::from_secs(1), async {
        first.await.unwrap().unwrap();
        second.await.unwrap().unwrap();
    })
    .await
    .unwrap();
    assert_eq!(*sent.lock().unwrap(), [1, 2]);
}

async fn deliver_recorded(
    inbox: Arc<OrderedInbox>,
    seqno: i64,
    bytes: Vec<u8>,
    sent: Arc<std::sync::Mutex<Vec<i64>>>,
) -> Result<()> {
    inbox
        .deliver(seqno, bytes, |bytes| {
            let sent = Arc::clone(&sent);
            async move {
                sent.lock().unwrap().push(seqno_for(&bytes));
                Ok(())
            }
        })
        .await
}

fn seqno_for(bytes: &[u8]) -> i64 {
    match bytes {
        b"one" => 1,
        b"two" => 2,
        _ => panic!("unexpected frame"),
    }
}

#[tokio::test]
async fn one_request_waiting_in_send_does_not_block_another_request() {
    let first = Arc::new(OrderedInbox::default());
    let second = Arc::new(OrderedInbox::default());
    first.mark_initial(0);
    second.mark_initial(0);
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let first_task = {
        let first = Arc::clone(&first);
        let entered = Arc::clone(&entered);
        let release = Arc::clone(&release);
        tokio::spawn(async move {
            first
                .deliver(1, b"first".to_vec(), |_| async {
                    entered.notify_one();
                    release.notified().await;
                    Ok(())
                })
                .await
        })
    };
    entered.notified().await;
    tokio::time::timeout(Duration::from_secs(1), async {
        second
            .deliver(1, b"second".to_vec(), |_| async { Ok(()) })
            .await
            .unwrap();
    })
    .await
    .unwrap();
    release.notify_one();
    first_task.await.unwrap().unwrap();
}

#[tokio::test(start_paused = true)]
async fn an_unfilled_gap_times_out_without_calling_send_or_leaking_budget() {
    let process = ProcessInboxBudget::with_limits(1, 8);
    let inbox = Arc::new(OrderedInbox::with_process_budget(Arc::clone(&process)));
    inbox.mark_initial(0);
    let task = tokio::spawn({
        let inbox = Arc::clone(&inbox);
        async move {
            inbox
                .deliver(2, b"two".to_vec(), |_| async {
                    panic!("a gap must not dispatch its pending frame")
                })
                .await
        }
    });
    wait_until_accepted(&inbox, 2).await;
    assert_eq!(request_usage(&inbox), (1, 3));
    assert_eq!(process_usage(&process), (1, 3));
    tokio::time::advance(GAP_TIMEOUT).await;
    let error = task.await.unwrap().unwrap_err();
    assert_protocol_error(&error, "local-inbox-gap-timeout");
    assert!(inbox.is_closed());
    assert_eq!(request_usage(&inbox), (0, 0));
    assert_eq!(process_usage(&process), (0, 0));
}
