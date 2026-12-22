//! Cursor HTTP endpoints outside the Agent Run bidi stream.
use std::sync::Arc;
use std::time::Duration;

use axum::{
    body::{to_bytes, Body, Bytes},
    extract::{DefaultBodyLimit, Extension, State},
    http::{header, HeaderValue, Request, Response, StatusCode},
    routing::{get, post},
    Router,
};
use tower_http::{decompression::RequestDecompressionLayer, limit::RequestBodyLimitLayer};

use crate::{
    api::cursor::{artifact, bidi, proxy, run_poll, run_sse},
    cursor::{
        protocol::{
            connect,
            proto::{aiserver::v1 as ai, localmock::agent::v1 as agent},
        },
        services::{
            account, analytics, commit_message, compatibility, knowledge, model_catalog,
            server_config, tab,
        },
        transport::{BidiRemoteGit, TransportHandle, TransportRegistry, TransportRoute},
    },
    local_app::{self, CursorIdentity},
    local_loop::StartTurn,
    worktree::{self, PrepareChild, WorktreeManager},
    Result,
};

const INITIAL_APPEND_WAIT: Duration = Duration::from_secs(30);
const BIDI_REQUEST_LIMIT: usize = 64 * 1024 * 1024;
const DEFAULT_REQUEST_LIMIT: usize = 4 * 1024 * 1024;
const COMPRESSED_REQUEST_LIMIT: usize = 64 * 1024 * 1024;
const FALLBACK_REQUEST_LIMIT: usize = 64 * 1024 * 1024;

pub fn router(
    registry: TransportRegistry,
    clients: crate::network::NetworkClients,
    access_token: crate::control::AccessToken,
) -> Result<Router> {
    let proxy = proxy::CursorProxy::cursor(clients);
    let knowledge = knowledge::KnowledgeService::managed()?;
    Ok(with_access_token(
        router_with_proxy(registry, proxy, knowledge),
        access_token,
    ))
}

pub fn with_access_token(router: Router, access_token: crate::control::AccessToken) -> Router {
    router.layer(axum::middleware::from_fn_with_state(
        access_token,
        require_cursor_access,
    ))
}

async fn require_cursor_access(
    State(token): State<crate::control::AccessToken>,
    peer: crate::control::PeerAddr,
    request: Request<Body>,
    next: axum::middleware::Next,
) -> Response<Body> {
    // Cursor's browser preflight has no Authorization and uses a non-HTTP app
    // origin. Exempt only the three existing preflights, not arbitrary OPTIONS.
    if request.method() == axum::http::Method::OPTIONS
        && matches!(
            request.uri().path(),
            "/auth/full_stripe_profile" | "/auth/stripe_profile" | "/auth/has_valid_payment_method"
        )
    {
        return next.run(request).await;
    }
    if is_cursor_account_read(&request) {
        return crate::control::require_access(State(token), peer, request, next).await;
    }
    crate::control::require(State(token), peer, request, next).await
}

fn is_cursor_account_read(request: &Request<Body>) -> bool {
    (request.method() == axum::http::Method::GET || request.method() == axum::http::Method::HEAD)
        && matches!(
            request.uri().path(),
            "/auth/full_stripe_profile" | "/auth/stripe_profile" | "/auth/has_valid_payment_method"
        )
        && request
            .headers()
            .get(header::ORIGIN)
            .is_some_and(|origin| origin.as_bytes() == b"vscode-file://vscode-app")
}

