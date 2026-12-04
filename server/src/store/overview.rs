//! Aggregate usage and token-series queries for the desktop overview.

use std::collections::BTreeMap;

use chrono::Utc;
use sqlx::Row;

use crate::{
    model::{Overview, OverviewMetrics, TokenUsageBucket, TokenUsageGranularity},
    Result,
};

use super::Store;

const OVERVIEW_DAYS: u64 = 365;
/// Safety cap for auto buckets; ranges beyond it show their most recent buckets.
const MAX_RANGE_BUCKETS: i64 = 24 * 365;
const MAX_EXPLICIT_BUCKETS: i64 = 1440;
const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 60 * MINUTE_MS;
const DAY_MS: i64 = 24 * HOUR_MS;
const QUARTER_HOUR_MS: i64 = 15 * MINUTE_MS;
const HALF_HOUR_MS: i64 = 30 * MINUTE_MS;
/// In-flight calls are not history. Totals and the token series must exclude
/// them with the same predicate, so it lives in one place.
const EXCLUDE_RUNNING: &str = "status != 'running'";

impl Store {
    pub async fn overview(
        &self,
        start_ms: Option<i64>,
        end_ms: Option<i64>,
        model_hashes: Option<&str>,
        bucket_ms: Option<i64>,
        timezone_offset_minutes: Option<i32>,
    ) -> Result<Overview> {
        let timezone_offset_ms = i64::from(timezone_offset_minutes.unwrap_or(0)) * MINUTE_MS;
        let call_filters = llm_call_filters(start_ms, end_ms, model_hashes, Some(EXCLUDE_RUNNING));
        let call_row = bind_llm_call_filters(
            sqlx::query(&format!(
                "SELECT
                    COUNT(*) AS llm_calls,
                    COALESCE(SUM(status = 'completed'), 0) AS successful_calls,
                    COALESCE(SUM(status != 'completed'), 0) AS failed_calls
                 FROM llm_calls{call_filters}"
            )),
            start_ms,
            end_ms,
            model_hashes,
        )
        .fetch_one(&self.pool)
        .await?;
        let token_filters = llm_call_filters(start_ms, end_ms, model_hashes, Some(EXCLUDE_RUNNING));
        let token_row = bind_llm_call_filters(
            sqlx::query(&format!(
                "SELECT
                    COALESCE(SUM({fresh_input}), 0) AS input_tokens,
                    COALESCE(SUM(COALESCE(cache_read_tokens, 0)), 0) AS cache_read_tokens,
                    COALESCE(SUM(COALESCE(cache_write_tokens, 0)), 0) AS cache_write_tokens,
                    COALESCE(SUM(COALESCE(output_tokens, 0)), 0) AS output_tokens
                 FROM llm_calls{token_filters}",
                fresh_input = fresh_input_sql(),
            )),
            start_ms,
            end_ms,
            model_hashes,
        )
        .fetch_one(&self.pool)
        .await?;

        let input_tokens = non_negative(token_row.try_get("input_tokens")?);
        let cache_read_tokens = non_negative(token_row.try_get("cache_read_tokens")?);
        let cache_write_tokens = non_negative(token_row.try_get("cache_write_tokens")?);
        let output_tokens = non_negative(token_row.try_get("output_tokens")?);
        let prompt_tokens = saturating_sum(&[input_tokens, cache_read_tokens, cache_write_tokens]);
        let metrics = OverviewMetrics {
            llm_calls: call_row.try_get("llm_calls")?,
            successful_calls: call_row.try_get("successful_calls")?,
            failed_calls: call_row.try_get("failed_calls")?,
            token_usage: prompt_tokens.saturating_add(output_tokens),
            prompt_tokens,
            input_tokens,
            cache_read_tokens,
            cache_write_tokens,
            output_tokens,
        };

        let (token_usage_granularity, bucket_ms, series_start_ms, bucket_count) =
            token_usage_buckets(start_ms, end_ms, bucket_ms, timezone_offset_ms);
        let bucket_expression = format!(
            "((created_at_ms - {timezone_offset_ms}) / {bucket_ms}) * {bucket_ms} + {timezone_offset_ms}"
        );
        let series_sql = format!(
            "SELECT
                {bucket_expression} AS bucket_start_ms,
                COALESCE(SUM({fresh_input}), 0) AS input_tokens,
                COALESCE(SUM(COALESCE(cache_read_tokens, 0)), 0) AS cache_read_tokens,
                COALESCE(SUM(COALESCE(cache_write_tokens, 0)), 0) AS cache_write_tokens,
                COALESCE(SUM(COALESCE(output_tokens, 0)), 0) AS output_tokens
             FROM llm_calls
             WHERE created_at_ms >= ?
               AND (? IS NULL OR created_at_ms < ?)
               AND {EXCLUDE_RUNNING}
               AND (? IS NULL OR model_hash IN (SELECT value FROM json_each(?)))
             GROUP BY bucket_start_ms
             ORDER BY bucket_start_ms",
            fresh_input = fresh_input_sql(),
        );
        let rows = sqlx::query(&series_sql)
            .bind(start_ms.unwrap_or(series_start_ms).max(series_start_ms))
            .bind(end_ms)
            .bind(end_ms)
            .bind(model_hashes)
            .bind(model_hashes)
            .fetch_all(&self.pool)
            .await?;
        let mut recorded = rows
            .into_iter()
            .map(|row| {
                let bucket_start_ms: i64 = row.try_get("bucket_start_ms")?;
                Ok((
                    bucket_start_ms,
                    TokenUsageBucket {
                        bucket_start_ms,
                        input_tokens: non_negative(row.try_get("input_tokens")?),
                        cache_read_tokens: non_negative(row.try_get("cache_read_tokens")?),
                        cache_write_tokens: non_negative(row.try_get("cache_write_tokens")?),
                        output_tokens: non_negative(row.try_get("output_tokens")?),
                    },
                ))
            })
            .collect::<Result<BTreeMap<_, _>>>()?;
        let token_usage_series = (0..bucket_count)
            .map(|offset| series_start_ms.saturating_add(offset.saturating_mul(bucket_ms)))
            .map(|bucket_start_ms| {
                recorded
                    .remove(&bucket_start_ms)
                    .unwrap_or(TokenUsageBucket {
                        bucket_start_ms,
                        ..TokenUsageBucket::default()
                    })
            })
            .collect();

        Ok(Overview {
            metrics,
            token_usage_granularity,
            token_usage_series,
        })
    }
}

