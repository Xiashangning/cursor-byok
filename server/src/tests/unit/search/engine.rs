use super::*;

#[test]
fn html_selectors_extract_results_and_reject_invalid_selectors() {
    let engine = HtmlEngine::new(
        "fixture",
        String::new(),
        ".result",
        ".title",
        "a",
        ".snippet",
    );
    let response_url = Url::parse("https://search.example/results").unwrap();
    let hits = engine.parse("<div class='result'><a class='title' href='/article?utm_source=fixture&amp;id=7#part'> A <b>title</b> </a><p class='snippet'> A complete <em>snippet</em> </p></div>", &response_url).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].title, "A title");
    assert_eq!(hits[0].chunk, "A complete snippet");
    assert_eq!(hits[0].url, "https://search.example/article?id=7");
    let invalid = HtmlEngine::new("bad", String::new(), "[", "a", "a", "p");
    assert!(invalid
        .parse("<p>body</p>", &response_url)
        .unwrap_err()
        .contains("invalid selector"));
}

#[test]
fn json_item_mapping_keeps_text_and_meaningful_query_parameters() {
    let engine = JsonEngine::new(
        "fixture",
        String::new(),
        "/items",
        "/title",
        "/url",
        "/snippet",
        None,
    );
    let item = serde_json::json!({"title": "<b>Known title</b>", "url": "https://example.com/page?id=7&utm_source=search#fragment", "snippet": "Full <i>snippet</i>"});
    let hit = engine.parse_item(&item).unwrap();
    assert_eq!(hit.title, "Known title");
    assert_eq!(hit.url, "https://example.com/page?id=7");
    assert_eq!(hit.chunk, "Full snippet");
    assert!(engine
        .parse_item(&serde_json::json!({"title": "Missing URL"}))
        .is_none());
}

#[test]
fn search_provider_redirect_links_resolve_to_the_original_url() {
    for (value, expected) in [
        ("https://duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2Fpage%3Fid%3D7%26utm_source%3Dfixture", "https://example.com/page?id=7"),
        ("https://www.google.com/url?q=https%3A%2F%2Fexample.com%2Fpage", "https://example.com/page"),
        ("https://www.bing.com/ck/a?u=a1aHR0cHM6Ly9leGFtcGxlLmNvbS9wYWdl", "https://example.com/page"),
    ] {
        assert_eq!(canonical_url(value).as_deref(), Some(expected), "{value}");
    }
    assert_eq!(canonical_url("javascript:alert(1)"), None);
    assert_eq!(canonical_url("file:///private/token"), None);
}
