use super::*;
use crate::search::{FetchedPage, HtmlEngine};

async fn fixture_server() -> (
    String,
    tokio_util::sync::CancellationToken,
    tokio::task::JoinHandle<()>,
) {
    let router = axum::Router::new()
        .route("/html", axum::routing::get(|| async {
            axum::response::Html("<div class='result'><a href='https://example.com/result?utm_source=fixture'>Independent result</a><p>Complete offline search snippet</p></div>")
        }))
        .route("/failed", axum::routing::get(|| async { axum::http::StatusCode::BAD_GATEWAY }))
        .route("/empty", axum::routing::get(|| async { axum::response::Html("<html><body>No matches</body></html>") }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let cancel = tokio_util::sync::CancellationToken::new();
    let stopped = cancel.clone();
    let task = tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(stopped.cancelled_owned())
            .await
            .unwrap();
    });
    (base, cancel, task)
}

fn offline_search<const N: usize>(engines: [HtmlEngine; N]) -> WebSearch {
    let mut search = WebSearch::with_engines(engines);
    search.client = SearchClient::Direct(reqwest::Client::builder().no_proxy().build().unwrap());
    search
}

#[tokio::test]
async fn partial_engine_failure_preserves_successful_results() {
    let (base, cancel, server) = fixture_server().await;
    let search = offline_search([
        HtmlEngine::new(
            "offline",
            format!("{base}/html?q={{query}}"),
            ".result",
            "a",
            "a",
            "p",
        ),
        HtmlEngine::new(
            "failed",
            format!("{base}/failed?q={{query}}"),
            ".result",
            "a",
            "a",
            "p",
        ),
    ]);
    let result = search.search("offline input").await;
    cancel.cancel();
    server.await.unwrap();
    let hits = result.unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].title, "Independent result");
    assert_eq!(hits[0].url, "https://example.com/result");
    assert_eq!(hits[0].chunk, "Complete offline search snippet");
    assert_eq!(hits[0].engines, vec!["offline"]);
}

#[tokio::test]
async fn an_empty_engine_success_is_not_a_failed_search() {
    let (base, cancel, server) = fixture_server().await;
    let search = offline_search([
        HtmlEngine::new(
            "empty",
            format!("{base}/empty?q={{query}}"),
            ".result",
            "a",
            "a",
            "p",
        ),
        HtmlEngine::new(
            "failed",
            format!("{base}/failed?q={{query}}"),
            ".result",
            "a",
            "a",
            "p",
        ),
    ]);
    let result = search.search("offline input").await;
    cancel.cancel();
    server.await.unwrap();
    assert_eq!(result.unwrap(), Vec::new());
}

#[tokio::test]
async fn all_failed_engines_keep_one_unprefixed_error_with_per_engine_details() {
    let (base, cancel, server) = fixture_server().await;
    let search = offline_search([
        HtmlEngine::new(
            "failed-a",
            format!("{base}/failed?q={{query}}"),
            ".result",
            "a",
            "a",
            "p",
        ),
        HtmlEngine::new(
            "failed-b",
            format!("{base}/failed?q={{query}}"),
            ".result",
            "a",
            "a",
            "p",
        ),
    ]);
    let result = search.search("offline input").await;
    cancel.cancel();
    server.await.unwrap();
    assert_eq!(
        result.unwrap_err().to_string(),
        "no results from engines: failed-a: HTTP 502 Bad Gateway, failed-b: HTTP 502 Bad Gateway"
    );
}

#[tokio::test]
async fn empty_query_is_rejected_before_any_engine_request() {
    let search = WebSearch::with_engines([HtmlEngine::new(
        "unreachable",
        "http://127.0.0.1:9/?q={query}".into(),
        ".result",
        "a",
        "a",
        "p",
    )]);
    assert_eq!(
        search.search(" \n ").await.unwrap_err().to_string(),
        "query is empty"
    );
}

#[tokio::test]
async fn full_pages_replace_snippets_and_fetch_failures_keep_them() {
    let (base, cancel, server) = fixture_server().await;
    let search = offline_search([HtmlEngine::new(
        "offline",
        format!("{base}/html?q={{query}}"),
        ".result",
        "a",
        "a",
        "p",
    )]);
    let url = "https://example.com/result";
    let full_page = "🦀".repeat(20_000);
    let page = FetchedPage {
        url: format!("{url}/final"),
        markdown: full_page.clone(),
        output_location: None,
    };
    let fetch = WebFetch::mocked(std::collections::HashMap::from([(
        url.to_string(),
        Ok(page),
    )]));
    let hits = search
        .search_with_pages("offline input", &fetch)
        .await
        .unwrap();
    assert_eq!(hits[0].chunk, full_page);

    let fetch = WebFetch::mocked(std::collections::HashMap::from([(
        url.to_string(),
        Err("mock fetch failed".to_string()),
    )]));
    let hits = search
        .search_with_pages("offline input", &fetch)
        .await
        .unwrap();
    assert_eq!(hits[0].chunk, "Complete offline search snippet");
    cancel.cancel();
    server.await.unwrap();
}

fn hit(url: &str, engine: &'static str, chunk: &str) -> SearchHit {
    SearchHit::new("title", url, chunk, vec![engine])
}

fn rrf(rank: usize) -> f64 {
    1.0 / (RRF_K + rank as f64 + 1.0)
}

#[test]
fn an_engine_that_lists_one_url_twice_contributes_a_single_rrf_term() {
    let mut merged = HashMap::new();
    merge(
        &mut merged,
        "duckduckgo",
        vec![
            hit("https://example.com/p", "duckduckgo", "short"),
            hit("https://example.com/p", "duckduckgo", "longer snippet"),
        ],
    );

    let entry = &merged["https://example.com/p"];
    assert_eq!(entry.engines, vec!["duckduckgo"]);
    assert_eq!(entry.score, rrf(0));
    assert_eq!(entry.chunk, "longer snippet");
}

#[test]
fn two_engines_that_agree_on_a_url_still_sum_both_ranks() {
    let mut merged = HashMap::new();
    merge(
        &mut merged,
        "google",
        vec![hit("https://example.com/p", "google", "a")],
    );
    merge(
        &mut merged,
        "bing",
        vec![
            hit("https://example.com/other", "bing", "b"),
            hit("https://example.com/p", "bing", "c"),
        ],
    );

    let entry = &merged["https://example.com/p"];
    assert_eq!(entry.engines, vec!["google", "bing"]);
    assert_eq!(entry.score, rrf(0) + rrf(1));
}

#[test]
fn agreement_between_engines_outranks_one_engine_repeating_itself() {
    let mut merged = HashMap::new();
    merge(
        &mut merged,
        "duckduckgo",
        vec![
            hit("https://example.com/repeated", "duckduckgo", "a"),
            hit("https://example.com/repeated", "duckduckgo", "b"),
            hit("https://example.com/agreed", "duckduckgo", "c"),
        ],
    );
    merge(
        &mut merged,
        "brave",
        vec![hit("https://example.com/agreed", "brave", "d")],
    );

    assert!(
        merged["https://example.com/agreed"].score > merged["https://example.com/repeated"].score
    );
}