fn token_usage_buckets(
    start_ms: Option<i64>,
    end_ms: Option<i64>,
    requested_bucket_ms: Option<i64>,
    timezone_offset_ms: i64,
) -> (TokenUsageGranularity, i64, i64, i64) {
    if let (Some(start_ms), Some(end_ms)) = (start_ms, end_ms) {
        let duration_ms = end_ms.saturating_sub(start_ms).max(1);
        let explicit_bucket_ms = requested_bucket_ms.filter(|bucket_ms| *bucket_ms >= MINUTE_MS);
        let bucket_ms = explicit_bucket_ms.unwrap_or(if duration_ms > 15 * DAY_MS {
            DAY_MS
        } else if duration_ms > 7 * DAY_MS {
            HOUR_MS
        } else if duration_ms > 3 * DAY_MS {
            HALF_HOUR_MS
        } else if duration_ms > 6 * HOUR_MS {
            QUARTER_HOUR_MS
        } else {
            MINUTE_MS
        });
        let granularity = if bucket_ms < HOUR_MS {
            TokenUsageGranularity::Minute
        } else if bucket_ms < DAY_MS {
            TokenUsageGranularity::Hour
        } else {
            TokenUsageGranularity::Day
        };
        let max_buckets = if explicit_bucket_ms.is_some() {
            MAX_EXPLICIT_BUCKETS
        } else {
            MAX_RANGE_BUCKETS
        };
        let last_bucket_ms = (end_ms.saturating_sub(1).max(start_ms) - timezone_offset_ms)
            .div_euclid(bucket_ms)
            * bucket_ms
            + timezone_offset_ms;
        let first_bucket_ms =
            (start_ms - timezone_offset_ms).div_euclid(bucket_ms) * bucket_ms + timezone_offset_ms;
        let bucket_count =
            ((last_bucket_ms - first_bucket_ms).div_euclid(bucket_ms) + 1).clamp(1, max_buckets);
        let series_start_ms =
            last_bucket_ms.saturating_sub((bucket_count - 1).saturating_mul(bucket_ms));
        return (granularity, bucket_ms, series_start_ms, bucket_count);
    }

    let now_ms = Utc::now().timestamp_millis();
    let today_start_ms =
        (now_ms - timezone_offset_ms).div_euclid(DAY_MS) * DAY_MS + timezone_offset_ms;
    let series_start_ms = today_start_ms.saturating_sub(
        i64::try_from(OVERVIEW_DAYS - 1)
            .unwrap_or(0)
            .saturating_mul(DAY_MS),
    );
    (
        TokenUsageGranularity::Day,
        DAY_MS,
        series_start_ms,
        i64::try_from(OVERVIEW_DAYS).unwrap_or(0),
    )
}

fn fresh_input_sql() -> &'static str {
    "CASE
        WHEN request_type = 'anthropic' THEN MAX(0, COALESCE(input_tokens, 0))
        ELSE MAX(0, COALESCE(input_tokens, 0)
            - COALESCE(cache_read_tokens, 0)
            - COALESCE(cache_write_tokens, 0))
     END"
}

/// Builds a WHERE clause from the optional filters. A provided time range binds
/// directly against `created_at_ms` so SQLite can use the `llm_calls_created`
/// index, unlike a `(? IS NULL OR created_at_ms >= ?)` predicate that forces a
/// full table scan. Bind order matches `bind_llm_call_filters`.
fn llm_call_filters(
    start_ms: Option<i64>,
    end_ms: Option<i64>,
    model_hashes: Option<&str>,
    base: Option<&str>,
) -> String {
    let mut clauses: Vec<&str> = base.into_iter().collect();
    if start_ms.is_some() {
        clauses.push("created_at_ms >= ?");
    }
    if end_ms.is_some() {
        clauses.push("created_at_ms < ?");
    }
    if model_hashes.is_some() {
        clauses.push("model_hash IN (SELECT value FROM json_each(?))");
    }
    if clauses.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", clauses.join(" AND "))
    }
}

type SqliteQuery<'q> = sqlx::query::Query<'q, sqlx::Sqlite, sqlx::sqlite::SqliteArguments<'q>>;

fn bind_llm_call_filters<'q>(
    query: SqliteQuery<'q>,
    start_ms: Option<i64>,
    end_ms: Option<i64>,
    model_hashes: Option<&'q str>,
) -> SqliteQuery<'q> {
    let query = match start_ms {
        Some(start_ms) => query.bind(start_ms),
        None => query,
    };
    let query = match end_ms {
        Some(end_ms) => query.bind(end_ms),
        None => query,
    };
    match model_hashes {
        Some(model_hashes) => query.bind(model_hashes),
        None => query,
    }
}

fn non_negative(value: i64) -> i64 {
    value.max(0)
}

fn saturating_sum(values: &[i64]) -> i64 {
    values
        .iter()
        .fold(0_i64, |total, value| total.saturating_add(*value))
}
#[cfg(test)]
#[path = "../tests/unit/store/overview.rs"]
mod tests;
