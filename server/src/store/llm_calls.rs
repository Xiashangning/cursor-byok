//! Persists provider-only call payloads, timing, and usage.
use sqlx::Row;

use crate::{
    model::{LlmCallRequest, LlmCallResponseChunk, LlmCallSummary, NewLlmCall, Usage},
    Result,
};

use super::{now_ms, Store};

#[derive(Clone, Debug)]
pub(crate) struct BufferedLlmChunk {
    pub(crate) seq: i64,
    pub(crate) elapsed_ms: i64,
    pub(crate) data: Option<Vec<u8>>,
    pub(crate) byte_count: usize,
}

impl BufferedLlmChunk {
    pub(crate) fn new(seq: i64, elapsed_ms: i64, data: &[u8]) -> Self {
        Self {
            seq,
            elapsed_ms,
            data: Some(data.to_vec()),
            byte_count: data.len(),
        }
    }

    pub(crate) fn metrics(seq: i64, elapsed_ms: i64, byte_count: usize) -> Self {
        Self {
            seq,
            elapsed_ms,
            data: None,
            byte_count,
        }
    }
}

const SUMMARY_COLUMNS: &str = "call_id, invocation_id, conversation_id, provider_call_index,
    model_hash, provider_type, provider_url, request_type, request_url, model_id, display_name,
    status, finish_reason, created_at_ms, request_started_at_ms, response_headers_at_ms,
    first_event_at_ms, first_text_at_ms, first_valid_response_at_ms, finished_at_ms, ttfb_ms,
    ttft_ms, ttfr_ms, duration_ms, input_tokens, output_tokens, total_tokens, cache_read_tokens,
    cache_write_tokens, reasoning_tokens, usage_json, message_count, tool_count, request_bytes,
    response_bytes, stream_event_count, http_status, error_kind, error_message, detailed,
    reasoning_effort, context_window_tokens, fast";

impl Store {
    /// Persists the running row before a provider request is sent. A duplicate
    /// `(conversation_id, invocation_id, provider_call_index)` or any other
    /// write failure must abort the dispatch.
    pub async fn start_llm_call(&self, call: &NewLlmCall) -> Result<()> {
        let _write = self.writes.lock().await;
        let now = now_ms();
        sqlx::query(
            r#"INSERT INTO llm_calls(
                call_id, invocation_id, conversation_id, provider_call_index, model_hash,
                provider_type, provider_url, request_type, request_url, model_id, display_name,
                reasoning_effort, context_window_tokens, fast, status,
                created_at_ms, request_started_at_ms, message_count, tool_count, detailed
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'running', ?, ?, ?, ?, ?)"#,
        )
        .bind(&call.call_id)
        .bind(&call.invocation_id)
        .bind(&call.conversation_id)
        .bind(call.provider_call_index)
        .bind(&call.model_hash)
        .bind(call.provider_type.as_str())
        .bind(&call.provider_url)
        .bind(call.request_type.as_str())
        .bind(&call.request_url)
        .bind(&call.model_id)
        .bind(&call.display_name)
        .bind(&call.reasoning_effort)
        .bind(
            call.context_window_tokens
                .map(|value| value.min(i64::MAX as u64) as i64),
        )
        .bind(call.fast)
        .bind(now)
        .bind(now)
        .bind(call.message_count as i64)
        .bind(call.tool_count as i64)
        .bind(call.detailed)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Replaces the current request snapshot. Callers must prevent overlapping
    /// attempts sharing a call_id: recording methods cannot distinguish late
    /// events from an earlier attempt while this call is still running.
    ///
    /// `detailed` is monotonic per call: once a cache-only cleanup (or a later
    /// attempt with logging disabled) turns it off, a late request snapshot must
    /// not turn it back on or reinsert payloads.
    pub async fn record_llm_request(
        &self,
        call_id: &str,
        headers: &serde_json::Value,
        body: &serde_json::Value,
        detailed: bool,
    ) -> Result<()> {
        let body_json = serde_json::to_string(body)?;
        let headers_json = detailed
            .then(|| serde_json::to_string(headers))
            .transpose()?;
        let _write = self.writes.lock().await;
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let current: Option<bool> = sqlx::query_scalar(
            "SELECT detailed FROM llm_calls WHERE call_id = ? AND status = 'running'",
        )
        .bind(call_id)
        .fetch_optional(&mut *transaction)
        .await?;
        let Some(current_detailed) = current else {
            transaction.commit().await?;
            return Ok(());
        };
        let detailed = current_detailed && detailed;
        let updated = sqlx::query(
            "UPDATE llm_calls SET request_bytes = ?, detailed = ?, request_started_at_ms = ?,
             response_headers_at_ms = NULL, first_event_at_ms = NULL, first_text_at_ms = NULL,
             first_valid_response_at_ms = NULL, ttfb_ms = NULL, ttft_ms = NULL,
             ttfr_ms = NULL, response_bytes = 0, stream_event_count = 0,
             http_status = NULL, input_tokens = NULL, output_tokens = NULL,
             total_tokens = NULL, cache_read_tokens = NULL, cache_write_tokens = NULL,
             reasoning_tokens = NULL, usage_json = NULL
             WHERE call_id = ? AND status = 'running'",
        )
        .bind(body_json.len() as i64)
        .bind(detailed)
        .bind(now_ms())
        .bind(call_id)
        .execute(&mut *transaction)
        .await?
        .rows_affected();
        if updated == 0 {
            transaction.commit().await?;
            return Ok(());
        }
        // A new attempt replaces both payload tables even when detailed logging
        // is now disabled. The active-row check and cleanup share one transaction.
        sqlx::query("DELETE FROM llm_call_requests WHERE call_id = ?")
            .bind(call_id)
            .execute(&mut *transaction)
            .await?;
        sqlx::query("DELETE FROM llm_call_response_chunks WHERE call_id = ?")
            .bind(call_id)
            .execute(&mut *transaction)
            .await?;
        if detailed {
            sqlx::query(
                "INSERT INTO llm_call_requests(call_id, headers_json, body_json, byte_count)
                 VALUES (?, ?, ?, ?)",
            )
            .bind(call_id)
            .bind(headers_json)
            .bind(&body_json)
            .bind(body_json.len() as i64)
            .execute(&mut *transaction)
            .await?;
        }
        transaction.commit().await?;
        Ok(())
    }

