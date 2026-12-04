//! Offline server-side request-map regression, not evidence of real client sends.
//! Client gates, account/privacy state, transport races, historical capture freshness,
//! WebSocket reachability and provider behavior still require real-client evidence.
//! Registration probes stop in middleware; handler/proxy tests below use a captured
//! loopback upstream and never contact the real official service.

#[path = "../support/remote.rs"]
mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use axum::{
    body::{to_bytes, Body},
    extract::{ConnectInfo, Extension, MatchedPath},
    http::{header, HeaderValue, Request, Response, StatusCode},
    middleware::{self, Next},
    Router,
};
use cursor_server::{
    api::cursor::{self, proxy::CursorProxy},
    control::AccessToken,
    cursor::{
        protocol::proto::localmock::agent::v1 as agent,
        services::{analytics, knowledge::KnowledgeService, server_config, tab},
        transport::TransportRegistry,
    },
    network::NetworkClients,
};
use flate2::{write::GzEncoder, Compression};
use prost::Message;
use regex::Regex;
use std::io::Write as _;
use tower::ServiceExt;

const HEALTH: &str = "/__byok-api__/healthz";
const SSE: &str = "/agent.v1.AgentService/RunSSE";
const POLL: &str = "/agent.v1.AgentService/RunPoll";
const RUN: &str = "/agent.v1.AgentService/Run";
const NEW_CHAT_NUDGE: &str = "/agent.v1.AgentService/GetNewChatNudgeParameterizedModelPicker";

// Decode only this localmock wire field, pinned against the internal protocol,
// not a copied server_config implementation or an invented client resolver.
#[derive(Clone, PartialEq, Message)]
struct ServerConfigWire {
    #[prost(int32, tag = "7")]
    http2_config: i32,
}

#[derive(Clone, PartialEq, Message)]
struct PrivacyModeWire {
    #[prost(int32, tag = "1")]
    privacy_mode: i32,
}

#[derive(Clone, PartialEq, Message)]
struct ServerTimeWire {
    #[prost(double, tag = "1")]
    receive_timestamp: f64,
    #[prost(double, tag = "2")]
    transmit_timestamp: f64,
}

fn handler_paths() -> BTreeSet<String> {
    let source = include_str!("../../../api/cursor/handlers.rs");
    let (_, source) = source
        .split_once("pub fn router_with_proxy(")
        .unwrap_or_else(|| panic!("handlers.rs no longer defines `pub fn router_with_proxy(`"));
    let (source, _) = source
        .split_once("\nasync fn health()")
        .unwrap_or_else(|| panic!("handlers.rs no longer defines `async fn health()`"));
    let routes = Regex::new(r"\.route\s*\(\s*([^,]+),").unwrap();
    let calls = Regex::new(r"\.route\s*\(")
        .unwrap()
        .find_iter(source)
        .count();
    let mut paths = BTreeSet::new();
    for route in routes.captures_iter(source) {
        let argument = route[1].trim();
        let path: String = if argument == "analytics::BOOTSTRAP_STATSIG_PATH" {
            analytics::BOOTSTRAP_STATSIG_PATH.into()
        } else if argument == "artifact::BYTES_PATH" {
            "/aiserver.v1.BackgroundComposerService/GetBackgroundComposerArtifactBytes".into()
        } else {
            serde_json::from_str(argument)
                .unwrap_or_else(|_| panic!("unsupported route path expression: {argument}"))
        };
        assert!(paths.insert(path), "duplicate handler path");
    }
    assert!(calls > 0);
    assert_eq!(paths.len(), calls, "every route call must be resolved");
    paths
}

