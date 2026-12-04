use crate::model::{NewLlmCall, ProviderType};

use super::*;
#[path = "recorder_sanitization.rs"]
mod r1;

async fn detailed_recorder(id: &str) -> (Store, CallRecorder) {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    store.set_detailed_logging(true).await.unwrap();
    let recorder = CallRecorder::start(
        store.clone(),
        NewLlmCall {
            call_id: id.into(),
            invocation_id: "invocation".into(),
            conversation_id: "conversation".into(),
            provider_call_index: 0,
            model_hash: Some("test".into()),
            provider_type: ProviderType::OpenAiChat,
            provider_url: "https://example.com".into(),
            request_type: ProviderType::OpenAiChat,
            request_url: "https://example.com/chat/completions".into(),
            model_id: "test".into(),
            display_name: "Test".into(),
            reasoning_effort: None,
            context_window_tokens: None,
            fast: false,
            message_count: 1,
            tool_count: 0,
            detailed: false,
        },
    )
    .await
    .unwrap();
    (store, recorder)
}

#[test]
fn header_allowlist_rejects_unknown_authentication_schemes() {
    for name in [
        "Authorization",
        "x-goog-api-key",
        "X-Auth-Token",
        "x-vendor-secret",
        "Cookie",
        "proxy-authorization",
    ] {
        assert!(!CallRecorder::is_recordable_header(name), "recorded {name}");
    }
    assert!(CallRecorder::is_recordable_header("Content-Type"));
}

/// F2: normalized credential keys cover vendor prefixes and underscores;
/// token counters stay readable so detailed logs remain useful.
#[test]
fn body_redaction_covers_normalized_credential_keys_without_hiding_token_counts() {
    let body = serde_json::json!({
        "x-api-key": "prefixed-api-secret",
        "x-auth-token": "prefixed-auth-secret",
        "x-auth-key": "auth-key-secret",
        "ocp-apim-subscription-key": "apim-subscription-secret",
        "x-goog-api-key": "google-api-secret",
        "x-arbitrary-credential": "arbitrary-secret",
        "secret_key": "underscored-secret",
        "private_key": "private-key-secret",
        "credentials": {"value": "credential-object-secret"},
        "auth": {"key": "nested-auth-key-secret"},
        "key": "body-key-secret",
        "signature": "body-signature-secret",
        "api_keys": ["plural-api-secret"],
        "refresh_tokens": "plural-refresh-secret",
        "secrets": "plural-secret",
        "passwords": "plural-password",
        "signatures": "plural-signature",
        "cookies": "plural-cookie",
        "max_tokens": 1024,
        "total_tokens": 2048,
        "prompt_tokens": 12,
        "cache_read_tokens": 14,
        "cached_tokens": 15,
        "reasoning_tokens": 16,
        "token_count": 13,
        "monkey": "banana",
        "secretary": "public-role"
    });
    let sanitized = CallRecorder::redact_request_body(&body);
    for key in [
        "x-api-key",
        "x-auth-token",
        "x-auth-key",
        "ocp-apim-subscription-key",
        "x-goog-api-key",
        "x-arbitrary-credential",
        "secret_key",
        "private_key",
        "credentials",
        "auth",
        "key",
        "signature",
        "api_keys",
        "refresh_tokens",
        "secrets",
        "passwords",
        "signatures",
        "cookies",
    ] {
        assert_eq!(sanitized[key], "[REDACTED]", "{key} leaked");
    }
    assert_eq!(sanitized["max_tokens"], 1024);
    assert_eq!(sanitized["total_tokens"], 2048);
    assert_eq!(sanitized["prompt_tokens"], 12);
    assert_eq!(sanitized["cache_read_tokens"], 14);
    assert_eq!(sanitized["cached_tokens"], 15);
    assert_eq!(sanitized["reasoning_tokens"], 16);
    assert_eq!(sanitized["token_count"], 13);
    assert_eq!(sanitized["monkey"], "banana");
    assert_eq!(sanitized["secretary"], "public-role");
}

