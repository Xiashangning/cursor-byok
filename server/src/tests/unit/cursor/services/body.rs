use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

use axum::{
    body::{Body, Bytes},
    extract::Request,
};
use futures_util::stream;

use super::*;

#[tokio::test]
async fn local_request_body_is_consumed_before_replying() {
    let polled = Arc::new(AtomicBool::new(false));
    let observed = polled.clone();
    let body = Body::from_stream(stream::once(async move {
        observed.store(true, Ordering::SeqCst);
        Ok::<_, std::convert::Infallible>(Bytes::from_static(b"request"))
    }));

    consume_local_request_body(Request::new(body))
        .await
        .unwrap();

    assert!(polled.load(Ordering::SeqCst));
}
