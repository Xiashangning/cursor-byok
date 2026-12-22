use chrono::{Duration, Utc};

use super::*;

#[test]
fn token_usage_buckets_cover_ranges_boundaries_and_caps() {
    // Auto granularity follows the span: <=6h minute, <=3d quarter-hour,
    // <=7d half-hour, <=15d hourly, longer daily (capped at
    // MAX_RANGE_BUCKETS buckets).
    let start_ms = 1_800_000_000_000;
    let day_start_ms = start_ms - (start_ms % DAY_MS);
    let cases = [
        (
            "one hour",
            Some(start_ms),
            Some(start_ms + HOUR_MS),
            None,
            (TokenUsageGranularity::Minute, MINUTE_MS, start_ms, 60),
        ),
        (
            "six hours",
            Some(start_ms),
            Some(start_ms + 6 * HOUR_MS),
            None,
            (
                TokenUsageGranularity::Minute,
                MINUTE_MS,
                start_ms,
                6 * HOUR_MS.div_euclid(MINUTE_MS),
            ),
        ),
        (
            "just over six hours",
            Some(day_start_ms),
            Some(day_start_ms + 6 * HOUR_MS + 1),
            None,
            (
                TokenUsageGranularity::Minute,
                QUARTER_HOUR_MS,
                day_start_ms,
                6 * HOUR_MS.div_euclid(QUARTER_HOUR_MS) + 1,
            ),
        ),
        (
            "three days",
            Some(day_start_ms),
            Some(day_start_ms + 3 * DAY_MS),
            None,
            (
                TokenUsageGranularity::Minute,
                QUARTER_HOUR_MS,
                day_start_ms,
                3 * DAY_MS.div_euclid(QUARTER_HOUR_MS),
            ),
        ),
        (
            "just over three days",
            Some(day_start_ms),
            Some(day_start_ms + 3 * DAY_MS + 1),
            None,
            (
                TokenUsageGranularity::Minute,
                HALF_HOUR_MS,
                day_start_ms,
                3 * DAY_MS.div_euclid(HALF_HOUR_MS) + 1,
            ),
        ),
        (
            "seven days",
            Some(day_start_ms),
            Some(day_start_ms + 7 * DAY_MS),
            None,
            (
                TokenUsageGranularity::Minute,
                HALF_HOUR_MS,
                day_start_ms,
                7 * DAY_MS.div_euclid(HALF_HOUR_MS),
            ),
        ),
        (
            "just over seven days",
            Some(day_start_ms),
            Some(day_start_ms + 7 * DAY_MS + 1),
            None,
            (
                TokenUsageGranularity::Hour,
                HOUR_MS,
                day_start_ms,
                7 * 24 + 1,
            ),
        ),
        (
            "fifteen days",
            Some(day_start_ms),
            Some(day_start_ms + 15 * DAY_MS),
            None,
            (TokenUsageGranularity::Hour, HOUR_MS, day_start_ms, 15 * 24),
        ),
        (
            "just over fifteen days",
            Some(day_start_ms),
            Some(day_start_ms + 15 * DAY_MS + 1),
            None,
            (TokenUsageGranularity::Day, DAY_MS, day_start_ms, 16),
        ),
        (
            "one month",
            Some(day_start_ms),
            Some(day_start_ms + 30 * DAY_MS),
            None,
            (TokenUsageGranularity::Day, DAY_MS, day_start_ms, 30),
        ),
        (
            "auto day cap",
            Some(day_start_ms),
            Some(day_start_ms + 10_000 * DAY_MS),
            None,
            (
                TokenUsageGranularity::Day,
                DAY_MS,
                day_start_ms + (10_000 - MAX_RANGE_BUCKETS) * DAY_MS,
                MAX_RANGE_BUCKETS,
            ),
        ),
        (
            "minute boundary",
            Some(start_ms + MINUTE_MS - 1_000),
            Some(start_ms + MINUTE_MS + 1_000),
            None,
            (TokenUsageGranularity::Minute, MINUTE_MS, start_ms, 2),
        ),
        (
            "explicit fifteen-minute day",
            Some(start_ms),
            Some(start_ms + DAY_MS),
            Some(15 * MINUTE_MS),
            (TokenUsageGranularity::Minute, 15 * MINUTE_MS, start_ms, 96),
        ),
        (
            "explicit thirty-minute day",
            Some(start_ms),
            Some(start_ms + DAY_MS),
            Some(30 * MINUTE_MS),
            (TokenUsageGranularity::Minute, 30 * MINUTE_MS, start_ms, 48),
        ),
        (
            "explicit hourly month",
            Some(start_ms),
            Some(start_ms + 30 * DAY_MS),
            Some(HOUR_MS),
            (TokenUsageGranularity::Hour, HOUR_MS, start_ms, 720),
        ),
        (
            "explicit minute cap",
            Some(start_ms),
            Some(start_ms + 7 * DAY_MS),
            Some(MINUTE_MS),
            (
                TokenUsageGranularity::Minute,
                MINUTE_MS,
                start_ms + 7 * DAY_MS - MAX_EXPLICIT_BUCKETS * MINUTE_MS,
                MAX_EXPLICIT_BUCKETS,
            ),
        ),
        (
            "single boundary",
            Some(start_ms),
            Some(start_ms),
            None,
            (TokenUsageGranularity::Minute, MINUTE_MS, start_ms, 1),
        ),
    ];

    for (name, start, end, explicit_bucket_ms, expected) in cases {
        let actual = token_usage_buckets(start, end, explicit_bucket_ms, 0);
        assert_eq!(actual, expected, "case: {name}");
    }
}