fn captured_paths() -> BTreeMap<String, String> {
    let source = include_str!("../../../../../support/cursor-capture/decode.go");
    let (_, source) = source.split_once("\nconst (\n").unwrap();
    let (source, _) = source.split_once("\n)").unwrap();
    let constants = Regex::new(r#"(?m)^\s*(\w+Path)\s*=\s*("[^"\\]+")\s*$"#).unwrap();
    let mut paths = BTreeMap::new();
    for constant in constants.captures_iter(source) {
        let path: String = serde_json::from_str(&constant[2]).unwrap();
        assert!(paths.insert(constant[1].to_owned(), path).is_none());
    }
    paths
}

fn audited_external_paths() -> BTreeSet<String> {
    // These paths belonged to the removed runtime and are intentionally absent
    // from both the capture surface and the target router.
    [
        "/aiserver.v1.BackgroundComposerService/ForkBackgroundComposer",
        "/agent.v1.AgentService/UploadConversationBlobs",
        "/aiserver.v1.MCPRegistryService/GetKnownServers",
        "/aiserver.v1.AiService/GetServerConfig",
        "/aiserver.v1.NetworkService/IsConnected",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

async fn matched_path(request: Request<Body>, _next: Next) -> Response<Body> {
    // Returning here is essential: even a wrongly registered exception must
    // never execute a handler or attempt a connection to an upstream.
    let path = request
        .extensions()
        .get::<MatchedPath>()
        .map(|path| path.as_str())
        .unwrap_or("");
    Response::new(Body::from(path.to_owned()))
}

async fn route_match_with_method(router: &Router, method: &str, path: &str) -> String {
    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    String::from_utf8(to_bytes(response.into_body(), 4096).await.unwrap().to_vec()).unwrap()
}

async fn route_match(router: &Router, path: &str) -> String {
    route_match_with_method(router, "POST", path).await
}

async fn handler_router() -> (tempfile::TempDir, Router) {
    let (directory, store) = support::fixtures::temp_store().await;
    let registry = TransportRegistry::test_new(
        store.clone(),
        Arc::new(support::null_provider::NullProvider),
    );
    let proxy = CursorProxy::for_test(NetworkClients::new(store), "http://127.0.0.1:1".into());
    let knowledge = KnowledgeService::with_root(directory.path().join("rules")).unwrap();
    let router = cursor::router_with_proxy(registry, proxy, knowledge)
        .layer(middleware::from_fn(matched_path));
    (directory, router)
}

#[derive(Clone, Debug, PartialEq)]
struct CapturedRequest {
    method: String,
    path: String,
    host: Option<String>,
    authorization: Option<String>,
    body: Vec<u8>,
}

async fn capture_upstream() -> (
    String,
    Arc<Mutex<Vec<CapturedRequest>>>,
    tokio::task::JoinHandle<()>,
) {
    let captured = Arc::new(Mutex::new(Vec::new()));
    let state = captured.clone();
    let app = Router::new()
        .fallback(
            |axum::extract::State(captured): axum::extract::State<
                Arc<Mutex<Vec<CapturedRequest>>>,
            >,
             request: Request<Body>| async move {
                let method = request.method().as_str().to_owned();
                let path = request.uri().path().to_owned();
                let host = request
                    .headers()
                    .get(header::HOST)
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_owned);
                let authorization = request
                    .headers()
                    .get(header::AUTHORIZATION)
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_owned);
                let body = to_bytes(request.into_body(), 1024 * 1024)
                    .await
                    .unwrap()
                    .to_vec();
                captured.lock().unwrap().push(CapturedRequest {
                    method,
                    path,
                    host,
                    authorization,
                    body,
                });
                Response::new(Body::from("upstream-response"))
            },
        )
        .with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{address}"), captured, server)
}

async fn raw_router(upstream: String) -> (tempfile::TempDir, Router) {
    let (directory, store) = support::fixtures::temp_store().await;
    let registry = TransportRegistry::test_new(
        store.clone(),
        Arc::new(support::null_provider::NullProvider),
    );
    let proxy = CursorProxy::for_test(NetworkClients::new(store), upstream);
    let knowledge = KnowledgeService::with_root(directory.path().join("rules")).unwrap();
    (
        directory,
        cursor::router_with_proxy(registry, proxy, knowledge),
    )
}

async fn authenticated_router(upstream: String) -> (tempfile::TempDir, Router) {
    let (directory, router) = raw_router(upstream).await;
    let store = cursor_server::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    let token = AccessToken::resolve(&store, Some("server-access-token".into()))
        .await
        .unwrap();
    (directory, cursor::with_access_token(router, token))
}

fn cursor_request(
    method: &str,
    path: &str,
    peer: &str,
    authorization: Option<&str>,
) -> Request<Body> {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, "127.0.0.1:32123");
    if let Some(authorization) = authorization {
        builder = builder.header(header::AUTHORIZATION, authorization);
    }
    let mut request = builder.body(Body::empty()).unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo(peer.parse::<std::net::SocketAddr>().unwrap()));
    request
}