/// Test seam: inject a capturing upstream proxy and a standalone knowledge
/// service; the production path still goes through `router`.
pub fn router_with_proxy(
    registry: TransportRegistry,
    proxy: proxy::CursorProxy,
    knowledge_service: knowledge::KnowledgeService,
) -> Router {
    let worktrees = worktree_manager(&registry);
    if tokio::runtime::Handle::try_current().is_ok() {
        let registry = registry.clone();
        tokio::spawn(async move {
            let mut requests = registry.bridge().subscribe_blob_requests();
            while let Some(request) = requests.recv().await {
                let Some(handle) = registry.switches().blob_handle() else {
                    let _ = request.responder.send(Err(crate::Error::Protocol(
                        "checkpoint-blob-unavailable: no switch barrier is active".into(),
                    )));
                    continue;
                };
                let result = handle.request_client_blob(&request.hash).await;
                let _ = request.responder.send(result);
            }
        });
    }
    Router::new()
        .route("/__byok-api__/healthz", get(health))
        .route("/agent.v1.AgentService/Run", post(run_handler))
        .route("/agent.v1.AgentService/RunSSE", post(run_sse_handler))
        .route("/agent.v1.AgentService/RunPoll", post(run_poll_handler))
        .route("/aiserver.v1.BidiService/BidiAppend", post(bidi_handler))
        .route(artifact::BYTES_PATH, post(artifact::get_bytes))
        .route(
            "/aiserver.v1.AiService/AvailableDocs",
            post(compatibility::available_docs),
        )
        .route(
            "/aiserver.v1.DashboardService/GetEffectiveUserPlugins",
            post(compatibility::effective_user_plugins),
        )
        .route(
            "/aiserver.v1.DashboardService/GetTeamReposOrEmptyIfNotInTeam",
            post(compatibility::team_configuration),
        )
        .route(
            "/aiserver.v1.DashboardService/GetTeamAdminSettings",
            post(compatibility::team_admin_settings),
        )
        .route(
            "/aiserver.v1.DashboardService/GetTeamAdminSettingsOrEmptyIfNotInTeam",
            post(compatibility::team_admin_settings),
        )
        .route(
            "/aiserver.v1.DashboardService/GetUserPrivacyMode",
            post(compatibility::user_privacy_mode),
        )
        .route(
            "/aiserver.v1.DashboardService/ShareConversation",
            post(compatibility::unsupported),
        )
        .route(
            "/agent.v1.AgentService/UpdateConversationMetadata",
            post(compatibility::update_conversation_metadata),
        )
        .route(
            "/agent.v1.AgentService/NotifyConversationClone",
            post(compatibility::notify_conversation_clone),
        )
        .route(
            "/agent.v1.AgentService/GetSignedUrlForAttachedMedia",
            post(compatibility::unsupported),
        )
        .route(
            "/agent.v1.AgentService/GetNewChatNudgeParameterizedModelPicker",
            post(new_chat_nudge),
        )
        .route(
            "/aiserver.v1.ServerConfigService/GetServerConfig",
            post(server_config::get),
        )
        .route(
            "/aiserver.v1.AiService/AvailableModels",
            post(model_catalog::available_models),
        )
        .route(
            "/agent.v1.AgentService/GetUsableModels",
            post(model_catalog::usable_models),
        )
        .route(
            "/aiserver.v1.AiService/GetUsableModels",
            post(model_catalog::usable_models),
        )
        .route(
            "/aiserver.v1.AiService/WriteGitCommitMessage",
            post(commit_message::write_git_commit_message),
        )
        .route(
            "/aiserver.v1.AiService/NameTab",
            post(compatibility::name_tab),
        )
        .route(
            "/aiserver.v1.AiService/UpdateVscodeProfile",
            post(compatibility::update_vscode_profile),
        )
        .route(
            "/aiserver.v1.AiService/IsTerminalFinishedV2",
            post(compatibility::is_terminal_finished_v2),
        )
        .route(
            "/aiserver.v1.AiService/CheckQueuePosition",
            post(compatibility::unsupported),
        )
        .route(
            "/aiserver.v1.AiService/ServerTime",
            post(compatibility::server_time),
        )
        .route(
            "/aiserver.v1.AiService/ReportAiCodeChangeMetrics",
            post(compatibility::local_empty),
        )
        .route(
            "/aiserver.v1.AiService/ReportClientNumericMetrics",
            post(compatibility::local_empty),
        )
        .route(
            "/agent.v1.AgentService/GetDefaultModelForCli",
            post(model_catalog::default_model_for_cli),
        )
        .route(
            "/aiserver.v1.AiService/GetDefaultModelForCli",
            post(model_catalog::default_model_for_cli),
        )
        .route(
            "/aiserver.v1.AiService/GetDefaultModel",
            post(model_catalog::default_model),
        )
        .route(
            "/aiserver.v1.AiService/GetDefaultModelNudgeData",
            post(model_catalog::default_model_nudge),
        )
        .route(
            "/aiserver.v1.AuthService/GetEmail",
            post(account::get_email),
        )
        .route(
            "/aiserver.v1.AuthService/GetUserMeta",
            post(account::get_user_meta),
        )
        .route("/aiserver.v1.DashboardService/GetMe", post(account::get_me))
        .route(
            "/aiserver.v1.DashboardService/GetTeams",
            post(account::get_teams),
        )
        .route(
            "/aiserver.v1.DashboardService/GetUserProfile",
            post(account::get_user_profile),
        )
        .route(
            "/aiserver.v1.DashboardService/GetCurrentPeriodUsage",
            post(account::current_period_usage),
        )
        .route(
            "/aiserver.v1.DashboardService/GetUsageLimitStatusAndActiveGrants",
            post(account::usage_limit_status),
        )
        .route(
            "/aiserver.v1.AiService/KnowledgeBaseAdd",
            post(knowledge::add),
        )
        .route(
            "/aiserver.v1.AiService/KnowledgeBaseList",
            post(knowledge::list),
        )
        .route(
            "/aiserver.v1.AiService/KnowledgeBaseUpdate",
            post(knowledge::update),
        )
        .route(
            "/aiserver.v1.AiService/KnowledgeBaseRemove",
            post(knowledge::remove),
        )
        .route(
            analytics::BOOTSTRAP_STATSIG_PATH,
            post(analytics::bootstrap_statsig),
        )
        .route(
            "/auth/full_stripe_profile",
            get(account::stripe_profile).options(account::account_preflight),
        )
        .route(
            "/auth/stripe_profile",
            get(account::stripe_profile).options(account::account_preflight),
        )
        .route(
            "/auth/has_valid_payment_method",
            get(account::has_valid_payment_method).options(account::account_preflight),
        )
        .merge(tab::router())
        .route_layer(DefaultBodyLimit::max(DEFAULT_REQUEST_LIMIT))
        .fallback(forward_unregistered)
        .method_not_allowed_fallback(forward_unregistered)
        .layer(RequestDecompressionLayer::new())
        .layer(RequestBodyLimitLayer::new(COMPRESSED_REQUEST_LIMIT))
        .layer(Extension(proxy))
        .layer(Extension(knowledge_service))
        .layer(Extension(worktrees))
        .with_state(registry)
}

/// One process-level worktree owner. A memory database has no instance root;
/// the fallback is a test seam, and offline reset always uses a file-backed DB.
fn worktree_manager(registry: &TransportRegistry) -> Arc<WorktreeManager> {
    let manager = WorktreeManager::from_store(registry.store().clone()).unwrap_or_else(|_| {
        WorktreeManager::new(
            registry.store().clone(),
            std::env::temp_dir(),
            Some(Arc::new(BidiRemoteGit::default())),
        )
    });
    manager.observe(registry.bridge().subscribe_exec());
    Arc::new(manager)
}

async fn health() -> StatusCode {
    StatusCode::NO_CONTENT
}

/// HTTP/2 bidi Run is outside the local transport surface. Cursor is forced
/// onto BidiAppend + RunSSE/RunPoll; a stale client gets an explicit refusal.
async fn run_handler() -> (StatusCode, axum::Json<serde_json::Value>) {
    (
        StatusCode::NOT_IMPLEMENTED,
        axum::Json(serde_json::json!({
            "code": "unimplemented",
            "message": "BYOK does not support AgentService/Run over HTTP/2; use BidiAppend with RunSSE or RunPoll"
        })),
    )
}

async fn new_chat_nudge(request: Request<Body>) -> Result<Response<Body>> {
    buffered(request, DEFAULT_REQUEST_LIMIT).await?;
    Ok(connect::proto_response(
        &agent::GetNewChatNudgeParameterizedModelPickerResponse { nudge: None },
    ))
}

pub(super) async fn forward_unregistered(
    Extension(proxy): Extension<proxy::CursorProxy>,
    mut request: Request<Body>,
) -> Result<Response<Body>> {
    match local_app::cursor_identity(request.headers()) {
        CursorIdentity::Official => {
            proxy::capture_request_deadline(&mut request);
            let (parts, body) = buffered(request, FALLBACK_REQUEST_LIMIT).await?;
            proxy::forward(
                Extension(proxy),
                Request::from_parts(parts, Body::from(body)),
            )
            .await
        }
        CursorIdentity::LocalMock => {
            let path = request.uri().path().to_owned();
            let mut response = Response::new(Body::from(format!(
                "BYOK local mock does not proxy unregistered Cursor endpoint: {path}"
            )));
            *response.status_mut() = StatusCode::NOT_IMPLEMENTED;
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/plain; charset=utf-8"),
            );
            Ok(response)
        }
    }
}

async fn run_sse_handler(
    State(registry): State<TransportRegistry>,
    Extension(proxy): Extension<proxy::CursorProxy>,
    mut request: Request<Body>,
) -> Result<Response<Body>> {
    proxy::capture_request_deadline(&mut request);
    let (parts, body) = buffered(request, DEFAULT_REQUEST_LIMIT).await?;
    let request: ai::BidiRequestId = connect::decode_unary(&body)?;
    if request.request_id.is_empty() {
        return Err(crate::Error::Protocol(
            "RunSSE request id is required".into(),
        ));
    }
    match wait_route(&registry, &request.request_id).await? {
        TransportRoute::Local(_) => run_sse::stream(&registry, &request.request_id).await,
        TransportRoute::Official => {
            forward_official(&registry, proxy, parts, body, &request.request_id).await
        }
        TransportRoute::Unknown => Err(crate::Error::RunNotFound(request.request_id)),
    }
}

