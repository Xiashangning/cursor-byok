use super::*;

#[test]
fn usage_round_trips_every_axis_and_keeps_absence_distinct() {
    let usage = Usage {
        input_tokens: Some(10),
        context_input_tokens: None,
        output_tokens: Some(4),
        total_tokens: Some(14),
        cache_read_tokens: Some(2),
        cache_write_tokens: None,
        reasoning_tokens: Some(3),
    };
    let json = serde_json::to_value(usage).unwrap();
    assert_eq!(json["input_tokens"], 10);
    assert_eq!(json["context_input_tokens"], serde_json::Value::Null);
    assert_eq!(json["cache_write_tokens"], serde_json::Value::Null);
    let decoded: Usage = serde_json::from_value(json).unwrap();
    assert_eq!(decoded, usage);

    // context_input_tokens is the raw provider context size, not a second name
    // for input_tokens.
    let context = Usage {
        input_tokens: Some(10),
        context_input_tokens: Some(12),
        ..Default::default()
    };
    assert_ne!(context.input_tokens, context.context_input_tokens);
}

#[test]
fn granularity_is_lowercase_and_bucket_total_is_derived() {
    for (granularity, wire) in [
        (TokenUsageGranularity::Minute, "\"minute\""),
        (TokenUsageGranularity::Hour, "\"hour\""),
        (TokenUsageGranularity::Day, "\"day\""),
    ] {
        assert_eq!(serde_json::to_string(&granularity).unwrap(), wire);
    }
    let bucket = TokenUsageBucket {
        bucket_start_ms: 1,
        input_tokens: 50,
        cache_read_tokens: 130,
        cache_write_tokens: 5,
        output_tokens: 30,
    };
    assert_eq!(bucket.total_tokens(), 215);
    assert_eq!(TokenUsageBucket::default().total_tokens(), 0);
    assert_eq!(
        TokenUsageBucket {
            input_tokens: i64::MAX,
            cache_read_tokens: 1,
            ..Default::default()
        }
        .total_tokens(),
        i64::MAX,
        "total must saturate instead of wrapping"
    );
}
