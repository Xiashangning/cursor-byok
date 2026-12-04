use super::*;

#[test]
fn cursor_host_matching_is_case_insensitive_and_rejects_lookalikes() {
    for host in ["api2.cursor.sh", "API3.CURSOR.SH.", "repo42.cursor.sh"] {
        assert!(is_cursor_host(host), "{host}");
    }
    for host in [
        "example.com",
        "cursor.sh.evil.com",
        "api2.cursor.sh.evil.com",
    ] {
        assert!(!is_cursor_host(host), "{host}");
    }
}

#[test]
fn preserved_destination_round_trips_through_the_forwarding_contract() {
    let original: Uri = "https://api3.cursor.sh/aiserver.v1.AiService/Run?conversation=abc"
        .parse()
        .unwrap();
    let mut headers = HeaderMap::new();
    preserve_upstream_url(&mut headers, &original);
    assert_eq!(headers[UPSTREAM_URL_HEADER], original.to_string());
    assert_eq!(
        upstream_url(&headers, CURSOR_UPSTREAM, "/ignored").unwrap(),
        original.to_string()
    );
}

#[test]
fn upstream_destination_defaults_or_fails_closed() {
    assert_eq!(
        upstream_url(&HeaderMap::new(), CURSOR_UPSTREAM, "/run").unwrap(),
        "https://api2.cursor.sh/run"
    );
    for value in [
        "http://api2.cursor.sh/insecure",
        "https://example.com/external",
        "https://api2.cursor.sh.evil.com/lookalike",
        "not a URL",
    ] {
        let mut headers = HeaderMap::new();
        headers.insert(
            UPSTREAM_URL_HEADER,
            value.parse().expect("test value is a valid header"),
        );
        assert!(
            matches!(
                upstream_url(&headers, CURSOR_UPSTREAM, "/run"),
                Err(crate::Error::Protocol(_))
            ),
            "{value}"
        );
    }
}