#[tokio::test]
async fn cursor_api_requires_an_access_token_for_remote_peers() {
    let (_directory, router) = authenticated_router("http://127.0.0.1:1".into()).await;
    for request in [
        cursor_request("GET", HEALTH, "192.0.2.10:5000", None),
        cursor_request(
            "POST",
            "/aiserver.v1.DashboardService/GetPlanInfo",
            "192.0.2.10:5000",
            Some("Bearer arbitrary-official-token"),
        ),
        cursor_request(
            "OPTIONS",
            "/aiserver.v1.DashboardService/GetPlanInfo",
            "192.0.2.10:5000",
            None,
        ),
    ] {
        let response = router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(response.headers()[header::WWW_AUTHENTICATE], "Bearer");
    }

    let response = router
        .clone()
        .oneshot(cursor_request(
            "GET",
            HEALTH,
            "192.0.2.10:5000",
            Some("Bearer server-access-token"),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);

    let mut account = cursor_request(
        "GET",
        "/auth/has_valid_payment_method",
        "192.0.2.10:5000",
        None,
    );
    account.headers_mut().insert(
        header::ORIGIN,
        HeaderValue::from_static("vscode-file://vscode-app"),
    );
    let response = router.clone().oneshot(account).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let mut account = cursor_request(
        "GET",
        "/auth/has_valid_payment_method",
        "192.0.2.10:5000",
        Some("Bearer server-access-token"),
    );
    account.headers_mut().insert(
        header::ORIGIN,
        HeaderValue::from_static("vscode-file://vscode-app"),
    );
    let response = router.oneshot(account).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN],
        "vscode-file://vscode-app"
    );
}

#[tokio::test]
async fn loopback_official_identity_still_reaches_the_upstream() {
    let (upstream, captured, server) = capture_upstream().await;
    let (_directory, router) = authenticated_router(upstream).await;
    let response = router
        .oneshot(cursor_request(
            "POST",
            "/aiserver.v1.DashboardService/GetPlanInfo",
            "127.0.0.1:5000",
            Some("Bearer official-account-token"),
        ))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let captured = captured.lock().unwrap();
    assert_eq!(captured.len(), 1);
    assert_eq!(
        captured[0].authorization.as_deref(),
        Some("Bearer official-account-token")
    );
    drop(captured);
    server.abort();
}

#[tokio::test]
async fn cursor_api_preserves_loopback_identity_and_account_preflight() {
    let (_directory, router) = authenticated_router("http://127.0.0.1:1".into()).await;
    let health = router
        .clone()
        .oneshot(cursor_request("GET", HEALTH, "127.0.0.1:5000", None))
        .await
        .unwrap();
    assert_eq!(health.status(), StatusCode::NO_CONTENT);

    let local = router
        .clone()
        .oneshot(cursor_request(
            "POST",
            "/aiserver.v1.DashboardService/GetPlanInfo",
            "127.0.0.1:5000",
            None,
        ))
        .await
        .unwrap();
    assert_eq!(local.status(), StatusCode::NOT_IMPLEMENTED);

    let mut account = cursor_request(
        "GET",
        "/auth/has_valid_payment_method",
        "127.0.0.1:5000",
        None,
    );
    account.headers_mut().insert(
        header::ORIGIN,
        HeaderValue::from_static("vscode-file://vscode-app"),
    );
    let response = router.clone().oneshot(account).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN],
        "vscode-file://vscode-app"
    );

    let mut rebinding = cursor_request(
        "GET",
        "/auth/has_valid_payment_method",
        "127.0.0.1:5000",
        None,
    );
    rebinding
        .headers_mut()
        .insert(header::HOST, HeaderValue::from_static("evil.example"));
    rebinding.headers_mut().insert(
        header::ORIGIN,
        HeaderValue::from_static("vscode-file://vscode-app"),
    );
    let response = router.clone().oneshot(rebinding).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    for peer in ["127.0.0.1:5000", "192.0.2.10:5000"] {
        let mut preflight = cursor_request("OPTIONS", "/auth/stripe_profile", peer, None);
        preflight.headers_mut().insert(
            header::ORIGIN,
            HeaderValue::from_static("vscode-file://vscode-app"),
        );
        preflight.headers_mut().insert(
            header::ACCESS_CONTROL_REQUEST_METHOD,
            HeaderValue::from_static("GET"),
        );
        let response = router.clone().oneshot(preflight).await.unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT, "peer: {peer}");
        assert_eq!(
            response.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN],
            "vscode-file://vscode-app"
        );
    }
}

