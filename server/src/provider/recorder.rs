//! Records provider requests, responses, usage, and timing.
use std::{
    sync::{
        atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering},
        Arc,
    },
    time::Instant,
};

use tokio::sync::Mutex;

use crate::{
    model::{NewLlmCall, Usage},
    store::{BufferedLlmChunk, Store},
    Result,
};

use super::{is_valid_response_event, FinishReason, ModelEvent};

impl CallRecorder {
    pub(crate) fn is_recordable_header(name: &str) -> bool {
        matches!(
            name.to_ascii_lowercase().as_str(),
            "accept"
                | "content-type"
                | "user-agent"
                | "anthropic-version"
                | "anthropic-beta"
                | "openai-beta"
                | "x-client-request-id"
        )
    }

    pub(crate) fn redact_request_body(value: &serde_json::Value) -> serde_json::Value {
        match value {
            serde_json::Value::Object(object) => serde_json::Value::Object(
                object
                    .iter()
                    .map(|(key, value)| {
                        let sensitive = crate::model::is_sensitive_name(key);
                        (
                            key.clone(),
                            if sensitive {
                                "[REDACTED]".into()
                            } else {
                                Self::redact_request_body(value)
                            },
                        )
                    })
                    .collect(),
            ),
            serde_json::Value::Array(values) => {
                values.iter().map(Self::redact_request_body).collect()
            }
            serde_json::Value::String(text) => {
                match serde_json::from_str::<serde_json::Value>(text) {
                    Ok(value @ (serde_json::Value::Object(_) | serde_json::Value::Array(_))) => {
                        serde_json::Value::String(Self::redact_request_body(&value).to_string())
                    }
                    _ => value.clone(),
                }
            }
            value => value.clone(),
        }
    }
}

pub(crate) fn recorded_headers(
    config: &crate::config::ProviderConfig,
    defaults: &[(&str, &str)],
) -> serde_json::Value {
    let mut output = serde_json::Map::new();
    for (name, value) in defaults {
        if CallRecorder::is_recordable_header(name) {
            output.insert((*name).into(), (*value).into());
        }
    }
    for (name, value) in &config.custom_headers {
        if !CallRecorder::is_recordable_header(name.as_str()) {
            continue;
        }
        if let Ok(value) = value.to_str() {
            output.insert(name.as_str().into(), value.into());
        }
    }
    serde_json::Value::Object(output)
}

#[derive(Clone)]
pub struct CallRecorder {
    inner: Arc<Inner>,
}

pub(super) struct CancelOnDrop {
    recorder: CallRecorder,
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if self.recorder.is_finished() {
            return;
        }
        let recorder = self.recorder.clone();
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            tracing::warn!(
                call_id = recorder.call_id(),
                "unfinished LLM call dropped outside Tokio runtime"
            );
            return;
        };
        runtime.spawn(async move {
            if let Err(error) = recorder.cancelled().await {
                tracing::warn!(call_id = recorder.call_id(), %error, "failed to mark dropped LLM call cancelled");
            }
        });
    }
}

struct Inner {
    store: Store,
    base_call: NewLlmCall,
    detailed: bool,
    attempt: Mutex<AttemptState>,
    next_generation: AtomicU64,
    finished: AtomicBool,
}

struct AttemptState {
    call_id: String,
    started: Instant,
    request_recorded: bool,
    next_chunk: AtomicI64,
    chunks: ChunkBuffer,
    first_text_attempted: AtomicBool,
    first_valid_response_attempted: AtomicBool,
}

impl AttemptState {
    fn new(call_id: String) -> Self {
        Self {
            call_id,
            started: Instant::now(),
            request_recorded: false,
            next_chunk: AtomicI64::new(0),
            chunks: ChunkBuffer::default(),
            first_text_attempted: AtomicBool::new(false),
            first_valid_response_attempted: AtomicBool::new(false),
        }
    }
}

#[derive(Default)]
struct ChunkBuffer {
    chunks: Vec<BufferedLlmChunk>,
    bytes: usize,
    first_chunk_at: Option<Instant>,
    generation: u64,
}

const MAX_BUFFERED_CHUNKS: usize = 32;
const MAX_BUFFERED_BYTES: usize = 256 * 1024;
const MAX_BUFFER_AGE: std::time::Duration = std::time::Duration::from_millis(50);

