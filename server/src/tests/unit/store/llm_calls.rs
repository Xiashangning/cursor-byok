use super::*;
use crate::model::{ProviderType, Usage};

fn recorded_call(call_id: &str, invocation: &str, index: i64) -> NewLlmCall {
    NewLlmCall {
        call_id: call_id.into(),
        invocation_id: invocation.into(),
        conversation_id: "conversation".into(),
        provider_call_index: index,
        model_hash: Some("model".into()),
        provider_type: ProviderType::OpenAiChat,
        provider_url: "https://provider.invalid/v1".into(),
        request_type: ProviderType::OpenAiChat,
        request_url: "https://provider.invalid/v1/chat/completions".into(),
        model_id: "upstream".into(),
        display_name: "Test".into(),
        reasoning_effort: Some("high".into()),
        context_window_tokens: Some(200_000),
        fast: true,
        message_count: 3,
        tool_count: 2,
        detailed: true,
    }
}

#[tokio::test]
async fn provider_call_round_trips_every_summary_field() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let body = serde_json::json!({"model": "upstream"});
    let request_bytes = serde_json::to_string(&body).unwrap().len() as i64;
    store
        .start_llm_call(&recorded_call("call", "invocation", 4))
        .await
        .unwrap();
    store
        .record_llm_request(
            "call",
            &serde_json::json!({"authorization": "redacted"}),
            &body,
            true,
        )
        .await
        .unwrap();
    store
        .record_llm_response_headers("call", 12, 200)
        .await
        .unwrap();
    store
        .record_llm_chunks("call", &[BufferedLlmChunk::new(0, 3, b"chunk-0")], true)
        .await
        .unwrap();
    store.record_llm_first_text("call", 20).await.unwrap();
    store
        .record_llm_first_valid_response("call", 18)
        .await
        .unwrap();
    let usage = Usage {
        input_tokens: Some(10),
        context_input_tokens: Some(12),
        output_tokens: Some(4),
        total_tokens: Some(14),
        cache_read_tokens: Some(2),
        cache_write_tokens: Some(1),
        reasoning_tokens: Some(3),
    };
    store.record_llm_usage("call", usage).await.unwrap();
    store
        .finish_llm_call(
            "call",
            "completed",
            Some("stop"),
            30,
            Some("provider-error"),
            Some("boom"),
        )
        .await
        .unwrap();
    // Distinct sentinels make every time-column mapping unambiguous.
    sqlx::query(
        "UPDATE llm_calls SET created_at_ms = 100, request_started_at_ms = 101,
         response_headers_at_ms = 102, first_event_at_ms = 103, first_text_at_ms = 104,
         first_valid_response_at_ms = 105, finished_at_ms = 106 WHERE call_id = 'call'",
    )
    .execute(store.pool())
    .await
    .unwrap();

    let summary = store.llm_call("call").await.unwrap().unwrap();
    // All 43 LlmCallSummary fields, with distinct values per field.
    assert_eq!(summary.call_id, "call");
    assert_eq!(summary.invocation_id, "invocation");
    assert_eq!(summary.conversation_id, "conversation");
    assert_eq!(summary.provider_call_index, 4);
    assert_eq!(summary.model_hash.as_deref(), Some("model"));
    assert_eq!(summary.provider_type, "openai-chat");
    assert_eq!(summary.provider_url, "https://provider.invalid/v1");
    assert_eq!(summary.request_type, "openai-chat");
    assert_eq!(
        summary.request_url,
        "https://provider.invalid/v1/chat/completions"
    );
    assert_eq!(summary.model_id, "upstream");
    assert_eq!(summary.display_name, "Test");
    assert_eq!(summary.status, "completed");
    assert_eq!(summary.finish_reason.as_deref(), Some("stop"));
    assert_eq!(summary.created_at_ms, 100);
    assert_eq!(summary.request_started_at_ms, Some(101));
    assert_eq!(summary.response_headers_at_ms, Some(102));
    assert_eq!(summary.first_event_at_ms, Some(103));
    assert_eq!(summary.first_text_at_ms, Some(104));
    assert_eq!(summary.first_valid_response_at_ms, Some(105));
    assert_eq!(summary.finished_at_ms, Some(106));
    assert_eq!(summary.ttfb_ms, Some(12));
    assert_eq!(summary.ttft_ms, Some(20));
    assert_eq!(summary.ttfr_ms, Some(18));
    assert_eq!(summary.duration_ms, Some(30));
    assert_eq!(summary.input_tokens, Some(10));
    assert_eq!(summary.output_tokens, Some(4));
    assert_eq!(summary.total_tokens, Some(14));
    assert_eq!(summary.cache_read_tokens, Some(2));
    assert_eq!(summary.cache_write_tokens, Some(1));
    assert_eq!(summary.reasoning_tokens, Some(3));
    assert_eq!(summary.usage, Some(serde_json::to_value(usage).unwrap()));
    assert_eq!(summary.message_count, 3);
    assert_eq!(summary.tool_count, 2);
    assert_eq!(summary.request_bytes, Some(request_bytes));
    assert_eq!(summary.response_bytes, 7);
    assert_eq!(summary.stream_event_count, 1);
    assert_eq!(summary.http_status, Some(200));
    assert_eq!(summary.error_kind.as_deref(), Some("provider-error"));
    assert_eq!(summary.error_message.as_deref(), Some("boom"));
    assert!(summary.detailed);
    assert_eq!(summary.reasoning_effort.as_deref(), Some("high"));
    assert_eq!(summary.context_window_tokens, Some(200_000));
    assert!(summary.fast);

    let request = store.llm_call_request("call").await.unwrap().unwrap();
    assert_eq!(request.headers["authorization"], "redacted");
    assert_eq!(request.body["model"], "upstream");
    let chunks = store.llm_call_chunks("call").await.unwrap();
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].seq, 0);
    assert_eq!(chunks[0].data, "chunk-0");
    assert_eq!(chunks[0].byte_count, 7);
}