async fn run_poll_handler(
    State(registry): State<TransportRegistry>,
    Extension(proxy): Extension<proxy::CursorProxy>,
    mut request: Request<Body>,
) -> Result<Response<Body>> {
    proxy::capture_request_deadline(&mut request);
    let (parts, body) = buffered(request, DEFAULT_REQUEST_LIMIT).await?;
    let poll: ai::BidiPollRequest = connect::decode_unary(&body)?;
    let start_request = poll.start_request == Some(true);
    let request_id = poll
        .request_id
        .map(|id| id.request_id)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| crate::Error::Protocol("RunPoll request id is required".into()))?;
    match wait_route(&registry, &request_id).await? {
        TransportRoute::Local(_) => run_poll::stream(&registry, &request_id, start_request).await,
        TransportRoute::Official => {
            forward_official(&registry, proxy, parts, body, &request_id).await
        }
        TransportRoute::Unknown => Err(crate::Error::RunNotFound(request_id)),
    }
}

async fn wait_route(registry: &TransportRegistry, request_id: &str) -> Result<TransportRoute> {
    match registry.route(request_id).await {
        TransportRoute::Unknown => {
            let route = registry.wait_route(request_id, INITIAL_APPEND_WAIT).await;
            if matches!(route, TransportRoute::Unknown) {
                return Err(crate::Error::InitialAppendTimeout);
            }
            Ok(route)
        }
        route => Ok(route),
    }
}

async fn bidi_handler(
    State(registry): State<TransportRegistry>,
    Extension(proxy): Extension<proxy::CursorProxy>,
    Extension(worktrees): Extension<Arc<WorktreeManager>>,
    mut request: Request<Body>,
) -> Result<Response<Body>> {
    proxy::capture_request_deadline(&mut request);
    let (parts, body) = buffered(request, BIDI_REQUEST_LIMIT).await?;
    let append: ai::BidiAppendRequest = connect::decode_unary(&body)?;
    let decoded = bidi::decode_with_headers(&append, &parts.headers)?;
    let route = registry.route(&decoded.request_id).await;
    match route {
        TransportRoute::Local(handle) => {
            deliver(&handle, &decoded).await?;
            Ok(connect::proto_response(&ai::BidiAppendResponse {}))
        }
        TransportRoute::Official => {
            forward_official(&registry, proxy, parts, body, &decoded.request_id).await
        }
        TransportRoute::Unknown => {
            if decoded.seqno == 0 {
                begin(&registry, proxy, worktrees, parts, body, decoded).await
            } else {
                match wait_route(&registry, &decoded.request_id).await? {
                    TransportRoute::Local(handle) => {
                        deliver(&handle, &decoded).await?;
                        Ok(connect::proto_response(&ai::BidiAppendResponse {}))
                    }
                    TransportRoute::Official => {
                        forward_official(&registry, proxy, parts, body, &decoded.request_id).await
                    }
                    TransportRoute::Unknown => {
                        Err(crate::Error::RunNotFound(decoded.request_id.clone()))
                    }
                }
            }
        }
    }
}

async fn begin(
    registry: &TransportRegistry,
    proxy: proxy::CursorProxy,
    worktrees: Arc<WorktreeManager>,
    parts: axum::http::request::Parts,
    body: Bytes,
    decoded: bidi::DecodedAppend,
) -> Result<Response<Body>> {
    if let Some(session_id) = bidi::simulated_parallel_build_session(registry, &decoded).await? {
        match registry
            .complete_initial_append(&decoded.request_id, &session_id)
            .await
        {
            TransportRoute::Local(handle) => {
                deliver(&handle, &decoded).await?;
                return Ok(connect::proto_response(&ai::BidiAppendResponse {}));
            }
            TransportRoute::Official => {
                return forward_official(registry, proxy, parts, body, &decoded.request_id).await;
            }
            TransportRoute::Unknown => unreachable!("completed append must have a route"),
        }
    }
    let child = best_of_n_child_for_append(registry, &decoded).await?;
    let target = bidi::resolve_target(registry, &decoded).await?;
    let session_id = target.session_id.clone();
    let selection = target.selection.clone();
    match (target.route(), target.dispatch) {
        (crate::store::RouteKind::Official, bidi::DispatchDecision::Switch(ticket)) => {
            switch_to_official(
                registry, proxy, &worktrees, parts, body, &decoded, session_id, selection, child,
                ticket,
            )
            .await
        }
        (crate::store::RouteKind::Official, bidi::DispatchDecision::Ordinary(claim)) => {
            official_turn(
                registry,
                proxy,
                &worktrees,
                parts,
                body,
                &decoded,
                session_id,
                selection,
                child,
                None,
                None,
                Some(claim),
            )
            .await
        }
        (crate::store::RouteKind::Local, bidi::DispatchDecision::Switch(ticket)) => {
            switch_to_local(
                registry, &worktrees, &decoded, session_id, selection, child, ticket,
            )
            .await
        }
        (crate::store::RouteKind::Local, bidi::DispatchDecision::Ordinary(claim)) => {
            local_turn(
                registry,
                &worktrees,
                &decoded,
                session_id,
                selection,
                child,
                None,
                None,
                None,
                None,
                Some(claim),
            )
            .await
        }
    }
}

/// A no-model or Auto continuation still needs the runtime's own model details.
/// The projection selection is injected into the request identity fields only;
/// the conversation history payload stays the bytes the client sent.
fn explicit_local_request(
    decoded: &bidi::DecodedAppend,
    selection: &crate::model::ModelSelection,
) -> Result<Vec<u8>> {
    let Some(request) = decoded.run_request() else {
        return Ok(decoded.payload.clone());
    };
    if request.requested_model.as_ref().is_some_and(|model| {
        let id = model.model_id.trim();
        !id.is_empty() && id != "default"
    }) {
        return Ok(decoded.payload.clone());
    }
    crate::api::cursor::upstream::inject_local_model(&decoded.payload, selection.id())
}