impl CallRecorder {
    pub async fn start(store: Store, mut call: NewLlmCall) -> Result<Self> {
        call.detailed = match store.detailed_logging().await {
            Ok(detailed) => detailed,
            Err(error) => {
                tracing::warn!(call_id = %call.call_id, %error, "cannot read LLM logging setting; payload capture disabled");
                false
            }
        };
        // Persisting the running Call is the dispatch gate: a store failure
        // must stop the provider request instead of leaving an unobservable call.
        store.start_llm_call(&call).await?;
        Ok(Self {
            inner: Arc::new(Inner {
                store,
                base_call: call.clone(),
                detailed: call.detailed,
                attempt: Mutex::new(AttemptState::new(call.call_id.clone())),
                next_generation: AtomicU64::new(0),
                finished: AtomicBool::new(false),
            }),
        })
    }

    pub fn is_finished(&self) -> bool {
        self.inner.finished.load(Ordering::Acquire)
    }

    pub(super) fn cancel_on_drop(&self) -> CancelOnDrop {
        CancelOnDrop {
            recorder: self.clone(),
        }
    }

    pub async fn request(
        &self,
        headers: serde_json::Value,
        body: &serde_json::Value,
    ) -> Result<()> {
        let mut attempt = self.inner.attempt.lock().await;
        if self.is_finished() {
            return Ok(());
        }
        let body = Self::redact_request_body(body);
        let headers = match headers {
            serde_json::Value::Object(values) => serde_json::Value::Object(
                values
                    .into_iter()
                    .filter(|(name, _)| Self::is_recordable_header(name))
                    .collect(),
            ),
            _ => serde_json::Value::Null,
        };
        if attempt.request_recorded {
            attempt.started = Instant::now();
            attempt.next_chunk.store(0, Ordering::Relaxed);
            attempt.chunks = ChunkBuffer::default();
            attempt.first_text_attempted.store(false, Ordering::Release);
            attempt
                .first_valid_response_attempted
                .store(false, Ordering::Release);
        }
        if let Err(error) = self
            .inner
            .store
            .record_llm_request(&attempt.call_id, &headers, &body, self.inner.detailed)
            .await
        {
            tracing::warn!(call_id = %attempt.call_id, %error, "failed to record LLM request");
        }
        attempt.request_recorded = true;
        Ok(())
    }

    pub async fn response_headers(&self, status: u16) -> Result<()> {
        let attempt = self.inner.attempt.lock().await;
        if self.is_finished() {
            return Ok(());
        }
        if let Err(error) = self
            .inner
            .store
            .record_llm_response_headers(&attempt.call_id, elapsed_ms(attempt.started), status)
            .await
        {
            tracing::warn!(call_id = %attempt.call_id, %error, "failed to record LLM response headers");
        }
        Ok(())
    }

    pub async fn response_chunk(&self, data: &[u8]) -> Result<()> {
        let mut attempt = self.inner.attempt.lock().await;
        if self.is_finished() {
            return Ok(());
        }
        let seq = attempt.next_chunk.fetch_add(1, Ordering::Relaxed);
        let schedule_flush = if attempt.chunks.chunks.is_empty() {
            attempt.chunks.generation = self
                .inner
                .next_generation
                .fetch_add(1, Ordering::Relaxed)
                .wrapping_add(1);
            attempt.chunks.first_chunk_at = Some(Instant::now());
            Some(attempt.chunks.generation)
        } else {
            None
        };
        attempt.chunks.bytes += data.len();
        let elapsed = elapsed_ms(attempt.started);
        attempt.chunks.chunks.push(if self.inner.detailed {
            BufferedLlmChunk::new(seq, elapsed, data)
        } else {
            BufferedLlmChunk::metrics(seq, elapsed, data.len())
        });
        let expired = attempt
            .chunks
            .first_chunk_at
            .is_some_and(|started| started.elapsed() >= MAX_BUFFER_AGE);
        if attempt.chunks.chunks.len() >= MAX_BUFFERED_CHUNKS
            || attempt.chunks.bytes >= MAX_BUFFERED_BYTES
            || expired
        {
            self.flush_locked(&mut attempt).await?;
        }
        drop(attempt);
        if let Some(generation) = schedule_flush {
            let recorder = self.clone();
            tokio::spawn(async move {
                tokio::time::sleep(MAX_BUFFER_AGE).await;
                if let Err(error) = recorder.flush_generation(generation).await {
                    tracing::warn!(call_id = recorder.call_id(), %error, "failed to flush LLM response chunks");
                }
            });
        }
        Ok(())
    }

    pub async fn event(&self, event: &ModelEvent) -> Result<()> {
        let attempt = self.inner.attempt.lock().await;
        if self.is_finished() {
            return Ok(());
        }
        if is_valid_response_event(event)
            && attempt
                .first_valid_response_attempted
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            if let Err(error) = self
                .inner
                .store
                .record_llm_first_valid_response(&attempt.call_id, elapsed_ms(attempt.started))
                .await
            {
                tracing::warn!(call_id = %attempt.call_id, %error, "failed to record LLM first valid response");
            }
        }
        drop(attempt);