#[tokio::test]
async fn plugin_calls_record_without_a_model_config_row() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let mut call = recorded_call("plugin-call", "plugin-invocation", 0);
    call.model_hash = None;
    call.provider_type = ProviderType::Plugin;
    call.request_type = ProviderType::Plugin;
    call.provider_url = "plugin://dev.example/codex".into();
    call.request_url = "plugin://dev.example/codex".into();
    call.detailed = false;
    store.start_llm_call(&call).await.unwrap();
    store
        .finish_llm_call("plugin-call", "completed", None, 10, None, None)
        .await
        .unwrap();
    let summary = store.llm_call("plugin-call").await.unwrap().unwrap();
    assert_eq!(summary.model_hash, None);
    assert_eq!(summary.provider_type, "plugin");
}

#[tokio::test]
async fn duplicate_invocation_index_is_rejected_before_dispatch() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    store
        .start_llm_call(&recorded_call("call-1", "invocation", 0))
        .await
        .unwrap();
    let duplicate = store
        .start_llm_call(&recorded_call("call-2", "invocation", 0))
        .await;
    assert!(
        duplicate.is_err(),
        "a second dispatch must not share an index"
    );
    assert_eq!(store.llm_calls(10).await.unwrap().len(), 1);

    // 同一 conversation 的不同 invocation,或同一 invocation 的下一个 index
    // 都是独立的 provider dispatch。
    store
        .start_llm_call(&recorded_call("call-3", "invocation", 1))
        .await
        .unwrap();
    store
        .start_llm_call(&recorded_call("call-4", "other-invocation", 0))
        .await
        .unwrap();
    assert_eq!(store.llm_calls(10).await.unwrap().len(), 3);
}

#[tokio::test]
async fn recovery_only_interrupts_running_calls() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    for (call_id, status) in [
        ("running", "running"),
        ("completed", "completed"),
        ("error", "error"),
        ("cancelled", "cancelled"),
        ("interrupted", "interrupted"),
    ] {
        store
            .start_llm_call(&recorded_call(call_id, call_id, 0))
            .await
            .unwrap();
        if status != "running" {
            store
                .finish_llm_call(call_id, status, None, 9, Some("existing"), Some("kept"))
                .await
                .unwrap();
        }
    }
    let recovered = store.recover_llm_calls_interrupted().await.unwrap();
    assert_eq!(recovered, 1);

    for call_id in ["completed", "error", "cancelled", "interrupted"] {
        let summary = store.llm_call(call_id).await.unwrap().unwrap();
        assert_eq!(
            summary.status,
            if call_id == "interrupted" {
                "interrupted"
            } else {
                call_id
            }
        );
        assert_eq!(summary.error_message.as_deref(), Some("kept"));
        assert_eq!(summary.duration_ms, Some(9));
    }
    let running = store.llm_call("running").await.unwrap().unwrap();
    assert_eq!(running.status, "interrupted");
    assert_eq!(running.error_kind.as_deref(), Some("interrupted"));
    assert!(running.error_message.is_some());
    assert!(running.finished_at_ms.is_some());

    // 第二次恢复没有 running 行可改,不会重写终态。
    assert_eq!(store.recover_llm_calls_interrupted().await.unwrap(), 0);
    let again = store.llm_call("running").await.unwrap().unwrap();
    assert_eq!(again.finished_at_ms, running.finished_at_ms);
}