#[tokio::test]
async fn completed_recorder_rejects_all_late_mutations() {
    let (store, recorder) = detailed_recorder("terminal").await;
    recorder
        .request(
            serde_json::json!({"content-type":"application/json", "x-custom-auth":"secret"}),
            &serde_json::json!({"model":"first", "refresh_token":"secret"}),
        )
        .await
        .unwrap();
    recorder.completed(FinishReason::Stop).await.unwrap();
    recorder.response_headers(503).await.unwrap();
    recorder
        .event(&ModelEvent::TextDelta("late".into()))
        .await
        .unwrap();
    recorder.response_chunk(b"late bytes").await.unwrap();
    recorder
        .request(serde_json::json!({}), &serde_json::json!({"model":"late"}))
        .await
        .unwrap();
    recorder
        .failed(&crate::Error::Provider("late error".into()))
        .await
        .unwrap();
    let fields: (String, Option<i64>, Option<i64>, Option<i64>) = sqlx::query_as("SELECT status,http_status,first_text_at_ms,first_valid_response_at_ms FROM llm_calls WHERE call_id='terminal'").fetch_one(store.pool()).await.unwrap();
    assert_eq!(fields, ("completed".into(), None, None, None));
    let request = store.llm_call_request("terminal").await.unwrap().unwrap();
    assert_eq!(
        request.body,
        serde_json::json!({"model":"first", "refresh_token":"[REDACTED]"})
    );
    assert_eq!(
        request.headers,
        serde_json::json!({"content-type":"application/json"})
    );
    assert!(store.llm_call_chunks("terminal").await.unwrap().is_empty());
}

#[tokio::test]
async fn chunk_flush_failure_still_records_the_model_terminal() {
    let (store, recorder) = detailed_recorder("flush-failure").await;
    recorder
        .request(serde_json::json!({}), &serde_json::json!({"model":"test"}))
        .await
        .unwrap();
    sqlx::query("CREATE TRIGGER reject_test_chunks BEFORE INSERT ON llm_call_response_chunks BEGIN SELECT RAISE(FAIL, 'test chunk failure'); END").execute(store.pool()).await.unwrap();
    recorder.response_chunk(b"response").await.unwrap();
    recorder.completed(FinishReason::Stop).await.unwrap();
    assert!(recorder.is_finished());
    let status: String =
        sqlx::query_scalar("SELECT status FROM llm_calls WHERE call_id='flush-failure'")
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(status, "completed");
    assert!(store
        .llm_call_chunks("flush-failure")
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn terminal_logging_failure_rejects_success_and_allows_retry() {
    let (store, recorder) = detailed_recorder("terminal-log-failure").await;
    sqlx::query("CREATE TRIGGER reject_test_terminal BEFORE UPDATE OF status ON llm_calls WHEN NEW.status != 'running' BEGIN SELECT RAISE(FAIL, 'test terminal logging failure'); END").execute(store.pool()).await.unwrap();
    let error = recorder.completed(FinishReason::Stop).await.unwrap_err();
    assert!(error.to_string().contains("test terminal logging failure"));
    assert!(!recorder.is_finished());
    let status: String =
        sqlx::query_scalar("SELECT status FROM llm_calls WHERE call_id='terminal-log-failure'")
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(status, "running");
    sqlx::query("DROP TRIGGER reject_test_terminal")
        .execute(store.pool())
        .await
        .unwrap();
    recorder.completed(FinishReason::Stop).await.unwrap();
    assert!(recorder.is_finished());
}

#[tokio::test]
async fn dropping_an_unfinished_call_guard_marks_the_call_cancelled() {
    let (store, recorder) = detailed_recorder("cancel-on-drop").await;

    drop(recorder.cancel_on_drop());

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(1);
    loop {
        let status: String = sqlx::query_scalar("SELECT status FROM llm_calls WHERE call_id = ?")
            .bind("cancel-on-drop")
            .fetch_one(store.pool())
            .await
            .unwrap();
        if status == "cancelled" {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "unfinished recorder stayed running after its stream was dropped"
        );
        tokio::task::yield_now().await;
    }
}

/// A retry on the same call replaces the previous attempt's request, headers,
/// chunks, and metrics; the first terminal write remains final.
#[tokio::test]
async fn retrying_request_replaces_the_previous_attempt_before_the_terminal_write() {
    let (store, recorder) = detailed_recorder("retry-attempts").await;
    recorder
        .request(
            serde_json::json!({"content-type":"first"}),
            &serde_json::json!({"attempt":1}),
        )
        .await
        .unwrap();
    recorder.response_headers(503).await.unwrap();
    recorder.response_chunk(b"old attempt").await.unwrap();

    recorder
        .request(
            serde_json::json!({"content-type":"second"}),
            &serde_json::json!({"attempt":2}),
        )
        .await
        .unwrap();
    let request = store
        .llm_call_request("retry-attempts")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(request.body, serde_json::json!({"attempt":2}));
    assert_eq!(
        request.headers,
        serde_json::json!({"content-type":"second"})
    );
    let summary = store.llm_call("retry-attempts").await.unwrap().unwrap();
    assert_eq!(summary.http_status, None);
    assert_eq!(summary.response_bytes, 0);
    assert!(store
        .llm_call_chunks("retry-attempts")
        .await
        .unwrap()
        .is_empty());

    recorder.response_headers(200).await.unwrap();
    recorder.response_chunk(b"new attempt").await.unwrap();
    recorder.completed(FinishReason::Stop).await.unwrap();
    let chunks = store.llm_call_chunks("retry-attempts").await.unwrap();
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].data, "new attempt");
    let summary = store.llm_call("retry-attempts").await.unwrap().unwrap();
    assert_eq!(summary.status, "completed");
    assert_eq!(summary.http_status, Some(200));

    recorder
        .failed(&crate::Error::Provider("late".into()))
        .await
        .unwrap();
    let summary = store.llm_call("retry-attempts").await.unwrap().unwrap();
    assert_eq!(summary.status, "completed");
}

