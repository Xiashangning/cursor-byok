use super::*;
use bytes::Bytes;

fn data_frame(payload: &[u8]) -> Vec<u8> {
    let mut frame = vec![0];
    frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    frame.extend_from_slice(payload);
    frame
}

async fn official_body(chunks: Vec<Bytes>, hold_open: bool) -> Bytes {
    use futures_util::StreamExt;

    let registry = registry().await;
    registry.mark_official("official-stream").await;
    let stream =
        futures_util::stream::iter(chunks.into_iter().map(Ok::<Bytes, std::io::Error>)).boxed();
    let stream = if hold_open {
        stream
            .chain(futures_util::stream::pending::<
                std::result::Result<Bytes, std::io::Error>,
            >())
            .boxed()
    } else {
        stream
    };
    let response = axum::response::Response::builder()
        .header(
            axum::http::header::CONTENT_TYPE,
            "application/connect+proto",
        )
        .body(axum::body::Body::from_stream(stream))
        .unwrap();
    let response = registry
        .keep_official_active("official-stream", response)
        .await;
    assert!(registry.official_busy("official-stream").await);
    let body = response.into_body();
    let bytes = tokio::time::timeout(Duration::from_secs(1), async {
        http_body_util::BodyExt::collect(body)
            .await
            .unwrap()
            .to_bytes()
    })
    .await
    .expect("a complete terminal frame must close the Official body");
    assert!(!registry.official_busy("official-stream").await);
    bytes
}

#[tokio::test]
async fn official_terminal_split_after_its_flag_is_forwarded_complete() {
    let terminal = connect::encode_end_stream();
    let body = official_body(vec![terminal.slice(..1), terminal.slice(1..)], false).await;
    assert_eq!(body, terminal);
}

#[tokio::test]
async fn official_payload_flag_in_a_split_chunk_is_not_terminal() {
    let data = Bytes::from(data_frame(&[connect::END_STREAM_FLAG, 3, 4]));
    let terminal = connect::encode_end_stream();
    let mut expected = data.to_vec();
    expected.extend_from_slice(&terminal);
    let body = official_body(
        vec![data.slice(..5), data.slice(5..6), data.slice(6..), terminal],
        false,
    )
    .await;
    assert_eq!(body, expected);
}

#[tokio::test]
async fn official_combined_frames_end_without_another_http_chunk() {
    let data = Bytes::from(data_frame(&[1, 2, 3]));
    let terminal = connect::encode_end_stream();
    let mut combined = data.to_vec();
    combined.extend_from_slice(&terminal);
    let body = official_body(vec![Bytes::from(combined.clone())], true).await;
    assert_eq!(body, combined);
}

#[tokio::test]
async fn official_cancellation_emits_one_terminal_and_releases_activity() {
    let registry = registry().await;
    registry.mark_official("official-cancel").await;
    let body = axum::body::Body::from_stream(futures_util::stream::pending::<
        std::result::Result<Bytes, std::io::Error>,
    >());
    let response = registry
        .keep_official_active("official-cancel", axum::response::Response::new(body))
        .await;
    assert!(registry.official_busy("official-cancel").await);
    assert!(registry.cancel_official("official-cancel").await);
    let bytes = http_body_util::BodyExt::collect(response.into_body())
        .await
        .unwrap()
        .to_bytes();
    let frames = connect::decode_frames(&bytes).unwrap();
    let [(flags, payload)] = frames.as_slice() else {
        panic!("cancellation must emit exactly one terminal frame");
    };
    assert_ne!(*flags & connect::END_STREAM_FLAG, 0);
    let terminal: serde_json::Value = serde_json::from_slice(payload).unwrap();
    assert_eq!(terminal["error"]["code"], "canceled");
    assert!(!registry.official_busy("official-cancel").await);
    assert!(registry.is_official("official-cancel").await);
}

