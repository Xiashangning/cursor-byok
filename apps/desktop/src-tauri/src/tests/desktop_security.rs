use super::{
    oauth_host_allowed, parse_authorization_action, validate_external_url, AuthorizationAction,
    OpenAuthorizationRequest,
};

#[test]
fn only_closing_an_authorization_window_can_omit_its_url() {
    let request = |fields| serde_json::from_value::<OpenAuthorizationRequest>(fields).unwrap();
    let close = request(serde_json::json!({"action": "close", "authorizationHosts": []}));
    assert!(matches!(
        parse_authorization_action(&close),
        Ok(AuthorizationAction::Close)
    ));
    for action in [None, Some("open"), Some("navigate")] {
        for url in [None, Some("not a URL")] {
            let mut fields = serde_json::json!({"authorizationHosts": []});
            if let Some(action) = action {
                fields["action"] = action.into();
            }
            if let Some(url) = url {
                fields["url"] = url.into();
            }
            assert!(
                parse_authorization_action(&request(fields)).is_err(),
                "{action:?}, {url:?}"
            );
        }
    }
}

fn url(value: &str) -> url::Url {
    url::Url::parse(value).unwrap()
}

#[test]
fn allowed_https_hosts_match_exactly_and_by_subdomain() {
    let hosts = vec!["Example.COM. ".to_owned()];
    assert!(oauth_host_allowed(
        &url("https://example.com/login"),
        &hosts
    ));
    assert!(oauth_host_allowed(
        &url("https://auth.example.com/callback"),
        &hosts
    ));
    assert!(oauth_host_allowed(&url("https://EXAMPLE.com"), &hosts));
}

#[test]
fn host_allowlist_rejects_lookalikes_and_blank_entries() {
    let hosts = vec!["example.com".to_owned(), " ".to_owned()];
    assert!(!oauth_host_allowed(
        &url("https://example.com.evil.test/"),
        &hosts
    ));
    assert!(!oauth_host_allowed(&url("https://notexample.com/"), &hosts));
    assert!(!oauth_host_allowed(
        &url("https://example.com/"),
        &[" ".into()]
    ));
}

#[test]
fn only_loopback_http_callbacks_bypass_the_https_allowlist() {
    assert!(oauth_host_allowed(
        &url("http://127.0.0.1:1455/callback"),
        &[]
    ));
    assert!(!oauth_host_allowed(
        &url("http://example.com/callback"),
        &["example.com".to_owned()]
    ));
    assert!(!oauth_host_allowed(
        &url("http://localhost/callback"),
        &["example.com".to_owned()]
    ));
}

#[test]
fn https_urls_with_userinfo_or_passwords_are_rejected() {
    let hosts = vec!["example.com".to_owned()];
    assert!(!oauth_host_allowed(
        &url("https://user@example.com/"),
        &hosts
    ));
    assert!(!oauth_host_allowed(
        &url("https://user:secret@example.com/"),
        &hosts
    ));
}

#[test]
fn external_urls_must_be_absolute_http_or_https() {
    for accepted in ["http://example.com/a", "https://example.com/a?b=c"] {
        assert!(validate_external_url(accepted).is_ok(), "{accepted}");
    }
    for rejected in [
        "not a URL",
        "//example.com/a",
        "javascript:alert(1)",
        "file:///etc/passwd",
        "mailto:user@example.com",
        "https://",
    ] {
        assert!(
            validate_external_url(rejected).is_err(),
            "{rejected} was accepted"
        );
    }
}
