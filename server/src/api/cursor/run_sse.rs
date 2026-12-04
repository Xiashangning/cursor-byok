//! Streams the Local OutputHub to a Cursor RunSSE client.

use axum::{
    body::Body,
    http::{header, HeaderValue, Response},
};
use bytes::Bytes;
use std::convert::Infallible;

use crate::{
    cursor::{
        protocol::connect::{self, ConnectCode, ConnectStreamError},
        transport::{OutputReceiver, TransportHandle, TransportRegistry},
    },
    Result,
};

pub async fn stream(registry: &TransportRegistry, request_id: &str) -> Result<Response<Body>> {
    let handle = super::require_local_route(registry, request_id).await?;
    let Some(receiver) = handle.subscribe() else {
        return replay_overflow_response(handle);
    };
    Ok(run_sse_response(Body::from_stream(local_body_stream(
        receiver, handle,
    ))))
}

fn replay_overflow_response(handle: std::sync::Arc<TransportHandle>) -> Result<Response<Body>> {
    let frame = connect::encode_error_end_stream(&ConnectStreamError {
        code: ConnectCode::Unavailable,
        message:
            "run output exceeded the replay capacity and can no longer be streamed to this client"
                .into(),
        details: Vec::new(),
    })?;
    handle.close_output();
    Ok(run_sse_response(Body::from(frame)))
}

fn run_sse_response(body: Body) -> Response<Body> {
    let mut response = Response::new(body);
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    headers.insert("connect-protocol-version", HeaderValue::from_static("1"));
    response
}

fn local_body_stream(
    receiver: OutputReceiver,
    handle: std::sync::Arc<TransportHandle>,
) -> impl tokio_stream::Stream<Item = std::result::Result<Bytes, Infallible>> {
    let mut guard = SseGuard { receiver, handle };
    async_stream::stream! {
        while let Some(chunk) = guard.receiver.recv().await {
            let terminal = connect::is_end_stream(&chunk);
            yield Ok::<Bytes, Infallible>(chunk);
            if terminal {
                return;
            }
        }
        let frame = if guard.receiver.overflowed() {
            connect::encode_error_end_stream(&ConnectStreamError {
                code: ConnectCode::Unavailable,
                message: "client consumed run output too slowly".into(),
                details: Vec::new(),
            })
            .expect("static slow-subscriber error must encode")
        } else {
            connect::encode_error_end_stream(&ConnectStreamError {
                code: ConnectCode::Unavailable,
                message: "run output closed without a terminal frame".into(),
                details: Vec::new(),
            })
            .expect("static terminal error encodes")
        };
        guard.handle.close_output();
        yield Ok(frame);
    }
}

struct SseGuard {
    receiver: OutputReceiver,
    handle: std::sync::Arc<TransportHandle>,
}

impl Drop for SseGuard {
    fn drop(&mut self) {
        self.receiver.close();
        self.handle.cancel_if_unobserved();
    }
}
