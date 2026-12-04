use axum::body::to_bytes;

use super::*;

async fn store() -> crate::store::Store {
    crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap()
}

fn request(path: &str, authorization: Option<&str>) -> Request<Body> {
    let mut builder = Request::post(path);
    if let Some(authorization) = authorization {
        builder = builder.header(header::AUTHORIZATION, authorization);
    }
    builder.body(Body::empty()).unwrap()
}

#[tokio::test]
async fn team_repositories_are_local_only_for_the_builtin_byok_identity() {
    let proxy = CursorProxy::cursor(crate::network::NetworkClients::new(store().await));
    let path = "/aiserver.v1.DashboardService/GetTeamReposOrEmptyIfNotInTeam";
    let request = |authorization: &str| {
        let mut request = request(path, Some(authorization));
        request.headers_mut().insert(
            crate::cursor::destination::UPSTREAM_URL_HEADER,
            HeaderValue::from_static("http://127.0.0.1/invalid"),
        );
        request
    };
    let response = team_configuration(
        Extension(proxy.clone()),
        request(&crate::local_app::local_cursor_authorization()),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap()
        .is_empty());
    let error = team_configuration(
        Extension(proxy.clone()),
        request("Bearer real-account-placeholder"),
    )
    .await
    .unwrap_err();
    assert!(error
        .to_string()
        .contains("upstream URL must target a Cursor HTTPS host"));
}

#[tokio::test]
async fn team_admin_settings_are_empty_for_both_identities() {
    for path in [
        "/aiserver.v1.DashboardService/GetTeamAdminSettings",
        "/aiserver.v1.DashboardService/GetTeamAdminSettingsOrEmptyIfNotInTeam",
    ] {
        for authorization in [None, Some("Bearer official-account-token")] {
            let response = team_admin_settings(request(path, authorization))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert!(to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap()
                .is_empty());
        }
    }
}

#[tokio::test]
async fn privacy_is_no_storage_for_both_identities() {
    for authorization in [None, Some("Bearer official-account-token")] {
        let response = user_privacy_mode(request(
            "/aiserver.v1.DashboardService/GetUserPrivacyMode",
            authorization,
        ))
        .await
        .unwrap();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert_eq!(
            GetUserPrivacyModeResponse::decode(body)
                .unwrap()
                .privacy_mode,
            1
        );
    }
}

#[tokio::test]
async fn local_terminal_and_server_time_responses_have_real_values() {
    let proxy = CursorProxy::cursor(crate::network::NetworkClients::new(store().await));
    let response = is_terminal_finished_v2(
        Extension(proxy.clone()),
        request("/aiserver.v1.AiService/IsTerminalFinishedV2", None),
    )
    .await
    .unwrap();
    let terminal = IsTerminalFinishedResponseV2::decode(
        to_bytes(response.into_body(), usize::MAX).await.unwrap(),
    )
    .unwrap();
    assert!(!terminal.is_finished);
    assert_eq!(terminal.ended_reason, None);
    assert_eq!(terminal.exit_code, None);
    assert!(!terminal.is_hanging);

    let before = unix_seconds();
    let response = server_time(
        Extension(proxy),
        request("/aiserver.v1.AiService/ServerTime", None),
    )
    .await
    .unwrap();
    let after = unix_seconds();
    let time =
        ServerTimeResponse::decode(to_bytes(response.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert!(time.receive_timestamp >= before && time.receive_timestamp <= after);
    assert!(time.transmit_timestamp >= time.receive_timestamp);
    assert!(time.transmit_timestamp <= after);
}

#[tokio::test]
async fn unsupported_endpoints_are_explicit_and_empty_unary_is_unframed() {
    let response = unsupported(request(
        "/aiserver.v1.DashboardService/ShareConversation",
        Some("Bearer official-account-token"),
    ))
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/plain; charset=utf-8"
    );

    let response = local_empty(request(
        "/aiserver.v1.AiService/ReportClientNumericMetrics",
        Some("Bearer official-account-token"),
    ))
    .await
    .unwrap();
    assert_eq!(response.headers()[header::CONTENT_LENGTH], "0");
    assert!(to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap()
        .is_empty());
}