#[tokio::test]
async fn registered_cursor_handlers_are_reachable_through_the_real_router() {
    let mut handlers = handler_paths();
    assert!(handlers.contains(analytics::BOOTSTRAP_STATSIG_PATH));
    for path in [
        "/auth/stripe_profile",
        "/auth/full_stripe_profile",
        "/aiserver.v1.AuthService/GetEmail",
        "/aiserver.v1.AuthService/GetUserMeta",
        "/aiserver.v1.DashboardService/GetMe",
        "/aiserver.v1.DashboardService/GetTeams",
        "/aiserver.v1.DashboardService/GetUserProfile",
        "/aiserver.v1.DashboardService/GetCurrentPeriodUsage",
        "/aiserver.v1.DashboardService/GetUsageLimitStatusAndActiveGrants",
    ] {
        assert!(handlers.contains(path), "missing account handler: {path}");
    }
    assert!(
        handlers.remove(HEALTH),
        "management health route must exist"
    );

    let (_directory, router) = handler_router().await;
    for path in handlers.iter().map(String::as_str).chain([HEALTH]) {
        let method = match path {
            "/auth/stripe_profile"
            | "/auth/full_stripe_profile"
            | "/auth/has_valid_payment_method" => "GET",
            _ => "POST",
        };
        assert_eq!(
            route_match_with_method(&router, method, path).await,
            path,
            "unregistered handler: {method} {path}"
        );
        assert!(
            !tab::is_tab_path(path),
            "local handler became a Tab route: {path}"
        );
    }
}

#[tokio::test]
async fn tab_constants_match_tab_router_and_are_disjoint_from_local_handlers() {
    let handlers = handler_paths();
    let tab_paths: BTreeSet<_> = tab::TAB_PATHS.into_iter().map(String::from).collect();
    assert_eq!(tab_paths.len(), tab::TAB_PATHS.len(), "duplicate tab path");
    assert!(tab_paths.is_disjoint(&handlers));

    let (_directory, store) = support::fixtures::temp_store().await;
    let registry =
        TransportRegistry::test_new(store, Arc::new(support::null_provider::NullProvider));
    let router = tab::router()
        .with_state(registry)
        .layer(middleware::from_fn(matched_path));
    for path in &tab_paths {
        assert!(tab::is_tab_path(path));
        assert_eq!(route_match(&router, path).await, *path);
        let suffixed = format!("{path}/");
        assert!(!tab::is_tab_path(&suffixed));
        assert_eq!(route_match(&router, &suffixed).await, "");
    }
    for path in handlers
        .iter()
        .chain([HEALTH.to_owned()].iter())
        .chain(audited_external_paths().iter())
    {
        assert!(!tab::is_tab_path(path));
        assert_eq!(
            route_match(&router, path).await,
            "",
            "unexpected tab route: {path}"
        );
    }
}

#[tokio::test]
async fn audited_external_paths_are_not_registered_local_handlers() {
    let handlers = handler_paths();
    let exceptions = audited_external_paths();
    let (_directory, router) = handler_router().await;
    for path in exceptions {
        assert!(!handlers.contains(&path));
        assert!(!tab::is_tab_path(&path));
        assert_eq!(
            route_match(&router, &path).await,
            "",
            "exception unexpectedly registered: {path}"
        );
    }
}