#[test]
fn token_usage_buckets_align_to_requested_timezone() {
    let start_ms = 1_800_000_000_000;
    let timezone_offset_ms = -8 * HOUR_MS;
    let (_, bucket_ms, series_start_ms, bucket_count) = token_usage_buckets(
        Some(start_ms),
        Some(start_ms + DAY_MS),
        Some(DAY_MS),
        timezone_offset_ms,
    );

    assert_eq!(bucket_ms, DAY_MS);
    assert_eq!(bucket_count, 2);
    // The desktop passes `Date#getTimezoneOffset()`, which is -480 for UTC+8.
    // 1_800_000_000_000 is 2027-01-15T08:00:00Z, i.e. 16:00 on Jan 15 in
    // UTC+8, so the first day bucket must start at local midnight on Jan 15:
    // 2027-01-14T16:00:00Z.
    assert_eq!(series_start_ms, 1_799_942_400_000);
}

#[tokio::test]
async fn overview_aggregates_llm_calls_and_normalizes_token_usage() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("overview.db").display()
    ))
    .await
    .unwrap();
    let now = Utc::now().timestamp_millis();
    insert_call(&store, "openai", "openai-responses", now, [100, 20, 80, 0]).await;
    insert_call(&store, "secondary", "openai-chat", now, [30, 10, 50, 5]).await;
    sqlx::query("UPDATE llm_calls SET status = 'error' WHERE call_id = 'secondary'")
        .execute(&store.pool)
        .await
        .unwrap();
    insert_call(
        &store,
        "old",
        "openai-chat",
        (Utc::now() - Duration::days(400)).timestamp_millis(),
        [10, 5, 0, 0],
    )
    .await;

    let overview = store.overview(None, None, None, None, None).await.unwrap();
    assert_eq!(overview.metrics.llm_calls, 3);
    assert_eq!(overview.metrics.successful_calls, 2);
    assert_eq!(overview.metrics.failed_calls, 1);
    assert_eq!(overview.metrics.input_tokens, 30);
    assert_eq!(overview.metrics.cache_read_tokens, 130);
    assert_eq!(overview.metrics.cache_write_tokens, 5);
    assert_eq!(overview.metrics.output_tokens, 35);
    assert_eq!(overview.metrics.prompt_tokens, 165);
    assert_eq!(overview.metrics.token_usage, 200);
    assert_eq!(overview.token_usage_granularity, TokenUsageGranularity::Day);
    assert_eq!(overview.token_usage_series.len(), OVERVIEW_DAYS as usize);

    // A one-millisecond window anchored on the same `now` selects the two
    // current rows without a second clock read, so the expected bucket cannot
    // move when the wall clock crosses UTC midnight.
    let fixed = store
        .overview(Some(now), Some(now + 1), None, None, None)
        .await
        .unwrap();
    assert_eq!(fixed.metrics.llm_calls, 2);
    assert_eq!(fixed.token_usage_series.len(), 1);
    let bucket = &fixed.token_usage_series[0];
    assert_eq!(bucket.input_tokens, 20); // (100 - 80) + max(0, 30 - 50 - 5)
    assert_eq!(bucket.cache_read_tokens, 130); // 80 + 50
    assert_eq!(bucket.cache_write_tokens, 5);
    assert_eq!(bucket.output_tokens, 30); // 20 + 10
    assert_eq!(bucket.total_tokens(), 185); // 20 + 130 + 5 + 30
}