#[allow(clippy::too_many_arguments)]
async fn local_turn(
    registry: &TransportRegistry,
    worktrees: &WorktreeManager,
    decoded: &bidi::DecodedAppend,
    session_id: String,
    selection: crate::model::ModelSelection,
    child: Option<worktree::BestOfNChild>,
    pre_dispatch: Option<Arc<TransportHandle>>,
    switch: Option<&crate::cursor::switch::SwitchTicket>,
    acceptance: Option<crate::cursor::switch::SwitchAcceptance>,
    blob_guard: Option<crate::cursor::switch::BlobRouteGuard>,
    claim: Option<crate::cursor::switch::DispatchClaim>,
) -> Result<Response<Body>> {
    use crate::cursor::switch::BlobRoute;

    let request_id = decoded.request_id.clone();
    let turn_id = pre_dispatch.as_ref().map_or_else(
        || uuid::Uuid::new_v4().to_string(),
        |handle| handle.turn_id().to_owned(),
    );
    let route_selection = selection.clone();
    let raw_request = explicit_local_request(decoded, &route_selection)?;
    let (selection_value, fingerprint) = resolved_local(registry, selection).await?;
    let handle = pre_dispatch.unwrap_or_else(|| {
        TransportHandle::pending_with_process_budget(
            &request_id,
            &session_id,
            &turn_id,
            registry.inbox_budget(),
        )
    });
    // The first RunRequest was consumed by `begin`; register it before any
    // hidden Shell response can enter this request's OrderedInbox.
    handle.inbox().mark_initial(decoded.seqno);
    let remote_child = matches!(
        child.as_ref().map(|child| &child.workspace),
        Some(worktree::WorkspaceKind::Remote(_))
    );
    if remote_child && registry.local(&request_id).await.is_none() {
        registry.insert_local(Arc::clone(&handle)).await;
    }
    let prepared = match prepare_child(
        worktrees,
        &child,
        &session_id,
        &request_id,
        remote_child.then_some(Arc::clone(&handle)),
    )
    .await
    {
        Ok(prepared) => prepared,
        Err(error) => {
            handle.fail_terminal(&error.to_string());
            return Err(error);
        }
    };
    if !remote_child && registry.local(&request_id).await.is_none() {
        registry.insert_local(Arc::clone(&handle)).await;
    }
    let mut blob_guard = blob_guard;
    if blob_guard.is_none() {
        blob_guard = Some(
            registry
                .switches()
                .open_blob_route(BlobRoute {
                    handle: Arc::clone(&handle),
                })
                .await,
        );
    }
    let outcome: Result<Response<Body>> = async {
        let route = crate::store::ConversationRoute {
            conversation_id: session_id.clone(),
            route: crate::store::RouteKind::Local,
            model_selection: route_selection,
            subagent_kind: child
                .as_ref()
                .map(|child| child.identity.subagent_kind.clone()),
        };
        if switch.is_none() {
            let existing = registry.store().claim_conversation_route(&route).await?;
            if existing.route != crate::store::RouteKind::Local
                || existing.model_selection.id() != route.model_selection.id()
            {
                return Err(crate::Error::Protocol(
                    "switch-conflict: the conversation route changed during dispatch".into(),
                ));
            }
        }
        if let Some(prepared) = &prepared {
            worktrees
                .activate_prepared_child(
                    prepared,
                    &request_id,
                    child
                        .as_ref()
                        .map(|child| child.identity.parent_tool_call_id.as_str())
                        .unwrap_or_default(),
                )
                .await?;
        }
        let conversation_identity =
            conversation_identity(child.as_ref(), decoded, registry, &session_id).await?;
        let workspace_override = match prepared.as_ref() {
            Some(prepared) => WorktreeManager::workspace_override(&prepared.record)?,
            None => serde_json::Value::Null,
        };
        let turn = match registry
            .bridge()
            .start_turn(StartTurn {
                request_id: request_id.clone(),
                session_id: session_id.clone(),
                turn_id,
                raw_request: raw_request.clone(),
                model_selection: selection_value.clone(),
                model_config_fingerprint: fingerprint,
                conversation_identity,
                workspace_override,
                switch_revision: switch.map(|ticket| ticket.revision),
            })
            .await
        {
            Ok(turn) => turn,
            Err(error) => {
                handle.fail_terminal(&error.to_string());
                return Err(error);
            }
        };
        let source = crate::cursor::switch::SourceTurn {
            request_id: request_id.clone(),
            turn_id: handle.turn_id().to_owned(),
            route: crate::store::RouteKind::Local,
        };
        if let Some(acceptance) = acceptance {
            acceptance.publish(route.clone(), source.clone()).await?;
        }
        handle.attach(Arc::new(turn)).await;
        if child.is_some() {
            let watched_handle = registry
                .local(&request_id)
                .await
                .unwrap_or_else(|| Arc::clone(&handle));
            let settle_handle = Arc::clone(&watched_handle);
            let settle_worktrees = worktrees.clone();
            let settle_conversation = prepared
                .as_ref()
                .map(|prepared| prepared.record.conversation_id.clone())
                .unwrap_or_else(|| session_id.clone());
            let settle_request = request_id.clone();
            tokio::spawn(async move {
                settle_handle.wait_terminal().await;
                settle_worktrees
                    .child_turn_ended(&settle_conversation, &settle_request, false)
                    .await;
            });
            worktrees.watch_local_turn(
                watched_handle,
                prepared
                    .as_ref()
                    .map(|prepared| prepared.record.conversation_id.clone())
                    .unwrap_or_else(|| session_id.clone()),
                request_id.clone(),
            );
        }
        if switch.is_none() {
            registry
                .switches()
                .record_source(&session_id, source.clone());
        }
        // The target is now the active source: a later switch cancels it
        // instead of racing this routing decision.
        drop(claim);
        if tokio::time::timeout(
            std::time::Duration::from_secs(30),
            handle.wait_first_output(),
        )
        .await
        .is_err()
        {
            if child.is_some() {
                worktrees
                    .child_turn_ended(&session_id, &request_id, false)
                    .await;
            }
            handle.fail_terminal("local-loop-unavailable: the Local turn produced no output");
            return Err(crate::Error::Protocol(
                "local-loop-unavailable: the Local turn produced no output".into(),
            ));
        }
        Ok(connect::proto_response(&ai::BidiAppendResponse {}))
    }
    .await;
    drop(blob_guard);
    if let Err(error) = &outcome {
        if !handle.is_terminal() {
            handle.fail_terminal(&error.to_string());
        }
        if child.is_some() {
            // A pre-terminal transport failure can happen before the output
            // watcher is attached. Settle the child through the same
            // idempotent manager path so its ownership row cannot leak.
            worktrees
                .child_turn_ended(&session_id, &request_id, false)
                .await;
        }
        if let Some(prepared) = &prepared {
            worktrees.abandon_child(prepared, &request_id).await;
        }
    }
    outcome
}
#[allow(clippy::too_many_arguments)]
async fn switch_to_local(
    registry: &TransportRegistry,
    worktrees: &WorktreeManager,
    decoded: &bidi::DecodedAppend,
    session_id: String,
    selection: crate::model::ModelSelection,
    child: Option<worktree::BestOfNChild>,
    ticket: crate::cursor::switch::SwitchTicket,
) -> Result<Response<Body>> {
    use crate::cursor::switch::{self, BlobRoute, SwitchPhase};

    let switches = registry.switches();
    let request_id = decoded.request_id.clone();
    let turn_id = uuid::Uuid::new_v4().to_string();
    let prepare_selection = selection.clone();
    let prepare_child = child.clone();
    let prepare_session = session_id.clone();
    let prepare_ticket = ticket.clone();
    let dispatch_ticket = ticket.clone();
    let dispatch_session = session_id.clone();

    switches
        .execute(
            registry,
            worktrees,
            &session_id,
            child.is_some(),
            ticket,
            move |context| {
                let switches = switches.clone();
                let request_id = request_id.clone();
                let turn_id = turn_id.clone();
                let selection = prepare_selection.clone();
                let child = prepare_child.clone();
                let session_id = prepare_session.clone();
                let ticket = prepare_ticket.clone();
                async move {
                    let recorded = context.recorded;
                    let source = context.active;
                    let official_recorded = recorded
                        .as_ref()
                        .is_some_and(|source| source.route == crate::store::RouteKind::Official);
                    let mut target_handle: Option<Arc<TransportHandle>> = None;
                    let outcome: Result<(
                        Option<Arc<TransportHandle>>,
                        Option<switch::BlobRouteGuard>,
                    )> = async {
                        if official_recorded && source.is_none() {
                            let source = recorded.as_ref().unwrap();
                            let request = decoded.run_request().ok_or_else(|| {
                                crate::Error::Protocol("first append is not a RunRequest".into())
                            })?;
                            let history = request
                                .conversation_state
                                .as_ref()
                                .map(prost::Message::encode_to_vec)
                                .unwrap_or_default();
                            switch::checkpoint::validate_canonical_checkpoint(
                                &history,
                                &crate::api::cursor::upstream::prefetched_blobs(request),
                                Some(&source.request_id),
                            )?;
                        }

                        let mut pre_dispatch = None;
                        let mut blob_guard = None;
                        if official_recorded && source.is_some() {
                            switches.set_phase(&session_id, SwitchPhase::Barrier);
                            let handle = switch::pre_dispatch_handle(
                                registry,
                                &request_id,
                                &session_id,
                                &turn_id,
                                decoded.seqno,
                            )
                            .await;
                            target_handle = Some(Arc::clone(&handle));
                            blob_guard = Some(
                                switches
                                    .open_blob_route(BlobRoute {
                                        handle: Arc::clone(&handle),
                                    })
                                    .await,
                            );
                            let (selection_value, fingerprint) =
                                resolved_local(registry, selection.clone()).await?;
                            let expected = expected_cancellation(&ticket, recorded.as_ref())
                                .ok_or_else(|| {
                                    crate::Error::Protocol(
                                        "switch-retry-required: Official source identity is unavailable"
                                            .into(),
                                    )
                                })?;
                            let history = decoded
                                .run_request()
                                .and_then(|request| request.conversation_state.as_ref())
                                .map(prost::Message::encode_to_vec)
                                .unwrap_or_default();
                            let open = barrier_open(
                                true,
                                "switch",
                                &history,
                                &selection_value,
                                &fingerprint,
                                &child,
                                decoded,
                                registry,
                                &session_id,
                            )
                            .await?;
                            let response = registry
                                .bridge()
                                .checkpoint_barrier(
                                    Some(&request_id),
                                    Some(&session_id),
                                    Some(&turn_id),
                                    &ticket.switch_id,
                                    ticket.revision,
                                    "reconcile_client",
                                    Some(expected),
                                    Some(open),
                                )
                                .await?;
                            let result = switch::parse_barrier_result(&response.frame)?;
                            if result.history.is_none() {
                                return Err(crate::Error::Protocol(
                                    "switch-retry-required: reconcile barrier returned no history"
                                        .into(),
                                ));
                            }
                            switch::validate_bridge_blobs(response.blobs)?;
                            pre_dispatch = Some(handle);
                        }
                        Ok((pre_dispatch, blob_guard))
                    }
                    .await;
                    if let Err(error) = &outcome {
                        if let Some(handle) = &target_handle {
                            if !handle.is_terminal() {
                                handle.fail_terminal(&error.to_string());
                            }
                        }
                    }
                    outcome
                }
            },
            move |(pre_dispatch, blob_guard), acceptance| {
                let session_id = dispatch_session.clone();
                async move {
                    registry.bridge().clear_private_state(&session_id).await;
                    local_turn(
                        registry,
                        worktrees,
                        decoded,
                        session_id,
                        selection,
                        child,
                        pre_dispatch,
                        Some(&dispatch_ticket),
                        Some(acceptance),
                        blob_guard,
                        None,
                    )
                    .await
                }
            },
        )
        .await
}
#[allow(clippy::too_many_arguments)]
async fn switch_to_official(
    registry: &TransportRegistry,
    proxy: proxy::CursorProxy,
    worktrees: &WorktreeManager,
    parts: axum::http::request::Parts,
    body: Bytes,
    decoded: &bidi::DecodedAppend,
    session_id: String,
    selection: crate::model::ModelSelection,
    child: Option<worktree::BestOfNChild>,
    ticket: crate::cursor::switch::SwitchTicket,
) -> Result<Response<Body>> {
    use crate::cursor::switch::{self, SwitchPhase};

    let request_id = decoded.request_id.clone();
    let turn_id = uuid::Uuid::new_v4().to_string();
    let switches = registry.switches();
    let old_route = registry
        .store()
        .conversation_route(&session_id)
        .await?
        .map(|route| route.route)
        .unwrap_or(crate::store::RouteKind::Official);
    let prepare_selection = selection.clone();
    let prepare_session = session_id.clone();
    let prepare_ticket = ticket.clone();
    let dispatch_session = session_id.clone();

    switches
        .execute(
            registry,
            worktrees,
            &session_id,
            child.is_some(),
            ticket,
            move |context| {
                let switches = switches.clone();
                let request_id = request_id.clone();
                let turn_id = turn_id.clone();
                let session_id = prepare_session.clone();
                let ticket = prepare_ticket.clone();
                let selection = prepare_selection.clone();
                async move {
                    let recorded = context.recorded;
                    let request = decoded.run_request().ok_or_else(|| {
                        crate::Error::Protocol("first append is not a RunRequest".into())
                    })?;
                    let source_route = recorded
                        .as_ref()
                        .map(|source| source.route)
                        .unwrap_or(old_route);
                    let history = request
                        .conversation_state
                        .as_ref()
                        .map(prost::Message::encode_to_vec);
                    let blobs = crate::api::cursor::upstream::prefetched_blobs(request);
                    if source_route == crate::store::RouteKind::Official {
                        switches.set_phase(&session_id, SwitchPhase::Barrier);
                        let history_bytes = history.clone().unwrap_or_default();
                        let last = switch::checkpoint::validate_canonical_checkpoint(
                            &history_bytes,
                            &blobs,
                            recorded.as_ref().map(|source| source.request_id.as_str()),
                        )?;
                        // A restart clears the in-memory source but not the durable
                        // projection. Adopt the client checkpoint's old request id.
                        if recorded.is_none() {
                            if let Some(request_id) = last {
                                switches.record_source(
                                    &session_id,
                                    crate::cursor::switch::SourceTurn {
                                        request_id,
                                        turn_id: String::new(),
                                        route: crate::store::RouteKind::Official,
                                    },
                                );
                            }
                        }
                    }
                    if source_route == crate::store::RouteKind::Local {
                        switches.set_phase(&session_id, SwitchPhase::Barrier);
                        // Validate the runtime export and close the Local capability
                        // before Official dispatch. Only the client snapshot supplies
                        // target history and its blob closure.
                        match export_latest_for_switch(
                            registry,
                            &session_id,
                            &request_id,
                            &turn_id,
                            &ticket,
                        )
                        .await
                        {
                            Ok(_) => {}
                            Err(error) if is_stale_session(&error) => {}
                            Err(error) => return Err(error),
                        }
                    }
                    let history_bytes = history.clone().unwrap_or_default();
                    switch::checkpoint::validate_canonical_checkpoint(
                        &history_bytes,
                        &blobs,
                        None,
                    )?;
                    Ok(crate::api::cursor::upstream::OfficialTarget {
                        model: selection.id().to_owned(),
                        parameters: selection.parameters().clone(),
                        history,
                        blobs,
                        workspace: None,
                    })
                }
            },
            move |target, acceptance| async move {
                official_turn(
                    registry,
                    proxy,
                    worktrees,
                    parts,
                    body,
                    decoded,
                    dispatch_session,
                    selection,
                    child,
                    Some(&target),
                    Some(acceptance),
                    None,
                )
                .await
            },
        )
        .await
}