#[tokio::test]
async fn captured_local_paths_remain_registered() {
    let captured = captured_paths();
    let handlers = handler_paths();
    let (_directory, router) = handler_router().await;

    // Capture constants independently pin required handlers; no mirror classifier
    // is maintained alongside the real router.
    for name in [
        "agentGetUsableModelsPath",
        "bidiAppendPath",
        "aiAvailableModelsPath",
        "aiGetDefaultModelPath",
        "aiDefaultModelNudgeDataPath",
        "serverGetConfigPath",
        "runSSEPath",
    ] {
        let path = &captured[name];
        assert!(handlers.contains(path), "captured handler missing: {name}");
        assert!(
            !tab::is_tab_path(path),
            "captured local path became Tab: {name}"
        );
        assert_eq!(
            route_match(&router, path).await,
            *path,
            "unregistered captured path: {name}"
        );
    }
}

#[tokio::test]
async fn official_identity_handlers_forward_method_path_authorization_body_and_host() {
    let (upstream, captured, server) = capture_upstream().await;
    let authority = upstream.trim_start_matches("http://").to_owned();
    let (_directory, router) = raw_router(upstream).await;
    for (index, path) in [
        "/aiserver.v1.AuthService/GetEmail",
        "/aiserver.v1.DashboardService/GetMe",
        "/aiserver.v1.DashboardService/GetUserProfile",
        "/agent.v1.AgentService/UpdateConversationMetadata",
        "/agent.v1.AgentService/NotifyConversationClone",
        "/aiserver.v1.AiService/NameTab",
        "/aiserver.v1.AiService/UpdateVscodeProfile",
        "/aiserver.v1.AiService/IsTerminalFinishedV2",
        "/aiserver.v1.AiService/ServerTime",
    ]
    .into_iter()
    .enumerate()
    {
        let body = format!("request-body-{index}");
        let response = router
            .clone()
            .oneshot(
                Request::post(path)
                    .header(header::AUTHORIZATION, "Bearer official-account-token")
                    .body(Body::from(body.clone()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            to_bytes(response.into_body(), 4096).await.unwrap(),
            "upstream-response"
        );
        let captured = captured.lock().unwrap();
        assert_eq!(captured.len(), index + 1);
        let request = &captured[index];
        assert_eq!(request.method, "POST");
        assert_eq!(request.path, path);
        assert_eq!(request.host.as_deref(), Some(authority.as_str()));
        assert_eq!(
            request.authorization.as_deref(),
            Some("Bearer official-account-token")
        );
        assert_eq!(request.body.as_slice(), body.as_bytes());
    }
    server.abort();
}

#[tokio::test]
async fn account_handlers_serve_local_mock_without_contacting_the_upstream() {
    let (upstream, captured, server) = capture_upstream().await;
    let (_directory, router) = raw_router(upstream).await;
    for path in [
        "/aiserver.v1.AuthService/GetEmail",
        "/aiserver.v1.DashboardService/GetMe",
        "/aiserver.v1.DashboardService/GetTeams",
        "/aiserver.v1.DashboardService/GetUserProfile",
    ] {
        let response = router
            .clone()
            .oneshot(Request::post(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "application/proto"
        );
    }
    assert!(captured.lock().unwrap().is_empty());
    server.abort();
}

#[tokio::test]
async fn new_chat_nudge_is_empty_for_every_identity_without_upstream() {
    let (upstream, captured, server) = capture_upstream().await;
    let (_directory, router) = raw_router(upstream).await;

    for authorization in [None, Some("Bearer official-account-token")] {
        let mut request = Request::post(NEW_CHAT_NUDGE)
            .body(Body::from("local-request"))
            .unwrap();
        if let Some(authorization) = authorization {
            request
                .headers_mut()
                .insert(header::AUTHORIZATION, authorization.parse().unwrap());
        }
        let response = router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "application/proto"
        );
        let body = to_bytes(response.into_body(), 4096).await.unwrap();
        let decoded = agent::GetNewChatNudgeParameterizedModelPickerResponse::decode(body).unwrap();
        assert!(decoded.nudge.is_none());
    }
    assert!(captured.lock().unwrap().is_empty());
    server.abort();
}

#[tokio::test]
async fn official_only_passthrough_routes_have_their_local_policy() {
    let (upstream, captured, server) = capture_upstream().await;
    let (_directory, router) = raw_router(upstream).await;
    for path in [
        "/agent.v1.AgentService/UpdateConversationMetadata",
        "/agent.v1.AgentService/NotifyConversationClone",
        "/aiserver.v1.AiService/UpdateVscodeProfile",
        "/aiserver.v1.AiService/IsTerminalFinishedV2",
    ] {
        let response = router
            .clone()
            .oneshot(
                Request::post(path)
                    .body(Body::from("local-request"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "application/proto"
        );
        assert!(to_bytes(response.into_body(), 4096)
            .await
            .unwrap()
            .is_empty());
    }

    let response = router
        .clone()
        .oneshot(
            Request::post("/aiserver.v1.AiService/NameTab")
                .body(Body::from("local-request"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);

    let response = router
        .oneshot(
            Request::post("/aiserver.v1.AiService/ServerTime")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let time = ServerTimeWire::decode(to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
    assert!(time.receive_timestamp > 0.0);
    assert!(time.transmit_timestamp >= time.receive_timestamp);
    assert!(captured.lock().unwrap().is_empty());
    server.abort();
}

#[tokio::test]
async fn local_product_unary_routes_never_forward_for_either_identity() {
    let (upstream, captured, server) = capture_upstream().await;
    let (_directory, router) = raw_router(upstream).await;
    for path in [
        "/aiserver.v1.AiService/ReportAiCodeChangeMetrics",
        "/aiserver.v1.AiService/ReportClientNumericMetrics",
        "/aiserver.v1.DashboardService/GetTeams",
        "/aiserver.v1.DashboardService/GetTeamAdminSettings",
        "/aiserver.v1.DashboardService/GetTeamAdminSettingsOrEmptyIfNotInTeam",
        "/aiserver.v1.DashboardService/GetUserPrivacyMode",
        "/aiserver.v1.AiService/GetDefaultModel",
        "/aiserver.v1.AiService/GetDefaultModelNudgeData",
    ] {
        for authorization in [None, Some("Bearer official-account-token")] {
            let mut request = Request::post(path)
                .body(Body::from("request-body"))
                .unwrap();
            if let Some(authorization) = authorization {
                request
                    .headers_mut()
                    .insert(header::AUTHORIZATION, authorization.parse().unwrap());
            }
            let response = router.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            assert_eq!(
                response.headers()[header::CONTENT_TYPE],
                "application/proto"
            );
            if path.ends_with("GetUserPrivacyMode") {
                let privacy =
                    PrivacyModeWire::decode(to_bytes(response.into_body(), 4096).await.unwrap())
                        .unwrap();
                assert_eq!(privacy.privacy_mode, 1, "PRIVACY_MODE_NO_STORAGE");
            }
        }
    }
    assert!(captured.lock().unwrap().is_empty());
    server.abort();
}

#[tokio::test]
async fn unsupported_share_media_and_queue_routes_never_reach_upstream() {
    let (upstream, captured, server) = capture_upstream().await;
    let (_directory, router) = raw_router(upstream).await;
    for path in [
        "/aiserver.v1.DashboardService/ShareConversation",
        "/agent.v1.AgentService/GetSignedUrlForAttachedMedia",
        "/aiserver.v1.AiService/CheckQueuePosition",
    ] {
        for authorization in [None, Some("Bearer official-account-token")] {
            let mut request = Request::post(path)
                .body(Body::from("request-body"))
                .unwrap();
            if let Some(authorization) = authorization {
                request
                    .headers_mut()
                    .insert(header::AUTHORIZATION, authorization.parse().unwrap());
            }
            let response = router.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED, "{path}");
            let body = to_bytes(response.into_body(), 4096).await.unwrap();
            assert!(String::from_utf8(body.to_vec()).unwrap().contains(path));
        }
    }
    assert!(captured.lock().unwrap().is_empty());
    server.abort();
}

#[tokio::test]
async fn agent_run_is_an_explicit_unimplemented_route_for_every_identity() {
    let (upstream, captured, server) = capture_upstream().await;
    let (_directory, router) = raw_router(upstream).await;
    for authorization in [None, Some("Bearer official-account-token")] {
        let mut request = Request::post(RUN).body(Body::from("run-body")).unwrap();
        if let Some(authorization) = authorization {
            request
                .headers_mut()
                .insert(header::AUTHORIZATION, authorization.parse().unwrap());
        }
        let response = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            router.clone().oneshot(request),
        )
        .await
        .expect("AgentService/Run must fail before any upstream deadline")
        .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(body["code"], "unimplemented");
    }
    assert!(captured.lock().unwrap().is_empty());
    server.abort();
}

#[tokio::test]
async fn unregistered_routes_require_an_official_identity() {
    let (upstream, captured, server) = capture_upstream().await;
    let authority = upstream.trim_start_matches("http://").to_owned();
    let (_directory, router) = raw_router(upstream).await;
    let path = "/aiserver.v1.DashboardService/GetPlanInfo";

    let local = router
        .clone()
        .oneshot(
            Request::post(path)
                .body(Body::from("local-plan-body"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(local.status(), StatusCode::NOT_IMPLEMENTED);
    assert!(captured.lock().unwrap().is_empty());

    let official = router
        .clone()
        .oneshot(
            Request::post(path)
                .header(header::AUTHORIZATION, "Bearer official-account-token")
                .body(Body::from("official-plan-body"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(official.status(), StatusCode::OK);
    let captured = captured.lock().unwrap();
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0].method, "POST");
    assert_eq!(captured[0].path, path);
    assert_eq!(captured[0].host.as_deref(), Some(authority.as_str()));
    assert_eq!(
        captured[0].authorization.as_deref(),
        Some("Bearer official-account-token")
    );
    assert_eq!(captured[0].body.as_slice(), b"official-plan-body");
    drop(captured);
    server.abort();
}

#[tokio::test]
async fn unregistered_official_route_rejects_oversized_compressed_body_before_proxy() {
    let (upstream, captured, server) = capture_upstream().await;
    let (_directory, router) = raw_router(upstream).await;
    let response = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        router.oneshot(
            Request::post("/aiserver.v1.DashboardService/GetPlanInfo")
                .header(header::AUTHORIZATION, "Bearer official-account-token")
                .header(header::CONTENT_LENGTH, 64 * 1024 * 1024 + 1)
                .body(Body::empty())
                .unwrap(),
        ),
    )
    .await
    .expect("compressed request limit must reject before proxying")
    .unwrap();

    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert!(captured.lock().unwrap().is_empty());
    server.abort();
}

#[tokio::test]
async fn unregistered_official_route_rejects_oversized_decompressed_body_before_proxy() {
    let (upstream, captured, server) = capture_upstream().await;
    let (_directory, router) = raw_router(upstream).await;
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(&vec![0; 64 * 1024 * 1024 + 1]).unwrap();
    let compressed = encoder.finish().unwrap();
    assert!(compressed.len() < 64 * 1024 * 1024);

    let response = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        router.oneshot(
            Request::post("/aiserver.v1.DashboardService/GetPlanInfo")
                .header(header::AUTHORIZATION, "Bearer official-account-token")
                .header(header::CONTENT_ENCODING, "gzip")
                .body(Body::from(compressed))
                .unwrap(),
        ),
    )
    .await
    .expect("decompressed request limit must reject before proxying")
    .unwrap();

    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert!(captured.lock().unwrap().is_empty());
    server.abort();
}

#[tokio::test]
async fn method_not_allowed_requires_an_official_identity() {
    let (upstream, captured, server) = capture_upstream().await;
    let (_directory, router) = raw_router(upstream).await;
    let path = "/aiserver.v1.AuthService/GetEmail";

    let local = router
        .clone()
        .oneshot(Request::get(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(local.status(), StatusCode::NOT_IMPLEMENTED);
    assert!(captured.lock().unwrap().is_empty());

    let official = router
        .clone()
        .oneshot(
            Request::get(path)
                .header(header::AUTHORIZATION, "Bearer official-account-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(official.status(), StatusCode::OK);
    let captured = captured.lock().unwrap();
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0].method, "GET");
    assert_eq!(captured[0].path, path);
    assert_eq!(
        captured[0].authorization.as_deref(),
        Some("Bearer official-account-token")
    );
    drop(captured);
    server.abort();
}

#[tokio::test]
async fn captured_unregistered_paths_are_refused_for_local_mock() {
    let (upstream, captured, server) = capture_upstream().await;
    let (_directory, router) = raw_router(upstream).await;
    for path in audited_external_paths() {
        let response = router
            .clone()
            .oneshot(
                Request::post(&path)
                    .body(Body::from("local-unregistered-body"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            StatusCode::NOT_IMPLEMENTED,
            "local mock must refuse {path}"
        );
    }
    assert!(captured.lock().unwrap().is_empty());
    server.abort();
}

fn push_varint(mut value: usize, out: &mut Vec<u8>) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn long_usable_models_wire(api_key_len: usize) -> Vec<u8> {
    let mut credentials = vec![0x0a];
    push_varint(api_key_len, &mut credentials);
    credentials.extend(std::iter::repeat_n(b'k', api_key_len));
    let model_id = b"official-long-key";
    let mut model = vec![0x0a];
    push_varint(model_id.len(), &mut model);
    model.extend_from_slice(model_id);
    model.push(0x42);
    push_varint(credentials.len(), &mut model);
    model.extend_from_slice(&credentials);
    let mut response = vec![0x0a];
    push_varint(model.len(), &mut response);
    response.extend_from_slice(&model);
    response
}

async fn assert_long_usable_models_route(path: &str) {
    let mut official = long_usable_models_wire(160);
    official.extend_from_slice(&[0x98, 0x06, 0x07]); // unknown field 99 must survive
    let upstream_body = official.clone();
    let app = Router::new().fallback(move || {
        let body = upstream_body.clone();
        async move { Response::new(Body::from(body)) }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let (directory, store) = support::fixtures::temp_store().await;
    let registry = TransportRegistry::test_new(
        store.clone(),
        Arc::new(support::null_provider::NullProvider),
    );
    let proxy = CursorProxy::for_test(NetworkClients::new(store), format!("http://{address}"));
    let knowledge = KnowledgeService::with_root(directory.path().join("rules")).unwrap();
    let router = cursor::router_with_proxy(registry, proxy, knowledge);
    let response = router
        .oneshot(
            Request::post(path)
                .header(header::AUTHORIZATION, "Bearer official-account-token")
                .body(Body::from("request"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK, "route {path}");
    let body = to_bytes(response.into_body(), 65536).await.unwrap();
    assert!(body.starts_with(&official), "route {path}");
    server.abort();
}

#[tokio::test]
async fn usable_models_long_api_keys_are_forwarded_and_merged_on_both_services() {
    for path in [
        "/agent.v1.AgentService/GetUsableModels",
        "/aiserver.v1.AiService/GetUsableModels",
    ] {
        assert_long_usable_models_route(path).await;
    }
}

#[tokio::test]
async fn both_run_channels_exist_and_server_config_forces_http1_transport() {
    let handlers = handler_paths();
    let (_directory, router) = handler_router().await;
    for path in [SSE, POLL] {
        assert!(handlers.contains(path));
        assert_eq!(route_match(&router, path).await, path);
    }

    let store = cursor_server::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    let proxy = CursorProxy::for_test(NetworkClients::new(store), "http://127.0.0.1:1".into());
    let request = Request::post("/aiserver.v1.ServerConfigService/GetServerConfig")
        .body(Body::empty())
        .unwrap();
    let response = server_config::get(Extension(proxy), request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "application/proto"
    );
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    let config = ServerConfigWire::decode(body).unwrap();
    assert_eq!(config.http2_config, 1, "server must force HTTP/1 transport");
    // The managed settings values that make the audited client select HTTP/1
    // SSE are covered by the local_app settings unit tests. These server-side
    // facts do not prove a live client read the keys, chose RunSSE, or
    // completed a run; no client resolver is reimplemented here.
}
