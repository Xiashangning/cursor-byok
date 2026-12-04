//! Aggregates and ranks results from search sources.
use std::{cmp::Ordering, collections::HashMap};

use futures_util::future::join_all;

use crate::store::Store;

use super::{catalog, engine::EngineError, SearchEngine, SearchHit, WebFetch};

const RRF_K: f64 = 60.0;
const MAX_RESULTS: usize = 15;

#[derive(Clone)]
pub struct WebSearch {
    client: SearchClient,
    engines: Vec<SearchEngine>,
}

#[derive(Clone)]
enum SearchClient {
    Managed(Store),
    Direct(reqwest::Client),
}

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct SearchError {
    message: String,
    #[source]
    cause: Option<EngineError>,
}

impl SearchError {
    pub(crate) fn into_backend_error(self) -> crate::Error {
        match self.cause {
            Some(EngineError::Status(status)) => crate::Error::ProviderStatus {
                status,
                message: self.message,
            },
            Some(EngineError::Request(error)) => crate::Error::Http(error),
            _ => crate::Error::Provider(self.message),
        }
    }
}

impl WebSearch {
    pub fn built_in() -> Self {
        Self::with_engines(catalog::engines())
    }

    pub fn managed(store: Store) -> Self {
        Self {
            client: SearchClient::Managed(store),
            engines: catalog::engines(),
        }
    }

    pub fn with_engines<I, E>(engines: I) -> Self
    where
        I: IntoIterator<Item = E>,
        E: Into<SearchEngine>,
    {
        Self {
            client: SearchClient::Direct(reqwest::Client::new()),
            engines: engines.into_iter().map(Into::into).collect(),
        }
    }

    pub async fn search(&self, query: &str) -> Result<Vec<SearchHit>, SearchError> {
        let query = query.trim();
        if query.is_empty() {
            return Err(SearchError {
                message: "query is empty".into(),
                cause: None,
            });
        }
        let client = match &self.client {
            SearchClient::Managed(store) => {
                crate::network::client(store)
                    .await
                    .map_err(|error| SearchError {
                        message: format!("HTTP client failed: {error}"),
                        cause: None,
                    })?
            }
            SearchClient::Direct(client) => client.clone(),
        };
        let responses = join_all(
            self.engines
                .iter()
                .map(|engine| engine.search(&client, query)),
        )
        .await;
        let mut merged = HashMap::<String, SearchHit>::new();
        let mut failures = Vec::new();
        let mut succeeded = false;
        let mut cause = None;
        for (engine, response) in self.engines.iter().zip(responses) {
            match response {
                Ok(results) => {
                    succeeded = true;
                    tracing::debug!(
                        engine = engine.id(),
                        results = results.len(),
                        "search engine completed"
                    );
                    merge(&mut merged, engine.id(), results);
                }
                Err(error) => {
                    tracing::warn!(engine = engine.id(), %error, "search engine failed");
                    failures.push(format!("{}: {error}", engine.id()));
                    // join_all preserves configured engine order, not completion order.
                    // Keep the first failure as the deterministic RPC classification.
                    if cause.is_none() {
                        cause = Some(error);
                    }
                }
            }
        }
        if merged.is_empty() && !succeeded {
            return Err(SearchError {
                message: format!("no results from engines: {}", failures.join(", ")),
                cause,
            });
        }
        let mut results = merged.into_values().collect::<Vec<_>>();
        results.sort_by(|left, right| {
            right
                .score
                .partial_cmp(&left.score)
                .unwrap_or(Ordering::Equal)
                .then_with(|| left.url.cmp(&right.url))
        });
        results.truncate(MAX_RESULTS);
        Ok(results)
    }

    /// Fetches each result independently while preserving the complete page
    /// for the caller's workspace-spill decision. Failed pages keep snippets.
    pub async fn search_with_pages(
        &self,
        query: &str,
        fetch: &WebFetch,
    ) -> Result<Vec<SearchHit>, SearchError> {
        let hits = self.search(query).await?;
        Ok(join_all(hits.into_iter().map(|mut hit| async {
            if !hit.url.is_empty() {
                match fetch.fetch(&hit.url).await {
                    Ok(page) => hit.chunk = page.markdown,
                    Err(error) => {
                        tracing::debug!(url = %hit.url, %error, "full-page search fetch failed")
                    }
                }
            }
            hit
        }))
        .await)
    }
}

impl Default for WebSearch {
    fn default() -> Self {
        Self::built_in()
    }
}

fn merge(merged: &mut HashMap<String, SearchHit>, engine: &'static str, results: Vec<SearchHit>) {
    for (rank, mut result) in results.into_iter().enumerate() {
        let score = 1.0 / (RRF_K + rank as f64 + 1.0);
        match merged.get_mut(&result.url) {
            Some(existing) => {
                // Reciprocal Rank Fusion sums one term per ranked list. One
                // engine listing a URL more than once is still one list, so
                // only its best rank counts; a later repeat contributes
                // nothing but its snippet.
                if !existing.engines.contains(&engine) {
                    existing.score += score;
                    existing.engines.push(engine);
                }
                if result.chunk.len() > existing.chunk.len() {
                    existing.chunk = result.chunk;
                }
            }
            None => {
                result.score = score;
                merged.insert(result.url.clone(), result);
            }
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/search/federation.rs"]
mod tests;
