//! Every provider attempt keeps its own usage row. Retries and summary
//! attempts receive new `provider_call_index` values inside the same canonical
//! invocation, so persistence must never overwrite an earlier attempt.
use super::*;
use crate::model::{NewLlmCall, ProviderType};

fn call(call_id: &str, index: i64, message_count: usize) -> NewLlmCall {
    NewLlmCall {
        call_id: call_id.into(),
        invocation_id: "invocation".into(),
        conversation_id: "conversation".into(),
        provider_call_index: index,
        model_hash: Some("test".into()),
        provider_type: ProviderType::Plugin,
        provider_url: "plugin://test".into(),
        request_type: ProviderType::Plugin,
        request_url: "plugin://test".into(),
        model_id: "test".into(),
        display_name: "test".into(),
        reasoning_effort: None,
        context_window_tokens: None,
        fast: false,
        message_count,
        tool_count: 0,
        detailed: false,
    }
}

fn usage(input: u64, output: u64) -> Usage {
    Usage {
        input_tokens: Some(input),
        context_input_tokens: Some(input),
        output_tokens: Some(output),
        total_tokens: Some(input + output),
        ..Default::default()
    }
}

#[tokio::test]
async fn retry_and_summary_attempts_keep_distinct_usage_rows() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let attempts = [
        ("attempt-0", 0_i64, 3_usize, usage(10, 1)),
        ("attempt-1", 1, 3, usage(20, 2)),
        ("attempt-2", 2, 5, usage(30, 3)),
    ];
    for (call_id, index, message_count, usage) in attempts {
        store
            .start_llm_call(&call(call_id, index, message_count))
            .await
            .unwrap();
        store.record_llm_usage(call_id, usage).await.unwrap();
        store
            .finish_llm_call(call_id, "completed", Some("stop"), 1, None, None)
            .await
            .unwrap();
    }

    let rows = store.llm_calls(10).await.unwrap();
    assert_eq!(rows.len(), attempts.len());
    let mut total = 0_i64;
    for (call_id, index, message_count, expected) in attempts {
        let row = rows
            .iter()
            .find(|row| row.call_id == call_id)
            .unwrap_or_else(|| panic!("missing usage row for {call_id}"));
        assert_eq!(row.provider_call_index, index);
        assert_eq!(row.message_count, message_count as i64);
        assert_eq!(row.usage, Some(serde_json::to_value(expected).unwrap()));
        assert_eq!(
            row.input_tokens,
            Some(expected.input_tokens.unwrap() as i64)
        );
        assert_eq!(
            row.output_tokens,
            Some(expected.output_tokens.unwrap() as i64)
        );
        assert_eq!(
            row.total_tokens,
            Some(expected.total_tokens.unwrap() as i64)
        );
        total += row.total_tokens.unwrap();
    }
    assert_eq!(total, 66);
}