        match event {
            ModelEvent::TextDelta(delta) if !delta.trim().is_empty() => {
                let attempt = self.inner.attempt.lock().await;
                if self.is_finished() {
                    return Ok(());
                }
                if attempt
                    .first_text_attempted
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    if let Err(error) = self
                        .inner
                        .store
                        .record_llm_first_text(&attempt.call_id, elapsed_ms(attempt.started))
                        .await
                    {
                        tracing::warn!(call_id = %attempt.call_id, %error, "failed to record LLM first text");
                    }
                }
            }
            ModelEvent::Usage(usage) => self.usage(*usage).await?,
            ModelEvent::Done(reason) => self.completed(*reason).await?,
            _ => {}
        }
        Ok(())
    }

    pub async fn usage(&self, usage: Usage) -> Result<()> {
        let attempt = self.inner.attempt.lock().await;
        if self.is_finished() {
            return Ok(());
        }
        if let Err(error) = self
            .inner
            .store
            .record_llm_usage(&attempt.call_id, usage)
            .await
        {
            tracing::warn!(call_id = %attempt.call_id, %error, "failed to record LLM usage");
        }
        Ok(())
    }

    pub async fn completed(&self, reason: FinishReason) -> Result<()> {
        self.finish("completed", Some(finish_reason(reason)), None, None)
            .await
    }

    pub async fn failed(&self, error: &crate::Error) -> Result<()> {
        self.finish(
            "error",
            None,
            Some(error_kind(error)),
            Some(&error.to_string()),
        )
        .await
    }

    pub async fn cancelled(&self) -> Result<()> {
        self.finish("cancelled", None, None, None).await
    }

    async fn finish(
        &self,
        status: &str,
        reason: Option<&str>,
        error_kind: Option<&str>,
        error_message: Option<&str>,
    ) -> Result<()> {
        if self.is_finished() {
            return Ok(());
        }
        let mut attempt = self.inner.attempt.lock().await;
        if self.is_finished() {
            return Ok(());
        }
        if let Err(error) = self.flush_locked(&mut attempt).await {
            tracing::warn!(call_id = %attempt.call_id, %error, "LLM chunk flush failed; recording terminal status independently");
            attempt.chunks = ChunkBuffer::default();
        }
        self.inner
            .store
            .finish_llm_call(
                &attempt.call_id,
                status,
                reason,
                elapsed_ms(attempt.started),
                error_kind,
                error_message,
            )
            .await?;
        self.inner.finished.store(true, Ordering::Release);
        Ok(())
    }

    async fn flush_generation(&self, generation: u64) -> Result<()> {
        let mut attempt = self.inner.attempt.lock().await;
        if self.is_finished() || attempt.chunks.generation != generation {
            return Ok(());
        }
        self.flush_locked(&mut attempt).await
    }

    async fn flush_locked(&self, attempt: &mut AttemptState) -> Result<()> {
        let buffer = &mut attempt.chunks;
        if buffer.chunks.is_empty() {
            return Ok(());
        }
        let chunks = std::mem::take(&mut buffer.chunks);
        buffer.bytes = 0;
        buffer.first_chunk_at = None;
        if let Err(error) = self
            .inner
            .store
            .record_llm_chunks(&attempt.call_id, &chunks, self.inner.detailed)
            .await
        {
            tracing::warn!(call_id = %attempt.call_id, %error, chunks = chunks.len(), "failed to record LLM response batch; discarding capture batch");
        }
        Ok(())
    }

    fn call_id(&self) -> String {
        self.inner
            .attempt
            .try_lock()
            .map(|attempt| attempt.call_id.clone())
            .unwrap_or_else(|_| self.inner.base_call.call_id.clone())
    }
}

fn elapsed_ms(started: Instant) -> i64 {
    started.elapsed().as_millis().min(i64::MAX as u128) as i64
}

fn finish_reason(reason: FinishReason) -> &'static str {
    match reason {
        FinishReason::Stop => "stop",
        FinishReason::Length => "length",
        FinishReason::ToolUse => "tool_use",
    }
}

fn error_kind(error: &crate::Error) -> &'static str {
    match error {
        crate::Error::Provider(_)
        | crate::Error::ProviderStatus { .. }
        | crate::Error::ProviderRefusal(_)
        | crate::Error::Http(_) => "provider",
        crate::Error::Cancelled => "cancelled",
        crate::Error::Database(_) | crate::Error::Store(_) => "store",
        _ => "internal",
    }
}

#[cfg(test)]
#[path = "../tests/unit/provider/recorder.rs"]
mod tests;