async fn export_latest_for_switch(
    registry: &TransportRegistry,
    session_id: &str,
    request_id: &str,
    turn_id: &str,
    ticket: &crate::cursor::switch::SwitchTicket,
) -> Result<crate::cursor::switch::Checkpoint> {
    let switches = registry.switches();
    let _gate = switches.blob_lock().await;
    let reply = registry
        .bridge()
        .checkpoint_barrier(
            Some(request_id),
            Some(session_id),
            Some(turn_id),
            &ticket.switch_id,
            ticket.revision,
            "export_latest",
            None,
            None,
        )
        .await?;
    let result = crate::cursor::switch::parse_barrier_result(&reply.frame)?;
    let history = result.history.ok_or_else(|| {
        crate::Error::Protocol("switch-retry-required: export returned no history".into())
    })?;
    Ok(crate::cursor::switch::Checkpoint {
        history,
        blobs: crate::cursor::switch::validate_bridge_blobs(reply.blobs)?,
        last_event_id: result.last_event_id,
    })
}

fn is_stale_session(error: &crate::Error) -> bool {
    error.to_string().contains("stale-request")
}

fn expected_cancellation(
    ticket: &crate::cursor::switch::SwitchTicket,
    source: Option<&crate::cursor::switch::SourceTurn>,
) -> Option<serde_json::Value> {
    source.map(|source| {
        serde_json::json!({
            "switch_id": ticket.switch_id,
            "request_id": source.request_id,
            "turn_id": source.turn_id,
            "reason": "model-switch",
        })
    })
}