#[tokio::test]
async fn official_json_error_is_forwarded_without_connect_decoding() {
    let registry = registry().await;
    registry.mark_official("official-json-error").await;
    let payload = Bytes::from_static(br#"{"code":"unauthenticated","message":"expired"}"#);
    let response = axum::response::Response::builder()
        .status(axum::http::StatusCode::UNAUTHORIZED)
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .header("x-upstream-request-id", "upstream-request")
        .body(axum::body::Body::from(payload.clone()))
        .unwrap();
    let response = registry
        .keep_official_active("official-json-error", response)
        .await;

    assert_eq!(response.status(), axum::http::StatusCode::UNAUTHORIZED);
    assert_eq!(
        response.headers()[axum::http::header::CONTENT_TYPE],
        "application/json"
    );
    assert_eq!(
        response.headers()["x-upstream-request-id"],
        "upstream-request"
    );
    assert!(registry.official_busy("official-json-error").await);
    let body = http_body_util::BodyExt::collect(response.into_body())
        .await
        .unwrap()
        .to_bytes();
    assert_eq!(body, payload);
    assert!(!registry.official_busy("official-json-error").await);
    assert!(registry.is_official("official-json-error").await);
}

struct NoProvider;

impl crate::provider::Provider for NoProvider {
    fn stream(
        &self,
        _: crate::model::ModelInvocation,
        _: tokio_util::sync::CancellationToken,
    ) -> crate::provider::ProviderStream {
        panic!("route waits must not call the provider")
    }
}

async fn registry() -> TransportRegistry {
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    TransportRegistry::test_new(store, Arc::new(NoProvider))
}

fn waiter_count(registry: &TransportRegistry, request_id: &str) -> usize {
    registry
        .inner
        .waiters
        .lock()
        .get(request_id)
        .map_or(0, Vec::len)
}

async fn wait_for_waiter_count(registry: &TransportRegistry, request_id: &str, count: usize) {
    tokio::time::timeout(Duration::from_secs(1), async {
        while waiter_count(registry, request_id) != count {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

fn spawn_wait(
    registry: &TransportRegistry,
    request_id: &str,
) -> tokio::task::JoinHandle<TransportRoute> {
    let registry = registry.clone();
    let request_id = request_id.to_owned();
    tokio::spawn(async move {
        registry
            .wait_route(&request_id, Duration::from_secs(60))
            .await
    })
}

#[tokio::test]
async fn timeout_and_repeated_waits_remove_their_waiters() {
    let registry = registry().await;
    for _ in 0..3 {
        assert!(matches!(
            registry
                .wait_route("never-started", Duration::from_millis(5))
                .await,
            TransportRoute::Unknown
        ));
        assert_eq!(waiter_count(&registry, "never-started"), 0);
        assert!(registry.inner.waiters.lock().is_empty());
    }
}

#[tokio::test]
async fn cancelling_the_wait_future_removes_its_waiter() {
    let registry = registry().await;
    let task = spawn_wait(&registry, "cancelled-wait");
    wait_for_waiter_count(&registry, "cancelled-wait", 1).await;

    task.abort();
    let Err(error) = task.await else {
        panic!("a cancelled route wait must not complete successfully")
    };
    assert!(error.is_cancelled());
    assert_eq!(waiter_count(&registry, "cancelled-wait"), 0);
    assert!(registry.inner.waiters.lock().is_empty());
}

#[tokio::test]
async fn route_check_success_without_a_wake_removes_the_waiter() {
    let registry = registry().await;
    let task = spawn_wait(&registry, "published-in-check-window");
    wait_for_waiter_count(&registry, "published-in-check-window", 1).await;

    // Publish without wake, then wake only the notification. This exercises
    // the route-check return rather than wake's own map removal.
    registry.inner.official.lock().await.insert(
        "published-in-check-window".into(),
        Arc::new(OfficialMarker::new()),
    );
    let notify = registry
        .inner
        .waiters
        .lock()
        .get("published-in-check-window")
        .unwrap()[0]
        .clone();
    notify.notify_one();

    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap(),
        TransportRoute::Official
    ));
    assert_eq!(waiter_count(&registry, "published-in-check-window"), 0);
    assert!(registry.inner.waiters.lock().is_empty());
}

#[tokio::test]
async fn successful_wake_and_concurrent_waiters_do_not_retain_entries() {
    let registry = registry().await;
    let first = spawn_wait(&registry, "shared-route");
    let second = spawn_wait(&registry, "shared-route");
    let third = spawn_wait(&registry, "shared-route");
    wait_for_waiter_count(&registry, "shared-route", 3).await;

    // Cancelling one owner must not remove or disconnect the other waiters.
    first.abort();
    let Err(error) = first.await else {
        panic!("a cancelled route wait must not complete successfully")
    };
    assert!(error.is_cancelled());
    assert_eq!(waiter_count(&registry, "shared-route"), 2);
    registry.mark_official("shared-route").await;

    for task in [second, third] {
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(1), task)
                .await
                .unwrap()
                .unwrap(),
            TransportRoute::Official
        ));
    }
    assert_eq!(waiter_count(&registry, "shared-route"), 0);
    assert!(registry.inner.waiters.lock().is_empty());
}