/// Attempt isolation covers every per-attempt metric, not only payloads.
/// A retry must clear attempt 1's usage and first-text/first-valid markers so
/// the persisted row describes only the attempt that produced the terminal.
#[tokio::test]
async fn retry_attempt_resets_usage_and_first_response_markers() {
    let (store, recorder) = detailed_recorder("retry-metrics").await;
    recorder
        .request(
            serde_json::json!({"content-type":"first"}),
            &serde_json::json!({"attempt":1}),
        )
        .await
        .unwrap();
    recorder.response_headers(200).await.unwrap();
    recorder
        .event(&ModelEvent::TextDelta("first text".into()))
        .await
        .unwrap();
    recorder
        .usage(Usage {
            input_tokens: Some(11),
            output_tokens: Some(7),
            total_tokens: Some(18),
            cache_read_tokens: Some(3),
            ..Default::default()
        })
        .await
        .unwrap();
    let first = store.llm_call("retry-metrics").await.unwrap().unwrap();
    assert_eq!(first.input_tokens, Some(11));
    assert_eq!(first.total_tokens, Some(18));
    assert!(first.first_text_at_ms.is_some());
    assert!(first.first_valid_response_at_ms.is_some());

    recorder
        .request(
            serde_json::json!({"content-type":"second"}),
            &serde_json::json!({"attempt":2}),
        )
        .await
        .unwrap();
    let reset = store.llm_call("retry-metrics").await.unwrap().unwrap();
    assert_eq!(reset.http_status, None);
    assert_eq!(reset.input_tokens, None);
    assert_eq!(reset.output_tokens, None);
    assert_eq!(reset.total_tokens, None);
    assert_eq!(reset.cache_read_tokens, None);
    assert_eq!(reset.cache_write_tokens, None);
    assert_eq!(reset.reasoning_tokens, None);
    assert_eq!(reset.usage, None);
    assert_eq!(reset.first_text_at_ms, None);
    assert_eq!(reset.first_valid_response_at_ms, None);
    assert_eq!(reset.ttft_ms, None);
    assert_eq!(reset.ttfr_ms, None);
    assert_eq!(reset.response_bytes, 0);
    assert_eq!(reset.stream_event_count, 0);

    recorder.response_headers(201).await.unwrap();
    recorder
        .event(&ModelEvent::TextDelta("second text".into()))
        .await
        .unwrap();
    recorder
        .usage(Usage {
            input_tokens: Some(2),
            output_tokens: Some(1),
            total_tokens: Some(3),
            ..Default::default()
        })
        .await
        .unwrap();
    recorder.completed(FinishReason::Stop).await.unwrap();
    let summary = store.llm_call("retry-metrics").await.unwrap().unwrap();
    assert_eq!(summary.status, "completed");
    assert_eq!(summary.http_status, Some(201));
    assert_eq!(summary.input_tokens, Some(2));
    assert_eq!(summary.output_tokens, Some(1));
    assert_eq!(summary.total_tokens, Some(3));
}

#[tokio::test]
async fn start_propagates_the_call_row_write_failure() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    store.pool().close().await;
    let result = CallRecorder::start(
        store,
        NewLlmCall {
            call_id: "closed-store".into(),
            invocation_id: "invocation".into(),
            conversation_id: "conversation".into(),
            provider_call_index: 0,
            model_hash: Some("test".into()),
            provider_type: ProviderType::OpenAiChat,
            provider_url: "https://example.com".into(),
            request_type: ProviderType::OpenAiChat,
            request_url: "https://example.com/chat/completions".into(),
            model_id: "test".into(),
            display_name: "Test".into(),
            reasoning_effort: None,
            context_window_tokens: None,
            fast: false,
            message_count: 1,
            tool_count: 0,
            detailed: false,
        },
    )
    .await;
    assert!(result.is_err(), "a failed running row must block dispatch");
}