#[allow(clippy::too_many_arguments)]
async fn barrier_open(
    allow_create: bool,
    retry_context: &str,
    history: &[u8],
    selection: &serde_json::Value,
    fingerprint: &str,
    child: &Option<worktree::BestOfNChild>,
    decoded: &bidi::DecodedAppend,
    registry: &TransportRegistry,
    session_id: &str,
) -> Result<serde_json::Value> {
    use base64::Engine;
    Ok(serde_json::json!({
        "allow_create": allow_create,
        "retry_context": retry_context,
        "data_base64": base64::engine::general_purpose::STANDARD.encode(history),
        "model_selection": selection,
        "model_config_fingerprint": fingerprint,
        "conversation_identity": conversation_identity(
            child.as_ref(),
            decoded,
            registry,
            session_id,
        ).await?,
        "workspace_override": serde_json::Value::Null,
    }))
}

#[allow(clippy::too_many_arguments)]
async fn official_turn(
    registry: &TransportRegistry,
    proxy: proxy::CursorProxy,
    worktrees: &WorktreeManager,
    parts: axum::http::request::Parts,
    body: Bytes,
    decoded: &bidi::DecodedAppend,
    session_id: String,
    selection: crate::model::ModelSelection,
    child: Option<worktree::BestOfNChild>,
    rewrite: Option<&crate::api::cursor::upstream::OfficialTarget>,
    acceptance: Option<crate::cursor::switch::SwitchAcceptance>,
    claim: Option<crate::cursor::switch::DispatchClaim>,
) -> Result<Response<Body>> {
    let request_id = decoded.request_id.clone();
    let turn_id = uuid::Uuid::new_v4().to_string();
    let switch = rewrite.is_some();
    let mut target = rewrite.cloned().unwrap_or_else(|| {
        crate::api::cursor::upstream::OfficialTarget::continuation(
            selection.id().to_owned(),
            selection.parameters().clone(),
        )
    });
    let prepared_workspace = if target.workspace.is_none() {
        Some(
            prepare_child_workspace(
                registry,
                worktrees,
                &child,
                &session_id,
                &request_id,
                decoded.seqno,
            )
            .await?,
        )
    } else {
        None
    };
    if let Some(prepared) = &prepared_workspace {
        target.workspace = prepared.workspace.clone();
    }
    let mut handed_off = false;
    let outcome: Result<Response<Body>> = async {
        let rewritten = if switch
            || target.history.is_some()
            || target.workspace.is_some()
            || !target.blobs.is_empty()
        {
            let message = decoded.message.clone();
            let payload = crate::api::cursor::upstream::rewrite(&message, &target)?;
            let append = crate::api::cursor::upstream::decode_append(&body)?;
            Some(crate::api::cursor::upstream::reencode_append(
                &append, payload,
            )?)
        } else {
            None
        };
        let route = crate::store::ConversationRoute {
            conversation_id: session_id.clone(),
            route: crate::store::RouteKind::Official,
            model_selection: selection,
            subagent_kind: child
                .as_ref()
                .map(|child| child.identity.subagent_kind.clone()),
        };
        let (parts, body) = match rewritten {
            Some(bytes) => {
                let mut parts = parts;
                parts.headers.insert(
                    axum::http::header::CONTENT_LENGTH,
                    axum::http::HeaderValue::from_str(&bytes.len().to_string())
                        .expect("content length is a valid header"),
                );
                (parts, Bytes::from(bytes))
            }
            None => (parts, body),
        };
        let response = if let Some(handle) = prepared_workspace
            .as_ref()
            .and_then(|prepared| prepared.local_handle.as_ref())
        {
            // Accept the Official first append before changing the visible
            // route. The old Local stream remains usable for every hidden
            // Shell frame until this point.
            let response = proxy::forward(
                Extension(proxy.clone()),
                Request::from_parts(parts, Body::from(body)),
            )
            .await?;
            if switch && !response.status().is_success() {
                return Ok(response);
            }
            if !registry.handoff_official(&request_id, handle).await {
                return Err(crate::Error::Protocol(
                    "protocol-error: temporary Official child route changed during handoff".into(),
                ));
            }
            handed_off = true;
            // Existing subscribers get one explicit terminal; a reconnect now
            // atomically resolves to the already published Official route.
            handle.fail_terminal("Official route is ready; reconnect RunSSE or RunPoll");
            registry.keep_official_active(&request_id, response).await
        } else {
            registry.mark_official(&request_id).await;
            forward_official(registry, proxy, parts, body, &request_id).await?
        };
        if switch && !response.status().is_success() {
            return Ok(response);
        }
        let source = crate::cursor::switch::SourceTurn {
            request_id: request_id.clone(),
            turn_id,
            route: crate::store::RouteKind::Official,
        };
        if let Some(acceptance) = acceptance {
            acceptance.publish(route.clone(), source.clone()).await?;
        } else {
            let existing = registry.store().claim_conversation_route(&route).await?;
            if existing.route != crate::store::RouteKind::Official
                || existing.model_selection.id() != route.model_selection.id()
            {
                return Err(crate::Error::Protocol(
                    "switch-conflict: the conversation route changed during dispatch".into(),
                ));
            }
            registry
                .switches()
                .record_source(&session_id, source.clone());
        }
        // The target is now the active source: a later switch cancels it
        // instead of racing this routing decision.
        drop(claim);
        Ok(response)
    }
    .await;
    if let Some(prepared) = prepared_workspace {
        if let Some(handle) = prepared.local_handle {
            worktrees.release_remote_channel(&session_id);
            if !handed_off && !handle.is_terminal() {
                handle.fail_terminal(&outcome.as_ref().err().map_or_else(
                    || "Official child dispatch failed".to_owned(),
                    |error| error.to_string(),
                ));
            }
            if !handed_off {
                registry.remove_local(&request_id, &handle).await;
            }
            handle.release().await;
        }
    }
    outcome
}

