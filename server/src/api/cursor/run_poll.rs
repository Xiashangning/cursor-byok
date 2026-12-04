//! Adapts the Local output consumer to Cursor HTTP/1 polling.

use std::{convert::Infallible, time::Duration};

use axum::{
    body::{Body, Bytes},
    http::{header, HeaderValue, Response},
};
use tokio::sync::OwnedMutexGuard;

use crate::{
    cursor::{
        protocol::{connect, proto::aiserver::v1 as pb},
        transport::{PollReceiver, TransportHandle, TransportRegistry},
    },
    Result,
};

const EMPTY_WAIT: Duration = Duration::from_secs(1);
const SLICE_CHUNKS: usize = 128;

pub async fn stream(
    registry: &TransportRegistry,
    request_id: &str,
    start_request: bool,
) -> Result<Response<Body>> {
    let handle = super::require_local_route(registry, request_id).await?;
    let receiver = handle.subscribe_poll(start_request)?;
    let mut guard = PollGuard {
        handle,
        receiver,
        complete_slice: false,
        pending_data: None,
    };
    let stream = async_stream::stream! {
        if guard.receiver.finished {
            guard.complete_slice();
            yield Ok::<Bytes, Infallible>(guard.receiver.terminal.clone().unwrap_or_else(|| error_frame("run output consumer expired")));
            return;
        }
        if guard.receiver.receiver.is_none() {
            yield Ok(guard.detach_with_error("run output exceeded the replay capacity"));
            return;
        }
        for index in 0..SLICE_CHUNKS {
            let receiver = guard.receiver.receiver.as_mut().expect("active poll has a receiver");
            let chunk = if index == 0 {
                match tokio::time::timeout(EMPTY_WAIT, receiver.recv()).await {
                    Ok(chunk) => chunk,
                    Err(_) => break,
                }
            } else {
                match receiver.try_recv() {
                    Ok(chunk) => Some(chunk),
                    Err(tokio::sync::mpsc::error::TryRecvError::Empty) => break,
                    Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => None,
                }
            };
            let Some(chunk) = chunk else {
                let message = if receiver.overflowed() { "client consumed run output too slowly" } else { "run output closed without a terminal frame" };
                yield Ok(guard.detach_with_error(message));
                return;
            };
            let frames = match connect::decode_frames(&chunk) {
                Ok(frames) => frames,
                Err(error) => { yield Ok(guard.detach_with_error(&error.to_string())); return; }
            };
            for (flags, payload) in frames {
                if flags & connect::END_STREAM_FLAG != 0 {
                    match serde_json::from_slice::<serde_json::Value>(&payload) {
                        Ok(value) if value.is_object() && value.get("error").is_none() => {
                            let mut terminal = terminal_response(guard.receiver.next_seqno).to_vec();
                            terminal.extend_from_slice(&connect::encode_end_stream());
                            let terminal = Bytes::from(terminal);
                            guard.finish_terminal(terminal.clone());
                            yield Ok(terminal);
                        }
                        Ok(value) if value.get("error").is_some() => {
                            let terminal = connect::encode_end_stream_payload(&payload);
                            guard.finish_terminal(terminal.clone());
                            yield Ok(terminal);
                        }
                        _ => { yield Ok(guard.detach_with_error("invalid run output terminal JSON")); }
                    }
                    return;
                }
                if flags != 0 {
                    yield Ok(guard.detach_with_error("unsupported run output frame flags")); return;
                }
                let seqno = guard.receiver.next_seqno;
                let next_seqno = seqno.saturating_add(1);
                let frame = connect::encode_message(&pb::BidiPollResponse {
                    seqno,
                    data: hex::encode(payload),
                    eof: None,
                })
                .expect("poll response encodes");
                guard.pending_data = Some(frame.clone());
                yield Ok(frame);
                guard.pending_data = None;
                guard.receiver.next_seqno = next_seqno;
            }
        }
        guard.complete_slice();
        yield Ok(connect::encode_end_stream());
    };
    let mut response = Response::new(Body::from_stream(stream));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/connect+proto"),
    );
    response
        .headers_mut()
        .insert("connect-protocol-version", HeaderValue::from_static("1"));
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    Ok(response)
}

fn terminal_response(seqno: i64) -> Bytes {
    connect::encode_message(&pb::BidiPollResponse {
        seqno,
        data: String::new(),
        eof: Some(true),
    })
    .expect("poll response encodes")
}

fn error_frame(message: &str) -> Bytes {
    connect::encode_error_end_stream(&connect::ConnectStreamError {
        code: connect::ConnectCode::Unavailable,
        message: message.into(),
        details: vec![],
    })
    .expect("poll error encodes")
}

struct PollGuard {
    handle: std::sync::Arc<TransportHandle>,
    receiver: OwnedMutexGuard<PollReceiver>,
    complete_slice: bool,
    pending_data: Option<Bytes>,
}

impl PollGuard {
    fn complete_slice(&mut self) {
        self.complete_slice = true;
    }

    fn detach_with_error(&mut self, message: &str) -> Bytes {
        let terminal = error_frame(message);
        self.finish_terminal(terminal.clone());
        terminal
    }

    fn finish_terminal(&mut self, terminal: Bytes) {
        self.pending_data = None;
        self.receiver.terminal = Some(terminal);
        self.receiver.finish();
        self.handle.finish_poll();
        self.complete_slice = true;
    }
}

impl Drop for PollGuard {
    fn drop(&mut self) {
        if !self.complete_slice {
            if self.pending_data.is_some() {
                self.receiver.receiver.take();
                return;
            }
            if self.receiver.terminal.is_none() {
                if let Some(terminal) = self.handle.terminal() {
                    self.receiver.terminal = Some(terminal);
                }
            }
        }
    }
}
