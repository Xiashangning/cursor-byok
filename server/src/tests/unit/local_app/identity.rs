use axum::http::{header, HeaderMap, HeaderValue};

use super::*;

fn headers(authorization: Option<&str>) -> HeaderMap {
    let mut headers = HeaderMap::new();
    if let Some(authorization) = authorization {
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(authorization).unwrap(),
        );
    }
    headers
}

#[test]
fn missing_malformed_or_empty_authorization_defaults_to_local_mock() {
    for authorization in [
        None,
        Some(""),
        Some("Bearer"),
        Some("Bearer "),
        Some("Bearer    "),
        Some("Basic dXNlcjpwYXNz"),
    ] {
        assert_eq!(
            cursor_identity(&headers(authorization)),
            CursorIdentity::LocalMock,
            "authorization: {authorization:?}"
        );
    }
}

#[test]
fn only_the_injected_token_is_local_mock() {
    let authorization = local_cursor_authorization();
    assert_eq!(
        cursor_identity(&headers(Some(&authorization))),
        CursorIdentity::LocalMock
    );
}

#[test]
fn an_explicit_real_bearer_token_selects_official_identity() {
    assert_eq!(
        cursor_identity(&headers(Some("Bearer real-account-token"))),
        CursorIdentity::Official
    );
}