async fn resolved_local(
    registry: &TransportRegistry,
    selection: crate::model::ModelSelection,
) -> Result<(serde_json::Value, String)> {
    let directory =
        crate::model_catalog::configured_directory(registry.store(), registry.plugins()).await?;
    let entry = directory
        .require_available(selection.id())
        .map_err(|error| crate::Error::Protocol(error.to_string()))?;
    let resolved =
        crate::local_loop::metadata::ResolvedModel::from_configured(selection, &entry.model);
    Ok((
        serde_json::to_value(&resolved.selection)?,
        resolved.fingerprint,
    ))
}

async fn best_of_n_child_for_append(
    registry: &TransportRegistry,
    decoded: &bidi::DecodedAppend,
) -> Result<Option<worktree::BestOfNChild>> {
    let request = decoded.run_request().ok_or_else(|| {
        crate::Error::Protocol("first BidiAppend message must be a RunRequest".into())
    })?;
    if request.subagent_type_name.as_deref().map(str::trim) != Some(worktree::BEST_OF_N_SUBAGENT) {
        return Ok(None);
    }
    let session_id = decoded.conversation_id().unwrap_or(&decoded.request_id);
    let identity = conversation_identity(None, decoded, registry, session_id).await?;
    worktree::best_of_n_child(request, serde_json::from_value(identity)?).map(Some)
}

async fn conversation_identity(
    child: Option<&worktree::BestOfNChild>,
    decoded: &bidi::DecodedAppend,
    registry: &TransportRegistry,
    session_id: &str,
) -> Result<serde_json::Value> {
    if let Some(child) = child {
        let lineage =
            registry.record_lineage(session_id, Some(&child.identity.parent_conversation_id))?;
        return Ok(serde_json::json!({
            "subagent_kind": child.identity.subagent_kind,
            "parent_conversation_id": child.identity.parent_conversation_id,
            "parent_tool_call_id": child.identity.parent_tool_call_id,
            "root_conversation_id": lineage.root_conversation_id,
        }));
    }
    let null = || {
        serde_json::json!({
            "subagent_kind": null,
            "parent_conversation_id": null,
            "parent_tool_call_id": null,
            "root_conversation_id": null,
        })
    };
    let Some(request) = decoded.run_request() else {
        registry.record_lineage(session_id, None)?;
        return Ok(null());
    };
    let known = registry.lineage(session_id);
    let kind = request
        .subagent_type_name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .or_else(|| {
            known
                .as_ref()
                .and_then(|identity| identity.subagent_kind.as_deref())
        });
    let transcript_parent = request
        .transcript_parent_conversation_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let request_parent = match decoded.parent_request_id.as_deref() {
        Some(request_id) => registry
            .local(request_id)
            .await
            .map(|handle| handle.session_id().to_owned()),
        None => None,
    };
    if let (Some(transcript), Some(header)) = (transcript_parent, request_parent.as_deref()) {
        if transcript != header {
            return Err(crate::Error::Protocol(format!(
                "conversation-identity-inconsistent: child session {session_id} names parent {transcript} in its transcript and {header} in its parent request"
            )));
        }
    }
    let parent = transcript_parent.or(request_parent.as_deref()).or_else(|| {
        known
            .as_ref()
            .and_then(|identity| identity.parent_conversation_id.as_deref())
    });
    let tool_call = decoded
        .parent_tool_call_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let state_tool_call = parent_tool_call_from_state(request, session_id)?;
    let tool_call = match (tool_call, state_tool_call) {
        (Some(header), Some(state)) if header != state => {
            return Err(crate::Error::Protocol(format!(
                "conversation-identity-inconsistent: child session {session_id} names parent tool call {header} in its header and {state} in its conversation state"
            )));
        }
        (Some(header), _) => Some(header),
        (None, Some(state)) => Some(state),
        (None, None) => known
            .as_ref()
            .and_then(|identity| identity.parent_tool_call_id.as_deref()),
    };
    // Cursor resumes a child using the request ID of its first launch. A
    // current parent checkpoint still links the child after that request expires.
    let checkpoint_parent = if parent.is_none()
        && known.is_none()
        && kind.is_some()
        && tool_call.is_some()
        && decoded.parent_request_id.is_some()
    {
        registry.parent_from_checkpoint(session_id)
    } else {
        None
    };
    let parent = parent.or(checkpoint_parent.as_deref());
    let record_children = || {
        if let Some(state) = &request.conversation_state {
            registry.record_checkpoint_children(
                session_id,
                state
                    .subagent_runs_by_parent_tool_call_id
                    .values()
                    .filter_map(|run| run.subagent_id.as_deref()),
            );
        }
    };
    let present = [kind, parent, tool_call]
        .into_iter()
        .filter(|value| value.is_some())
        .count();
    if present == 0 {
        registry.record_lineage(session_id, None)?;
        record_children();
        return Ok(null());
    }
    if present != 3 {
        let missing = [
            ("subagent_kind", kind),
            ("parent_conversation_id", parent),
            ("parent_tool_call_id", tool_call),
        ]
        .into_iter()
        .filter_map(|(name, value)| value.is_none().then_some(name))
        .collect::<Vec<_>>()
        .join(", ");
        return Err(crate::Error::Protocol(format!(
            "conversation-identity-incomplete: child session {session_id} is missing {missing}"
        )));
    }
    let lineage = registry.record_lineage(session_id, parent)?;
    registry.record_subagent_identity(
        session_id,
        kind.expect("complete child identity"),
        tool_call.expect("complete child identity"),
    )?;
    record_children();
    Ok(serde_json::json!({
        "subagent_kind": kind.expect("complete child identity"),
        "parent_conversation_id": parent.expect("complete child identity"),
        "parent_tool_call_id": tool_call.expect("complete child identity"),
        "root_conversation_id": lineage.root_conversation_id,
    }))
}