    pub async fn record_llm_response_headers(
        &self,
        call_id: &str,
        elapsed_ms: i64,
        http_status: u16,
    ) -> Result<()> {
        let _write = self.writes.lock().await;
        sqlx::query("UPDATE llm_calls SET response_headers_at_ms = ?, ttfb_ms = ?, http_status = ? WHERE call_id = ? AND status = 'running'")
            .bind(now_ms())
            .bind(elapsed_ms)
            .bind(http_status as i64)
            .bind(call_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub(crate) async fn record_llm_chunks(
        &self,
        call_id: &str,
        chunks: &[BufferedLlmChunk],
        detailed: bool,
    ) -> Result<()> {
        if chunks.is_empty() {
            return Ok(());
        }
        let byte_count = chunks
            .iter()
            .map(|chunk| chunk.byte_count as i64)
            .sum::<i64>();
        let event_count = chunks.len() as i64;
        let _write = self.writes.lock().await;
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if detailed {
            for chunk in chunks {
                let data = chunk.data.as_deref().ok_or_else(|| {
                    crate::Error::Store("detailed LLM chunk is missing payload data".into())
                })?;
                sqlx::query("INSERT INTO llm_call_response_chunks(call_id, seq, received_offset_ms, data, byte_count) SELECT ?, ?, ?, ?, ? WHERE EXISTS (SELECT 1 FROM llm_calls WHERE call_id = ? AND status = 'running' AND detailed = 1)")
                    .bind(call_id)
                    .bind(chunk.seq)
                    .bind(chunk.elapsed_ms)
                    .bind(data)
                    .bind(chunk.byte_count as i64)
                    .bind(call_id)
                    .execute(&mut *transaction)
                    .await?;
            }
        }
        sqlx::query("UPDATE llm_calls SET first_event_at_ms = COALESCE(first_event_at_ms, ?), response_bytes = response_bytes + ?, stream_event_count = stream_event_count + ? WHERE call_id = ? AND status = 'running'")
            .bind(now_ms())
            .bind(byte_count)
            .bind(event_count)
            .bind(call_id)
            .execute(&mut *transaction)
            .await?;
        transaction.commit().await?;
        Ok(())
    }

    pub async fn record_llm_first_valid_response(
        &self,
        call_id: &str,
        elapsed_ms: i64,
    ) -> Result<()> {
        let _write = self.writes.lock().await;
        sqlx::query("UPDATE llm_calls SET first_valid_response_at_ms = COALESCE(first_valid_response_at_ms, ?), ttfr_ms = COALESCE(ttfr_ms, ?) WHERE call_id = ? AND status = 'running'")
            .bind(now_ms())
            .bind(elapsed_ms)
            .bind(call_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn record_llm_first_text(&self, call_id: &str, elapsed_ms: i64) -> Result<()> {
        let _write = self.writes.lock().await;
        sqlx::query("UPDATE llm_calls SET first_text_at_ms = COALESCE(first_text_at_ms, ?), ttft_ms = COALESCE(ttft_ms, ?) WHERE call_id = ? AND status = 'running'")
            .bind(now_ms())
            .bind(elapsed_ms)
            .bind(call_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn record_llm_usage(&self, call_id: &str, usage: Usage) -> Result<()> {
        let usage_json = serde_json::to_string(&usage)?;
        let _write = self.writes.lock().await;
        sqlx::query("UPDATE llm_calls SET input_tokens = ?, output_tokens = ?, total_tokens = ?, cache_read_tokens = ?, cache_write_tokens = ?, reasoning_tokens = ?, usage_json = ? WHERE call_id = ? AND status = 'running'")
            .bind(as_i64(usage.input_tokens))
            .bind(as_i64(usage.output_tokens))
            .bind(as_i64(usage.total_tokens))
            .bind(as_i64(usage.cache_read_tokens))
            .bind(as_i64(usage.cache_write_tokens))
            .bind(as_i64(usage.reasoning_tokens))
            .bind(usage_json)
            .bind(call_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn finish_llm_call(
        &self,
        call_id: &str,
        status: &str,
        finish_reason: Option<&str>,
        elapsed_ms: i64,
        error_kind: Option<&str>,
        error_message: Option<&str>,
    ) -> Result<()> {
        let _write = self.writes.lock().await;
        sqlx::query("UPDATE llm_calls SET status = ?, finish_reason = ?, finished_at_ms = ?, duration_ms = ?, error_kind = ?, error_message = ? WHERE call_id = ? AND status = 'running'")
            .bind(status)
            .bind(finish_reason)
            .bind(now_ms())
            .bind(elapsed_ms)
            .bind(error_kind)
            .bind(error_message)
            .bind(call_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Closes every call left `running` by a previous server process. Completed,
    /// error, cancelled, and interrupted rows are never rewritten and provider
    /// requests are never replayed.
    pub async fn recover_llm_calls_interrupted(&self) -> Result<u64> {
        self.interrupt_running_llm_calls(None).await
    }

    /// Closes only the running Calls owned by one ended Node lifecycle.
    pub async fn recover_llm_calls_interrupted_for(&self, call_ids: &[String]) -> Result<u64> {
        if call_ids.is_empty() {
            return Ok(0);
        }
        self.interrupt_running_llm_calls(Some(call_ids)).await
    }

    async fn interrupt_running_llm_calls(&self, call_ids: Option<&[String]>) -> Result<u64> {
        let call_ids = call_ids.map(serde_json::to_string).transpose()?;
        let _write = self.writes.lock().await;
        let now = now_ms();
        let updated = sqlx::query(
            "UPDATE llm_calls SET status = 'interrupted', error_kind = 'interrupted',
             error_message = 'call lifecycle ended while the provider call was running',
             finished_at_ms = ?, duration_ms = MAX(0, ? - created_at_ms)
             WHERE status = 'running'
               AND (? IS NULL OR call_id IN (SELECT value FROM json_each(?)))",
        )
        .bind(now)
        .bind(now)
        .bind(&call_ids)
        .bind(&call_ids)
        .execute(&self.pool)
        .await?
        .rows_affected();
        Ok(updated)
    }

    pub async fn llm_calls(&self, limit: i64) -> Result<Vec<LlmCallSummary>> {
        let rows = sqlx::query(&format!(
            "SELECT {SUMMARY_COLUMNS} FROM llm_calls
             ORDER BY created_at_ms DESC, rowid DESC LIMIT ?"
        ))
        .bind(limit.clamp(1, 500))
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(summary_from_row).collect()
    }

    pub async fn llm_call(&self, call_id: &str) -> Result<Option<LlmCallSummary>> {
        sqlx::query(&format!(
            "SELECT {SUMMARY_COLUMNS} FROM llm_calls WHERE call_id = ?"
        ))
        .bind(call_id)
        .fetch_optional(&self.pool)
        .await?
        .map(summary_from_row)
        .transpose()
    }

    pub async fn llm_call_request(&self, call_id: &str) -> Result<Option<LlmCallRequest>> {
        let row = sqlx::query(
            "SELECT headers_json, body_json, byte_count FROM llm_call_requests WHERE call_id = ?",
        )
        .bind(call_id)
        .fetch_optional(&self.pool)
        .await?;
        row.map(|row| {
            Ok(LlmCallRequest {
                headers: serde_json::from_str(row.try_get("headers_json")?)?,
                body: serde_json::from_str(row.try_get("body_json")?)?,
                byte_count: row.try_get("byte_count")?,
            })
        })
        .transpose()
    }

    pub async fn llm_call_chunks(&self, call_id: &str) -> Result<Vec<LlmCallResponseChunk>> {
        let rows = sqlx::query("SELECT seq, received_offset_ms, data, byte_count FROM llm_call_response_chunks WHERE call_id = ? ORDER BY seq")
            .bind(call_id)
            .fetch_all(&self.pool)
            .await?;
        let row_count = rows.len();
        // HTTP chunks may split a UTF-8 sequence; only the final row flushes it.
        let mut decoder = encoding_rs::UTF_8.new_decoder();
        rows.into_iter()
            .enumerate()
            .map(|(index, row)| {
                let data = row.try_get::<Vec<u8>, _>("data")?;
                let mut text = String::new();
                let capacity = decoder
                    .max_utf8_buffer_length(data.len())
                    .and_then(|length| length.checked_add(3))
                    .expect("UTF-8 decode buffer length overflow");
                text.reserve(capacity);
                let (result, read, _) =
                    decoder.decode_to_string(&data, &mut text, index + 1 == row_count);
                assert!(matches!(result, encoding_rs::CoderResult::InputEmpty));
                assert_eq!(read, data.len());
                Ok(LlmCallResponseChunk {
                    seq: row.try_get("seq")?,
                    received_offset_ms: row.try_get("received_offset_ms")?,
                    data: text,
                    byte_count: row.try_get("byte_count")?,
                })
            })
            .collect()
    }
}

fn as_i64(value: Option<u64>) -> Option<i64> {
    value.map(|value| value.min(i64::MAX as u64) as i64)
}

fn summary_from_row(row: sqlx::sqlite::SqliteRow) -> Result<LlmCallSummary> {
    let usage = row.try_get::<Option<String>, _>("usage_json")?;
    Ok(LlmCallSummary {
        call_id: row.try_get("call_id")?,
        invocation_id: row.try_get("invocation_id")?,
        conversation_id: row.try_get("conversation_id")?,
        provider_call_index: row.try_get("provider_call_index")?,
        model_hash: row.try_get("model_hash")?,
        provider_type: row.try_get("provider_type")?,
        provider_url: row.try_get("provider_url")?,
        request_type: row.try_get("request_type")?,
        request_url: row.try_get("request_url")?,
        model_id: row.try_get("model_id")?,
        display_name: row.try_get("display_name")?,
        status: row.try_get("status")?,
        finish_reason: row.try_get("finish_reason")?,
        created_at_ms: row.try_get("created_at_ms")?,
        request_started_at_ms: row.try_get("request_started_at_ms")?,
        response_headers_at_ms: row.try_get("response_headers_at_ms")?,
        first_event_at_ms: row.try_get("first_event_at_ms")?,
        first_text_at_ms: row.try_get("first_text_at_ms")?,
        first_valid_response_at_ms: row.try_get("first_valid_response_at_ms")?,
        finished_at_ms: row.try_get("finished_at_ms")?,
        ttfb_ms: row.try_get("ttfb_ms")?,
        ttft_ms: row.try_get("ttft_ms")?,
        ttfr_ms: row.try_get("ttfr_ms")?,
        duration_ms: row.try_get("duration_ms")?,
        input_tokens: row.try_get("input_tokens")?,
        output_tokens: row.try_get("output_tokens")?,
        total_tokens: row.try_get("total_tokens")?,
        cache_read_tokens: row.try_get("cache_read_tokens")?,
        cache_write_tokens: row.try_get("cache_write_tokens")?,
        reasoning_tokens: row.try_get("reasoning_tokens")?,
        usage: usage
            .map(|value| serde_json::from_str(&value))
            .transpose()?,
        message_count: row.try_get("message_count")?,
        tool_count: row.try_get("tool_count")?,
        request_bytes: row.try_get("request_bytes")?,
        response_bytes: row.try_get("response_bytes")?,
        stream_event_count: row.try_get("stream_event_count")?,
        http_status: row.try_get("http_status")?,
        error_kind: row.try_get("error_kind")?,
        error_message: row.try_get("error_message")?,
        detailed: row.try_get("detailed")?,
        reasoning_effort: row.try_get("reasoning_effort")?,
        context_window_tokens: row.try_get("context_window_tokens")?,
        fast: row.try_get("fast")?,
    })
}

#[cfg(test)]
#[path = "../tests/unit/store/llm_calls.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/unit/store/llm_call_usage.rs"]
mod llm_call_usage_tests;
