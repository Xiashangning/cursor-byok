//! Executes Provider HTTP requests and exposes their recorded SSE stream.
use std::pin::Pin;

use async_stream::try_stream;
use eventsource_stream::Eventsource;
use futures_util::{Stream, StreamExt};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::{Error, Result};

use super::{map_sse_error, CallRecorder};

#[derive(Debug)]
enum Attempt {
    Response(reqwest::Response),
    Cancelled,
}

/// Transport events preserve the response-start boundary for the protocol adapter.
pub(crate) enum HttpEvent {
    ResponseReady,
    Sse { event: String, data: String },
    Cancelled,
}

pub(crate) type HttpStream = Pin<Box<dyn Stream<Item = Result<HttpEvent>> + Send>>;

/// Records the request and raw response, then decodes SSE without interpreting
/// provider-specific payloads. Cancellation remains an event so each adapter
/// can close its own protocol blocks before ending the model stream.
pub(crate) fn stream(
    label: &'static str,
    request: reqwest::RequestBuilder,
    request_headers: Value,
    request_body: Value,
    cancellation: CancellationToken,
    recorder: Option<CallRecorder>,
) -> HttpStream {
    Box::pin(try_stream! {
        if let Some(recorder) = &recorder {
            recorder.request(request_headers, &request_body).await?;
        }
        let attempt = send_once(label, || request, &cancellation, recorder.as_ref()).await?;
        let Attempt::Response(response) = attempt else {
            yield HttpEvent::Cancelled;
            return;
        };
        yield HttpEvent::ResponseReady;

        let chunk_recorder = recorder.clone();
        let chunks = response
            .bytes_stream()
            .map(|chunk| chunk.map_err(Error::from))
            .then(move |chunk| {
                let recorder = chunk_recorder.clone();
                async move {
                    let chunk = chunk?;
                    if let Some(recorder) = recorder {
                        recorder.response_chunk(&chunk).await?;
                    }
                    Ok::<_, Error>(chunk)
                }
            });
        let source = chunks.eventsource();
        futures_util::pin_mut!(source);
        loop {
            let next = tokio::select! {
                _ = cancellation.cancelled() => {
                    yield HttpEvent::Cancelled;
                    return;
                }
                next = source.next() => next,
            };
            let Some(event) = next else {
                break;
            };
            let event = event.map_err(|error| map_sse_error(label, error))?;
            yield HttpEvent::Sse {
                event: event.event,
                data: event.data,
            };
        }
    })
}

async fn send_once<F>(
    label: &str,
    build: F,
    cancellation: &CancellationToken,
    recorder: Option<&CallRecorder>,
) -> Result<Attempt>
where
    F: FnOnce() -> reqwest::RequestBuilder,
{
    let response = tokio::select! {
        _ = cancellation.cancelled() => return Ok(Attempt::Cancelled),
        response = build().send() => response,
    }?;
    if let Some(recorder) = recorder {
        recorder
            .response_headers(response.status().as_u16())
            .await?;
    }
    if response.status().is_success() {
        return Ok(Attempt::Response(response));
    }
    let status = response.status();
    let bytes = tokio::select! {
        _ = cancellation.cancelled() => return Ok(Attempt::Cancelled),
        bytes = response.bytes() => bytes,
    };
    let body = match bytes {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(error) => format!("failed to read error response body: {error}"),
    };
    Err(Error::ProviderStatus {
        status,
        message: format!("{label} {status}: {body}"),
    })
}

#[cfg(test)]
#[path = "../tests/unit/provider/http.rs"]
mod tests;