/// Reads an explicitly supplied parent mapping when present. Native child Runs
/// normally carry their parent tool-call identity in the request header.
fn parent_tool_call_from_state<'a>(
    request: &'a crate::cursor::protocol::proto::agent::v1::AgentRunRequest,
    session_id: &str,
) -> Result<Option<&'a str>> {
    let Some(state) = request.conversation_state.as_ref() else {
        return Ok(None);
    };
    let mut tool_calls = state
        .subagent_runs_by_parent_tool_call_id
        .iter()
        .filter_map(|(tool_call_id, run)| {
            (run.subagent_id.as_deref() == Some(session_id)).then_some(tool_call_id.as_str())
        });
    let Some(tool_call) = tool_calls.next() else {
        return Ok(None);
    };
    if tool_calls.next().is_some() {
        return Err(crate::Error::Protocol(format!(
            "conversation-identity-ambiguous: child session {session_id} has multiple parent tool calls"
        )));
    }
    Ok(Some(tool_call))
}

async fn prepare_child(
    worktrees: &WorktreeManager,
    child: &Option<worktree::BestOfNChild>,
    session_id: &str,
    request_id: &str,
    remote_handle: Option<Arc<TransportHandle>>,
) -> Result<Option<worktree::PreparedWorktree>> {
    let Some(child) = child else {
        return Ok(None);
    };
    Ok(Some(
        worktrees
            .prepare_child(PrepareChild {
                conversation_id: session_id.to_owned(),
                request_id: request_id.to_owned(),
                identity: child.identity.clone(),
                workspace: child.workspace.clone(),
                remote_handle,
            })
            .await?,
    ))
}

struct PreparedOfficialWorkspace {
    workspace: Option<String>,
    local_handle: Option<Arc<TransportHandle>>,
}

async fn prepare_child_workspace(
    registry: &TransportRegistry,
    worktrees: &WorktreeManager,
    child: &Option<worktree::BestOfNChild>,
    session_id: &str,
    request_id: &str,
    initial_seqno: i64,
) -> Result<PreparedOfficialWorkspace> {
    let remote_child = matches!(
        child.as_ref().map(|child| &child.workspace),
        Some(worktree::WorkspaceKind::Remote(_))
    );
    let handle = remote_child.then(|| {
        TransportHandle::pending_with_process_budget(
            request_id,
            session_id,
            &uuid::Uuid::new_v4().to_string(),
            registry.inbox_budget(),
        )
    });
    if let Some(handle) = &handle {
        handle.inbox().mark_initial(initial_seqno);
        registry.insert_local(Arc::clone(handle)).await;
    }
    let result: Result<Option<String>> = async {
        let Some(prepared) = prepare_child(
            worktrees,
            child,
            session_id,
            request_id,
            handle.as_ref().map(Arc::clone),
        )
        .await?
        else {
            return Ok(None);
        };
        worktrees
            .activate_prepared_child(
                &prepared,
                request_id,
                child
                    .as_ref()
                    .map(|child| child.identity.parent_tool_call_id.as_str())
                    .unwrap_or_default(),
            )
            .await?;
        Ok(Some(prepared.record.worktree_path))
    }
    .await;
    match result {
        Ok(workspace) => Ok(PreparedOfficialWorkspace {
            workspace,
            local_handle: handle,
        }),
        Err(error) => {
            if let Some(handle) = handle {
                worktrees.release_remote_channel(session_id);
                handle.fail_terminal(&error.to_string());
                registry.remove_local(request_id, &handle).await;
                handle.release().await;
            }
            Err(error)
        }
    }
}

async fn forward_official(
    registry: &TransportRegistry,
    proxy: proxy::CursorProxy,
    parts: axum::http::request::Parts,
    body: Bytes,
    request_id: &str,
) -> Result<Response<Body>> {
    let response = proxy::forward(
        Extension(proxy),
        Request::from_parts(parts, Body::from(body)),
    )
    .await?;
    Ok(registry.keep_official_active(request_id, response).await)
}

async fn deliver(handle: &TransportHandle, decoded: &bidi::DecodedAppend) -> Result<()> {
    let inbox = handle.inbox();
    if decoded.run_request().is_some() && !inbox.was_accepted(decoded.seqno) {
        return Err(crate::Error::Protocol(
            "protocol-error: a second RunRequest cannot reuse an active request".into(),
        ));
    }
    let result = inbox
        .deliver(decoded.seqno, decoded.payload.clone(), |bytes| {
            handle.send_client_message(bytes)
        })
        .await;
    result
}

#[cfg(test)]
#[path = "../../tests/unit/api/cursor/handlers.rs"]
mod tests;

pub(super) async fn buffered(
    request: Request<Body>,
    decompressed_limit: usize,
) -> Result<(axum::http::request::Parts, Bytes)> {
    let (parts, body) = request.into_parts();
    let body = to_bytes(body, decompressed_limit).await.map_err(|error| {
        if is_length_limit(&error) {
            crate::Error::RequestTooLarge(format!(
                "decompressed request body exceeds the {decompressed_limit}-byte limit"
            ))
        } else {
            crate::Error::Protocol(format!("cannot read request body: {error}"))
        }
    })?;
    Ok((parts, body))
}

fn is_length_limit(error: &axum::Error) -> bool {
    std::iter::successors(Some(error as &(dyn std::error::Error + 'static)), |error| {
        error.source()
    })
    .any(|error| error.is::<http_body_util::LengthLimitError>())
}