#[tokio::test]
async fn overview_filters_metrics_and_usage_by_time_range() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("ranged-overview.db").display()
    ))
    .await
    .unwrap();
    let now = 1_800_000_030_000;
    insert_call(&store, "inside", "openai-responses", now, [20, 5, 10, 2]).await;
    insert_call(
        &store,
        "outside",
        "openai-chat",
        now - Duration::hours(2).num_milliseconds(),
        [100, 50, 40, 20],
    )
    .await;

    let overview = store
        .overview(Some(now - 1_000), Some(now + 1_000), None, None, None)
        .await
        .unwrap();

    assert_eq!(overview.metrics.llm_calls, 1);
    assert_eq!(overview.metrics.input_tokens, 8);
    assert_eq!(overview.metrics.cache_read_tokens, 10);
    assert_eq!(overview.metrics.cache_write_tokens, 2);
    assert_eq!(overview.metrics.output_tokens, 5);
    assert_eq!(
        overview.token_usage_granularity,
        TokenUsageGranularity::Minute
    );
    assert_eq!(overview.token_usage_series.len(), 1);
    assert_eq!(overview.token_usage_series[0].total_tokens(), 25);

    let filtered = store
        .overview(
            Some(now - 1_000),
            Some(now + 1_000),
            Some(r#"["missing-model"]"#),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(filtered.metrics.llm_calls, 0);
    assert_eq!(filtered.metrics.token_usage, 0);
    assert_eq!(filtered.token_usage_series[0].total_tokens(), 0);
}

#[tokio::test]
async fn overview_honors_explicit_bucket_ms_within_range() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("bucketed-overview.db").display()
    ))
    .await
    .unwrap();
    let base_ms = 1_800_000_000_000;
    insert_call(
        &store,
        "before",
        "openai-chat",
        base_ms - HOUR_MS,
        [500, 0, 0, 0],
    )
    .await;
    insert_call(
        &store,
        "first",
        "openai-chat",
        base_ms + MINUTE_MS,
        [10, 0, 0, 0],
    )
    .await;
    insert_call(
        &store,
        "second",
        "openai-chat",
        base_ms + 20 * MINUTE_MS,
        [30, 0, 0, 0],
    )
    .await;

    let overview = store
        .overview(
            Some(base_ms),
            Some(base_ms + HOUR_MS),
            None,
            Some(15 * MINUTE_MS),
            None,
        )
        .await
        .unwrap();

    assert_eq!(overview.metrics.llm_calls, 2);
    assert_eq!(
        overview.token_usage_granularity,
        TokenUsageGranularity::Minute
    );
    assert_eq!(overview.token_usage_series.len(), 4);
    assert_eq!(overview.token_usage_series[0].input_tokens, 10);
    assert_eq!(overview.token_usage_series[1].input_tokens, 30);
    assert_eq!(overview.token_usage_series[2].total_tokens(), 0);
}

#[tokio::test]
async fn running_calls_are_excluded_from_metrics_and_the_token_series() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("running-overview.db").display()
    ))
    .await
    .unwrap();
    let base = 1_800_000_000_000;
    insert_call_with_status(
        &store,
        "completed",
        "openai-responses",
        base,
        [10, 0, 0, 0],
        "completed",
    )
    .await;
    insert_call_with_status(
        &store,
        "running",
        "openai-responses",
        base,
        [900, 0, 0, 0],
        "running",
    )
    .await;
    insert_call_with_status(
        &store,
        "failed",
        "openai-responses",
        base,
        [5, 0, 0, 0],
        "error",
    )
    .await;

    let overview = store
        .overview(Some(base), Some(base + MINUTE_MS), None, None, None)
        .await
        .unwrap();
    assert_eq!(overview.metrics.llm_calls, 2);
    assert_eq!(overview.metrics.input_tokens, 15);
    assert_eq!(overview.token_usage_series.len(), 1);
    assert_eq!(overview.token_usage_series[0].input_tokens, 15);
    assert_eq!(overview.token_usage_series[0].total_tokens(), 15);
}

#[tokio::test]
async fn single_boundary_range_reports_the_requested_bucket_only() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("boundary-overview.db").display()
    ))
    .await
    .unwrap();
    let base = 1_800_000_000_000;
    insert_call(&store, "at-boundary", "openai-chat", base, [7, 0, 0, 0]).await;

    let overview = store
        .overview(Some(base), Some(base), None, None, None)
        .await
        .unwrap();
    assert_eq!(overview.metrics.llm_calls, 0);
    assert_eq!(overview.metrics.token_usage, 0);
    assert_eq!(overview.token_usage_series.len(), 1);
    assert_eq!(overview.token_usage_series[0].bucket_start_ms, base);
    assert_eq!(overview.token_usage_series[0].total_tokens(), 0);
}

async fn insert_call(
    store: &Store,
    call_id: &str,
    request_type: &str,
    created_at_ms: i64,
    usage: [i64; 4],
) {
    insert_call_with_status(
        store,
        call_id,
        request_type,
        created_at_ms,
        usage,
        "completed",
    )
    .await;
}

async fn insert_call_with_status(
    store: &Store,
    call_id: &str,
    request_type: &str,
    created_at_ms: i64,
    usage: [i64; 4],
    status: &str,
) {
    let [input_tokens, output_tokens, cache_read_tokens, cache_write_tokens] = usage;
    sqlx::query(
        "INSERT INTO llm_calls(
                call_id, invocation_id, conversation_id, provider_call_index, provider_type,
                provider_url, request_type, request_url, model_id, display_name, status,
                created_at_ms, input_tokens, output_tokens, cache_read_tokens,
                cache_write_tokens, message_count, tool_count, detailed)
             VALUES (?, ?, 'conversation', 0, ?, '', ?, '', 'model', 'Model',
                ?, ?, ?, ?, ?, ?, 0, 0, 0)",
    )
    .bind(call_id)
    .bind(call_id)
    .bind(request_type)
    .bind(request_type)
    .bind(status)
    .bind(created_at_ms)
    .bind(input_tokens)
    .bind(output_tokens)
    .bind(cache_read_tokens)
    .bind(cache_write_tokens)
    .execute(&store.pool)
    .await
    .unwrap();
}
