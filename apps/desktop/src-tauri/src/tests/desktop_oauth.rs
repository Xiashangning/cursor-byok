use super::{parse_authorization_action, AuthorizationAction, OpenAuthorizationRequest};

fn request(url: &str, action: Option<&str>) -> OpenAuthorizationRequest {
    OpenAuthorizationRequest {
        url: url.into(),
        authorization_hosts: vec!["example.com".into()],
        action: action.map(str::to_owned),
    }
}

#[test]
fn close_action_does_not_require_a_url() {
    // The desktop close request omits `url`; serde's default is part of the
    // contract exercised here, not just a hand-built empty string.
    let request: OpenAuthorizationRequest = serde_json::from_value(serde_json::json!({
        "action": "close",
        "authorizationHosts": ["example.com"],
    }))
    .unwrap();
    assert_eq!(request.url, "");
    assert!(matches!(
        parse_authorization_action(&request),
        Ok(AuthorizationAction::Close)
    ));
}

#[test]
fn open_and_navigate_actions_still_reject_invalid_urls() {
    for action in [Some("open"), Some("navigate"), None] {
        let result = parse_authorization_action(&request("not a URL", action));
        let Err(error) = result else {
            panic!("invalid URL unexpectedly accepted for {action:?}");
        };
        assert!(error.starts_with("invalid URL: "), "{error}");
    }
}
