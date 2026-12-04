//! Token usage and aggregate token-series shapes.
use serde::{Deserialize, Serialize};

/// Token accounting reported by a provider or plugin. Every field is optional:
/// providers omit axes they do not report, and absence is not zero.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Usage {
    pub input_tokens: Option<u64>,
    /// Input tokens including cache reads/writes; the raw provider context size.
    pub context_input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub total_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub cache_write_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct OverviewMetrics {
    pub llm_calls: i64,
    pub successful_calls: i64,
    pub failed_calls: i64,
    pub token_usage: i64,
    pub prompt_tokens: i64,
    pub input_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub output_tokens: i64,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum TokenUsageGranularity {
    #[default]
    Minute,
    Hour,
    Day,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct TokenUsageBucket {
    pub bucket_start_ms: i64,
    pub input_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub output_tokens: i64,
}

impl TokenUsageBucket {
    /// The bucket's total is derived, never stored: fresh input plus both cache
    /// axes plus output, matching the overview metric definition.
    pub fn total_tokens(&self) -> i64 {
        self.input_tokens
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.cache_write_tokens)
            .saturating_add(self.output_tokens)
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Overview {
    pub metrics: OverviewMetrics,
    pub token_usage_granularity: TokenUsageGranularity,
    pub token_usage_series: Vec<TokenUsageBucket>,
}

#[cfg(test)]
#[path = "../tests/unit/model/usage.rs"]
mod tests;