#[tokio::test]
async fn lifecycle_recovery_preserves_unowned_running_calls() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    store
        .start_llm_call(&recorded_call("node-call", "node-invocation", 0))
        .await
        .unwrap();
    store
        .start_llm_call(&recorded_call("commit-call", "commit-invocation", 0))
        .await
        .unwrap();

    assert_eq!(
        store.recover_llm_calls_interrupted_for(&[]).await.unwrap(),
        0
    );
    assert_eq!(
        store
            .recover_llm_calls_interrupted_for(&["node-call".into()])
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        store.llm_call("node-call").await.unwrap().unwrap().status,
        "interrupted"
    );
    assert_eq!(
        store.llm_call("commit-call").await.unwrap().unwrap().status,
        "running"
    );

    store
        .record_llm_chunks(
            "commit-call",
            &[BufferedLlmChunk::new(0, 1, b"commit response")],
            true,
        )
        .await
        .unwrap();
    store
        .record_llm_usage(
            "commit-call",
            Usage {
                input_tokens: Some(3),
                output_tokens: Some(2),
                total_tokens: Some(5),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    store
        .finish_llm_call("commit-call", "completed", Some("stop"), 8, None, None)
        .await
        .unwrap();

    let commit = store.llm_call("commit-call").await.unwrap().unwrap();
    assert_eq!(commit.status, "completed");
    assert_eq!(commit.response_bytes, 15);
    assert_eq!(commit.input_tokens, Some(3));
    assert_eq!(commit.output_tokens, Some(2));
    let chunks = store.llm_call_chunks("commit-call").await.unwrap();
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].data, "commit response");
}

#[tokio::test]
async fn chunk_data_decodes_utf8_across_raw_byte_boundaries() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    store
        .start_llm_call(&recorded_call("utf8-call", "utf8-invocation", 0))
        .await
        .unwrap();
    let text = "data: 中文🙂🚀\n\n";
    let recorded = text
        .as_bytes()
        .iter()
        .enumerate()
        .map(|(index, byte)| {
            BufferedLlmChunk::new(index as i64, index as i64, std::slice::from_ref(byte))
        })
        .collect::<Vec<_>>();
    store
        .record_llm_chunks("utf8-call", &recorded, true)
        .await
        .unwrap();

    let chunks = store.llm_call_chunks("utf8-call").await.unwrap();
    assert_eq!(chunks.len(), text.len());
    for (index, chunk) in chunks.iter().enumerate() {
        assert_eq!(chunk.seq, index as i64);
        assert_eq!(chunk.received_offset_ms, index as i64);
        assert_eq!(chunk.byte_count, 1);
    }
    assert_eq!(
        chunks
            .iter()
            .map(|chunk| chunk.data.as_str())
            .collect::<String>(),
        text
    );

    let raw = sqlx::query_scalar::<_, Vec<u8>>(
        "SELECT data FROM llm_call_response_chunks WHERE call_id = ? ORDER BY seq",
    )
    .bind("utf8-call")
    .fetch_all(store.pool())
    .await
    .unwrap()
    .concat();
    assert_eq!(raw, text.as_bytes());
}

#[tokio::test]
async fn finished_calls_ignore_late_events_and_invalid_status() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    store
        .start_llm_call(&recorded_call("call", "invocation", 0))
        .await
        .unwrap();
    store
        .finish_llm_call(
            "call",
            "cancelled",
            Some("cancelled"),
            4,
            Some("cancelled"),
            None,
        )
        .await
        .unwrap();
    store
        .record_llm_usage("call", Usage::default())
        .await
        .unwrap();
    store.record_llm_first_text("call", 1).await.unwrap();
    store
        .finish_llm_call("call", "completed", Some("stop"), 8, None, None)
        .await
        .unwrap();
    let summary = store.llm_call("call").await.unwrap().unwrap();
    assert_eq!(summary.status, "cancelled");
    assert_eq!(summary.finish_reason.as_deref(), Some("cancelled"));
    assert_eq!(summary.duration_ms, Some(4));
    assert_eq!(summary.first_text_at_ms, None);

    // 状态字符串由数据库 CHECK 约束兜底;未知值必须显式失败。
    store
        .start_llm_call(&recorded_call("bad", "bad-invocation", 0))
        .await
        .unwrap();
    assert!(store
        .finish_llm_call("bad", "success", None, 1, None, None)
        .await
        .is_err());
}

#[tokio::test]
async fn list_limit_is_bounded_and_empty_details_are_absent() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    for index in 0..3 {
        store
            .start_llm_call(&recorded_call(
                &format!("call-{index}"),
                "invocation",
                index,
            ))
            .await
            .unwrap();
    }
    assert_eq!(store.llm_calls(0).await.unwrap().len(), 1);
    assert_eq!(store.llm_calls(1000).await.unwrap().len(), 3);
    assert!(store.llm_call("missing").await.unwrap().is_none());
    assert!(store.llm_call_request("missing").await.unwrap().is_none());
    assert!(store.llm_call_chunks("missing").await.unwrap().is_empty());
}
