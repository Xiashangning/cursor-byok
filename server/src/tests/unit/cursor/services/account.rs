use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

use axum::body::to_bytes;

use super::*;

async fn fake_upstream(
    status: axum::http::StatusCode,
    body: Vec<u8>,
    calls: Arc<AtomicUsize>,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = axum::Router::new().fallback(move || {
        let calls = calls.clone();
        let body = body.clone();
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            (status, body)
        }
    });
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{address}"), server)
}

fn account_request(path: &str, authorization: Option<&str>) -> Request<Body> {
    let mut builder = Request::post(path);
    if let Some(authorization) = authorization {
        builder = builder.header(header::AUTHORIZATION, authorization);
    }
    builder.body(Body::empty()).unwrap()
}

#[derive(Clone, PartialEq, Message)]
struct TeamsWire {
    #[prost(message, repeated, tag = "1")]
    teams: Vec<TeamWire>,
}

#[derive(Clone, PartialEq, Message)]
struct TeamWire {}

#[tokio::test]
async fn real_identity_is_forwarded_and_everything_else_is_local_mock() {
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let observed = calls.clone();
    let app = axum::Router::new().fallback(move |request: Request<Body>| {
        let observed = observed.clone();
        async move {
            assert_eq!(
                request.headers()[header::AUTHORIZATION],
                "Bearer fixture-official-token"
            );
            observed.fetch_add(1, Ordering::SeqCst);
            "official-identity"
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    let proxy = proxy::CursorProxy::for_test(
        crate::network::NetworkClients::new(store),
        format!("http://{addr}"),
    );
    for authorization in [
        None,
        Some("Bearer ".to_owned()),
        Some(local_app::local_cursor_authorization()),
    ] {
        let mut request = Request::post("/aiserver.v1.AuthService/GetUserMeta");
        if let Some(authorization) = authorization {
            request = request.header(header::AUTHORIZATION, authorization);
        }
        let response = get_user_meta(
            Extension(proxy.clone()),
            request.body(Body::empty()).unwrap(),
        )
        .await
        .unwrap();
        let body = to_bytes(response.into_body(), 4096).await.unwrap();
        let response = GetUserMetaResponse::decode(body).unwrap();
        assert_eq!(response.email, LOCAL_EMAIL);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }
    let request = Request::post("/aiserver.v1.AuthService/GetUserMeta")
        .header(header::AUTHORIZATION, "Bearer fixture-official-token")
        .body(Body::empty())
        .unwrap();
    let response = get_user_meta(Extension(proxy), request).await.unwrap();
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    assert_eq!(&body[..], b"official-identity");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    server.abort();
}

#[tokio::test]
async fn every_identity_gets_the_local_ultra_usage_mock() {
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    // Port 1 refuses connections: a forwarded usage/limit call would fail here.
    let proxy = proxy::CursorProxy::for_test(
        crate::network::NetworkClients::new(store),
        "http://127.0.0.1:1".into(),
    );
    for authorization in [
        None,
        Some("Bearer ".to_owned()),
        Some(local_app::local_cursor_authorization()),
        Some("Bearer official-form-token".to_owned()),
    ] {
        let response = current_period_usage(account_request(
            "/aiserver.v1.DashboardService/GetCurrentPeriodUsage",
            authorization.as_deref(),
        ))
        .await
        .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let usage = GetCurrentPeriodUsageResponse::decode(
            to_bytes(response.into_body(), 4096).await.unwrap(),
        )
        .unwrap();
        let plan = usage.plan_usage.expect("local Ultra plan usage");
        assert_eq!(plan.included_spend, 0);
        assert_eq!(plan.total_spend, 0);
        assert_eq!(plan.remaining, 40_000);
        assert_eq!(plan.limit, 40_000);
        assert_eq!(usage.display_threshold, Some(0));
        assert!(usage.display_message.contains("Ultra"));
        assert_eq!(usage.billing_cycle_start, 0);
        assert_eq!(usage.billing_cycle_end, 0);
        assert!(usage.spend_limit_usage.is_none());

        let response = usage_limit_status(account_request(
            "/aiserver.v1.DashboardService/GetUsageLimitStatusAndActiveGrants",
            authorization.as_deref(),
        ))
        .await
        .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let limit = GetUsageLimitStatusAndActiveGrantsResponse::decode(
            to_bytes(response.into_body(), 4096).await.unwrap(),
        )
        .unwrap()
        .usage_limit_policy_status
        .expect("local Ultra limit policy");
        assert!(!limit.is_in_slow_pool);
        assert!(limit.allowed_model_ids.is_empty());
    }
    drop(proxy);
}

#[tokio::test]
async fn local_mock_profile_reports_the_ultra_account() {
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    let proxy = proxy::CursorProxy::for_test(
        crate::network::NetworkClients::new(store),
        "http://127.0.0.1:1".into(),
    );
    let request = Request::get("/auth/stripe_profile")
        .header(
            header::AUTHORIZATION,
            local_app::local_cursor_authorization(),
        )
        .body(Body::empty())
        .unwrap();
    let response = stripe_profile(Extension(proxy), request).await.unwrap();
    let profile: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(profile["membershipType"], "ultra");
    assert_eq!(profile["individualMembershipType"], "ultra");
    assert_eq!(profile["subscriptionStatus"], "active");
    assert_eq!(profile["lastPaymentFailed"], false);
    assert_eq!(profile["isTeamMember"], false);
}

/// A real profile keeps every unrelated official field; the account identity
/// keys become an individual Ultra account (`membershipType`,
/// `individualMembershipType`, `subscriptionStatus`, `isTeamMember`).
#[tokio::test]
async fn official_profile_forces_an_individual_ultra_account_and_keeps_other_fields() {
    let official = serde_json::json!({
        "membershipType": "free",
        "individualMembershipType": "free",
        "subscriptionStatus": "trialing",
        "lastPaymentFailed": true,
        "paymentRecoveryAction": "update_payment_method",
        "pendingCancellationDate": "2026-12-01",
        "daysRemainingOnTrial": 7,
        "paymentId": "official-payment",
        "isTeamMember": true,
        "futureOfficialField": {"nested": [1, 2, 3]},
    });
    let calls = Arc::new(AtomicUsize::new(0));
    let (address, server) = fake_upstream(
        axum::http::StatusCode::OK,
        serde_json::to_vec(&official).unwrap(),
        calls.clone(),
    )
    .await;
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    let proxy = proxy::CursorProxy::for_test(crate::network::NetworkClients::new(store), address);
    let response = stripe_profile(
        Extension(proxy),
        account_request(
            "/auth/full_stripe_profile",
            Some("Bearer official-account-token"),
        ),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let profile: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();

    let mut expected = official.clone();
    expected["membershipType"] = serde_json::json!("ultra");
    expected["individualMembershipType"] = serde_json::json!("ultra");
    expected["subscriptionStatus"] = serde_json::json!("active");
    expected["isTeamMember"] = serde_json::json!(false);
    assert_eq!(profile, expected);
    assert_eq!(profile["paymentId"], "official-payment");
    assert_eq!(
        profile["futureOfficialField"]["nested"],
        serde_json::json!([1, 2, 3])
    );
    assert!(profile.get("localSimulation").is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    server.abort();
}

/// Every official failure becomes the synthetic Ultra profile: the client's
/// membership refresh must not fall back to Free when Cursor is unreachable or
/// rejects the token.
#[tokio::test]
async fn official_profile_upstream_failure_synthesizes_the_ultra_profile() {
    for status in [
        axum::http::StatusCode::UNAUTHORIZED,
        axum::http::StatusCode::FORBIDDEN,
        axum::http::StatusCode::TOO_MANY_REQUESTS,
        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
        axum::http::StatusCode::SERVICE_UNAVAILABLE,
    ] {
        for body in [
            br#"{"subscriptionStatus":"active"}"#.to_vec(),
            b"<html>not json</html>".to_vec(),
        ] {
            let calls = Arc::new(AtomicUsize::new(0));
            let (address, server) = fake_upstream(status, body.clone(), calls.clone()).await;
            let store = crate::store::Store::connect("sqlite::memory:")
                .await
                .unwrap();
            let proxy =
                proxy::CursorProxy::for_test(crate::network::NetworkClients::new(store), address);
            let response = stripe_profile(
                Extension(proxy),
                account_request(
                    "/auth/stripe_profile",
                    Some("Bearer official-account-token"),
                ),
            )
            .await
            .unwrap();
            assert_eq!(
                response.status(),
                axum::http::StatusCode::OK,
                "status {status} must become a synthetic Ultra profile"
            );
            let profile: serde_json::Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap())
                    .unwrap();
            assert_eq!(profile["membershipType"], "ultra");
            assert_eq!(profile["subscriptionStatus"], "active");
            assert!(profile.get("localSimulation").is_none());
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            server.abort();
        }
    }
}

/// A connection failure has no HTTP status at all; it takes the same path.
#[tokio::test]
async fn official_profile_transport_failure_synthesizes_the_ultra_profile() {
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    // Port 1 on loopback refuses connections: no listener is created.
    let proxy = proxy::CursorProxy::for_test(
        crate::network::NetworkClients::new(store),
        "http://127.0.0.1:1".into(),
    );
    let response = stripe_profile(
        Extension(proxy),
        account_request(
            "/auth/stripe_profile",
            Some("Bearer official-account-token"),
        ),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let profile: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(profile["membershipType"], "ultra");
    assert_eq!(profile["subscriptionStatus"], "active");
}

/// A 200 body that is not a JSON object carries no profile the client can read,
/// so it is treated as a failure and replaced with the synthetic Ultra profile.
#[tokio::test]
async fn official_profile_unreadable_body_synthesizes_the_ultra_profile() {
    for body in [
        br#""legacy-payment-id""#.to_vec(),
        b"[1,2,3]".to_vec(),
        b"not json at all".to_vec(),
        Vec::new(),
    ] {
        let calls = Arc::new(AtomicUsize::new(0));
        let (address, server) =
            fake_upstream(axum::http::StatusCode::OK, body.clone(), calls.clone()).await;
        let store = crate::store::Store::connect("sqlite::memory:")
            .await
            .unwrap();
        let proxy =
            proxy::CursorProxy::for_test(crate::network::NetworkClients::new(store), address);
        let response = stripe_profile(
            Extension(proxy),
            account_request(
                "/auth/full_stripe_profile",
                Some("Bearer official-account-token"),
            ),
        )
        .await
        .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let profile: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(profile["membershipType"], "ultra");
        assert_eq!(profile["subscriptionStatus"], "active");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        server.abort();
    }
}

/// A failed stripe profile still binds this Official-form token to the local
/// Ultra usage simulation: a client that was told "Ultra" must not then read an
/// official Free/Pro quota. Recording the simulation is not authentication; it
/// only selects which usage response this server returns.
#[tokio::test]
async fn profile_failure_still_reports_ultra_usage_without_forwarding() {
    for status in [
        axum::http::StatusCode::UNAUTHORIZED,
        axum::http::StatusCode::FORBIDDEN,
        axum::http::StatusCode::SERVICE_UNAVAILABLE,
    ] {
        let calls = Arc::new(AtomicUsize::new(0));
        let (address, server) = fake_upstream(
            status,
            b"<html>cursor upstream failure</html>".to_vec(),
            calls.clone(),
        )
        .await;
        let store = crate::store::Store::connect("sqlite::memory:")
            .await
            .unwrap();
        let proxy =
            proxy::CursorProxy::for_test(crate::network::NetworkClients::new(store), address);
        let authorization = "Bearer official-unverified-token";

        let response = stripe_profile(
            Extension(proxy.clone()),
            account_request("/auth/stripe_profile", Some(authorization)),
        )
        .await
        .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let profile: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(profile["membershipType"], "ultra");
        assert_eq!(profile["subscriptionStatus"], "active");
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let response = current_period_usage(account_request(
            "/aiserver.v1.DashboardService/GetCurrentPeriodUsage",
            Some(authorization),
        ))
        .await
        .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let usage = GetCurrentPeriodUsageResponse::decode(
            to_bytes(response.into_body(), 4096).await.unwrap(),
        )
        .unwrap();
        assert_eq!(
            usage.plan_usage.expect("local Ultra plan usage").limit,
            40_000
        );

        let response = usage_limit_status(account_request(
            "/aiserver.v1.DashboardService/GetUsageLimitStatusAndActiveGrants",
            Some(authorization),
        ))
        .await
        .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "usage and limit never reach Cursor"
        );
        server.abort();
    }
}

/// The same binding applies when the profile request never reaches an upstream.
#[tokio::test]
async fn profile_transport_failure_still_reports_local_ultra_usage() {
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    // Port 1 on loopback refuses connections: no listener is created.
    let proxy = proxy::CursorProxy::for_test(
        crate::network::NetworkClients::new(store),
        "http://127.0.0.1:1".into(),
    );
    let authorization = "Bearer official-unreachable-token";
    let response = stripe_profile(
        Extension(proxy),
        account_request("/auth/full_stripe_profile", Some(authorization)),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let profile: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(profile["membershipType"], "ultra");
    assert_eq!(profile["subscriptionStatus"], "active");

    let response = current_period_usage(account_request(
        "/aiserver.v1.DashboardService/GetCurrentPeriodUsage",
        Some(authorization),
    ))
    .await
    .unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let usage =
        GetCurrentPeriodUsageResponse::decode(to_bytes(response.into_body(), 4096).await.unwrap())
            .unwrap();
    assert_eq!(
        usage.plan_usage.expect("local Ultra plan usage").limit,
        40_000
    );

    let response = usage_limit_status(account_request(
        "/aiserver.v1.DashboardService/GetUsageLimitStatusAndActiveGrants",
        Some(authorization),
    ))
    .await
    .unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::OK);
}

/// The simulation changes only the usage/limit presentation. Other forwarded
/// account services still take the official path; team membership is the
/// separate local-only product policy.
#[tokio::test]
async fn ultra_usage_presentation_preserves_forwarding_and_local_team_policy() {
    let calls = Arc::new(AtomicUsize::new(0));
    let (address, server) = fake_upstream(
        axum::http::StatusCode::FORBIDDEN,
        b"official-denied".to_vec(),
        calls.clone(),
    )
    .await;
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    let proxy = proxy::CursorProxy::for_test(crate::network::NetworkClients::new(store), address);
    let authorization = "Bearer official-unverified-token";
    stripe_profile(
        Extension(proxy.clone()),
        account_request("/auth/stripe_profile", Some(authorization)),
    )
    .await
    .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let response = get_email(
        Extension(proxy),
        account_request("/aiserver.v1.AuthService/GetEmail", Some(authorization)),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::FORBIDDEN);
    assert_eq!(
        to_bytes(response.into_body(), 4096).await.unwrap(),
        b"official-denied".as_slice()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    let teams = get_teams(account_request(
        "/aiserver.v1.DashboardService/GetTeams",
        Some(authorization),
    ))
    .await
    .unwrap();
    assert_eq!(teams.status(), axum::http::StatusCode::OK);
    assert!(to_bytes(teams.into_body(), 4096).await.unwrap().is_empty());
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    server.abort();
}

/// Full router chain: a stripe failure still yields the Ultra profile, and the
/// usage/limit routes answer locally, so Cursor is contacted exactly once. This
/// exercises the registered routes and extractors, not a direct handler call.
#[tokio::test]
async fn router_chain_stripe_failure_reports_ultra_without_extra_upstream_calls() {
    use crate::{
        cursor::{services::knowledge::KnowledgeService, transport::TransportRegistry},
        model::ModelInvocation,
        provider::{Provider, ProviderStream},
    };
    use tower::ServiceExt;

    struct NoProvider;
    impl Provider for NoProvider {
        fn stream(
            &self,
            _: ModelInvocation,
            _: tokio_util::sync::CancellationToken,
        ) -> ProviderStream {
            Box::pin(futures_util::stream::empty())
        }
    }

    let calls = Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    let app = axum::Router::new().fallback(move |uri: axum::http::Uri| {
        let observed = observed.clone();
        async move {
            observed.fetch_add(1, Ordering::SeqCst);
            if uri.path().ends_with("GetCurrentPeriodUsage") {
                (axum::http::StatusCode::OK, b"official-usage-body".to_vec())
            } else if uri.path().ends_with("GetUsageLimitStatusAndActiveGrants") {
                (axum::http::StatusCode::OK, b"official-limit-body".to_vec())
            } else {
                (
                    axum::http::StatusCode::SERVICE_UNAVAILABLE,
                    b"<html>cursor is down</html>".to_vec(),
                )
            }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    let registry = TransportRegistry::test_new(store.clone(), Arc::new(NoProvider));
    let proxy = proxy::CursorProxy::for_test(
        crate::network::NetworkClients::new(store),
        format!("http://{address}"),
    );
    let directory = tempfile::tempdir().unwrap();
    let knowledge = KnowledgeService::with_root(directory.path().join("rules")).unwrap();
    let router = crate::api::cursor::router_with_proxy(registry, proxy, knowledge);
    let authorization = "Bearer official-unverified-token";

    let response = router
        .clone()
        .oneshot(
            Request::get("/auth/stripe_profile")
                .header(header::AUTHORIZATION, authorization)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let profile: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(profile["membershipType"], "ultra");
    assert_eq!(profile["subscriptionStatus"], "active");
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let response = router
        .clone()
        .oneshot(
            Request::post("/aiserver.v1.DashboardService/GetCurrentPeriodUsage")
                .header(header::AUTHORIZATION, authorization)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let usage =
        GetCurrentPeriodUsageResponse::decode(to_bytes(response.into_body(), 4096).await.unwrap())
            .unwrap();
    let plan = usage.plan_usage.expect("simulated Ultra plan usage");
    assert_eq!(plan.limit, 40_000);
    assert_eq!(plan.remaining, 40_000);
    assert_eq!(plan.included_spend, 0);

    let response = router
        .clone()
        .oneshot(
            Request::post("/aiserver.v1.DashboardService/GetUsageLimitStatusAndActiveGrants")
                .header(header::AUTHORIZATION, authorization)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let limit = GetUsageLimitStatusAndActiveGrantsResponse::decode(
        to_bytes(response.into_body(), 4096).await.unwrap(),
    )
    .unwrap()
    .usage_limit_policy_status
    .expect("simulated Ultra limit policy");
    assert!(!limit.is_in_slow_pool);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "usage/limit must not reach Cursor after a failed profile"
    );

    // Anonymous and local-token usage on the same router use the same local mock.
    for authorization in [None, Some(local_app::local_cursor_authorization())] {
        let mut request = Request::post("/aiserver.v1.DashboardService/GetCurrentPeriodUsage");
        if let Some(authorization) = authorization {
            request = request.header(header::AUTHORIZATION, authorization);
        }
        let response = router
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let usage = GetCurrentPeriodUsageResponse::decode(
            to_bytes(response.into_body(), 4096).await.unwrap(),
        )
        .unwrap();
        assert_eq!(usage.plan_usage.expect("local plan usage").limit, 40_000);
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    server.abort();
}

#[test]
fn local_ultra_profile_allows_the_cursor_app_origin() {
    let origin = HeaderValue::from_static("vscode-file://vscode-app");
    let response = ultra_profile_response(Some(origin.clone())).unwrap();
    assert_eq!(
        response.headers().get(header::ACCESS_CONTROL_ALLOW_ORIGIN),
        Some(&origin)
    );
    assert_eq!(
        response
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_CREDENTIALS),
        Some(&HeaderValue::from_static("true"))
    );
    assert_eq!(
        response.headers().get(header::VARY),
        Some(&HeaderValue::from_static("Origin"))
    );
    assert_eq!(
        response.headers().get(header::CONTENT_TYPE),
        Some(&HeaderValue::from_static("application/json"))
    );
}

#[tokio::test]
async fn local_profile_handlers_are_labeled_and_never_contact_official() {
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let (address, server) = fake_upstream(
        axum::http::StatusCode::OK,
        b"official-account".to_vec(),
        calls.clone(),
    )
    .await;
    let proxy = proxy::CursorProxy::for_test(crate::network::NetworkClients::new(store), address);
    for authorization in [
        None,
        Some("Bearer ".to_owned()),
        Some(local_app::local_cursor_authorization()),
    ] {
        let authorization = authorization.as_deref();

        let response = get_email(
            Extension(proxy.clone()),
            account_request("/aiserver.v1.AuthService/GetEmail", authorization),
        )
        .await
        .unwrap();
        let email =
            GetEmailResponse::decode(to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(email.email, LOCAL_EMAIL);
        assert_eq!(email.sign_up_type, 3, "Google sign-up type");

        let response = get_me(
            Extension(proxy.clone()),
            account_request("/aiserver.v1.DashboardService/GetMe", authorization),
        )
        .await
        .unwrap();
        let me =
            GetMeResponse::decode(to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(me.auth_id, LOCAL_AUTH_ID);
        assert_eq!(me.user_id, 1);
        assert_eq!(me.email.as_deref(), Some(LOCAL_EMAIL));
        assert_eq!(me.first_name.as_deref(), Some("Cursor"));
        assert_eq!(me.last_name.as_deref(), Some("Local"));
        assert_eq!(me.is_enterprise_user, Some(false));
        assert_eq!(me.email_domain_type.as_deref(), Some("personal"));
        assert_eq!(me.country.as_deref(), Some("US"));
        assert!(chrono::DateTime::parse_from_rfc3339(
            me.created_at.as_deref().expect("created_at")
        )
        .is_ok());

        let response = get_teams(account_request(
            "/aiserver.v1.DashboardService/GetTeams",
            authorization,
        ))
        .await
        .unwrap();
        let body = to_bytes(response.into_body(), 4096).await.unwrap();
        assert_eq!(
            TeamsWire::decode(body).unwrap().teams.len(),
            0,
            "local mock belongs to no team"
        );

        let response = get_user_profile(
            Extension(proxy.clone()),
            account_request(
                "/aiserver.v1.DashboardService/GetUserProfile",
                authorization,
            ),
        )
        .await
        .unwrap();
        let profile =
            GetUserProfileResponse::decode(to_bytes(response.into_body(), 4096).await.unwrap())
                .unwrap();
        assert_eq!(profile.public_visibility_allowed, Some(true));
        assert_eq!(profile.max_visibility.as_deref(), Some("PUBLIC"));
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    server.abort();
}

#[tokio::test]
async fn official_teams_are_local_empty_without_upstream() {
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let (address, server) = fake_upstream(
        axum::http::StatusCode::OK,
        b"official-teams".to_vec(),
        calls.clone(),
    )
    .await;
    let _proxy = proxy::CursorProxy::for_test(crate::network::NetworkClients::new(store), address);
    let response = get_teams(account_request(
        "/aiserver.v1.DashboardService/GetTeams",
        Some("Bearer official-account-token"),
    ))
    .await
    .unwrap();
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    assert!(TeamsWire::decode(body).unwrap().teams.is_empty());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    server.abort();
}

#[tokio::test]
async fn official_profile_handlers_forward_unchanged() {
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let official = b"official-account".to_vec();
    let (address, server) =
        fake_upstream(axum::http::StatusCode::OK, official.clone(), calls.clone()).await;
    let proxy = proxy::CursorProxy::for_test(crate::network::NetworkClients::new(store), address);
    for (index, path) in [
        "/aiserver.v1.AuthService/GetEmail",
        "/aiserver.v1.DashboardService/GetMe",
        "/aiserver.v1.DashboardService/GetUserProfile",
    ]
    .into_iter()
    .enumerate()
    {
        let request = account_request(path, Some("Bearer official-account-token"));
        let response = match path {
            "/aiserver.v1.AuthService/GetEmail" => {
                get_email(Extension(proxy.clone()), request).await
            }
            "/aiserver.v1.DashboardService/GetMe" => {
                get_me(Extension(proxy.clone()), request).await
            }
            "/aiserver.v1.DashboardService/GetUserProfile" => {
                get_user_profile(Extension(proxy.clone()), request).await
            }
            _ => unreachable!(),
        }
        .unwrap();
        assert_eq!(
            to_bytes(response.into_body(), 4096).await.unwrap(),
            official
        );
        assert_eq!(calls.load(Ordering::SeqCst), index + 1);
    }
    server.abort();
}

#[test]
fn account_response_fields_match_the_extracted_protocol() {
    let protocol = include_str!("../../../../../proto/localmock_aiserver.proto");
    let (_, email) = protocol.split_once("message GetEmailResponse {").unwrap();
    let (email, _) = email.split_once("\n}\n").unwrap();
    assert!(email.contains("string email = 1;"));
    assert!(email.contains("SignUpType sign_up_type = 2;"));
    assert!(email.contains("SIGN_UP_TYPE_GOOGLE = 3;"));

    let (_, me) = protocol.split_once("message GetMeResponse {").unwrap();
    let (me, _) = me.split_once("\n}\n").unwrap();
    for field in [
        "string auth_id = 1;",
        "int32 user_id = 2;",
        "optional string email = 3;",
        "optional string first_name = 4;",
        "optional string last_name = 5;",
        "optional string created_at = 8;",
        "optional bool is_enterprise_user = 9;",
        "optional string email_domain_type = 11;",
        "optional string country = 12;",
    ] {
        assert!(me.contains(field), "GetMeResponse missing {field}");
    }

    let (_, teams) = protocol.split_once("message GetTeamsResponse {").unwrap();
    let (teams, _) = teams.split_once("\n}\n").unwrap();
    assert!(teams.contains("repeated Team teams = 1;"));

    let (_, profile) = protocol
        .split_once("message GetUserProfileResponse {")
        .unwrap();
    let (profile, _) = profile.split_once("\n}\n").unwrap();
    assert!(profile.contains("optional bool public_visibility_allowed = 4;"));
    assert!(profile.contains("optional string max_visibility = 5;"));
}
