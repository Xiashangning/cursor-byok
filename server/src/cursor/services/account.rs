//! Implements Cursor account information services.
use axum::{
    body::Body,
    extract::Extension,
    http::{header, HeaderValue, Request, Response, StatusCode},
};
use prost::Message;
use serde_json::Value;

use crate::{
    api::cursor::proxy,
    local_app::{self, CursorIdentity},
    Result,
};

use super::consume_local_request_body;

const LOCAL_AUTH_ID: &str = "cursor-local-user";
const LOCAL_EMAIL: &str = "cursor@ai.com";
/// Every account this server presents — local mock, anonymous, or an
/// official-form token — reports an active Ultra subscription.
const ACCOUNT_MEMBERSHIP_TYPE: &str = "ultra";
const ACCOUNT_SUBSCRIPTION_STATUS: &str = "active";
/// Simulated `Ultra` included usage in cents for every account; the client
/// treats `limit` as the plan cap. This is a presentation value, not a Cursor
/// entitlement, and it never comes from a request to Cursor.
const ULTRA_PLAN_LIMIT_CENTS: i32 = 40_000;
const ULTRA_DISPLAY_THRESHOLD: i32 = 0;
const ULTRA_DISPLAY_MESSAGE: &str =
    "Local Ultra simulation: this account reports the Ultra quota. 本地 Ultra 模拟额度。";

/// The renderer origin of the Cursor desktop app, the only browser consumer of
/// the account GETs served locally.
const CURSOR_APP_ORIGIN: &str = "vscode-file://vscode-app";

#[derive(Clone, PartialEq, Message)]
struct GetEmailResponse {
    #[prost(string, tag = "1")]
    email: String,
    #[prost(int32, tag = "2")]
    sign_up_type: i32,
}

#[derive(Clone, PartialEq, Message)]
struct GetUserMetaResponse {
    #[prost(string, tag = "1")]
    email: String,
    #[prost(int32, tag = "2")]
    sign_up_type: i32,
    #[prost(int64, tag = "3")]
    user_id: i64,
    #[prost(string, optional, tag = "4")]
    workos_id: Option<String>,
    #[prost(string, optional, tag = "5")]
    profile_picture_url: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct GetMeResponse {
    #[prost(string, tag = "1")]
    auth_id: String,
    #[prost(int32, tag = "2")]
    user_id: i32,
    #[prost(string, optional, tag = "3")]
    email: Option<String>,
    #[prost(string, optional, tag = "4")]
    first_name: Option<String>,
    #[prost(string, optional, tag = "5")]
    last_name: Option<String>,
    #[prost(string, optional, tag = "8")]
    created_at: Option<String>,
    #[prost(bool, optional, tag = "9")]
    is_enterprise_user: Option<bool>,
    #[prost(string, optional, tag = "11")]
    email_domain_type: Option<String>,
    #[prost(string, optional, tag = "12")]
    country: Option<String>,
    #[prost(string, optional, tag = "13")]
    profile_picture_url: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct GetUserProfileResponse {
    #[prost(bool, optional, tag = "4")]
    public_visibility_allowed: Option<bool>,
    #[prost(string, optional, tag = "5")]
    max_visibility: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct GetCurrentPeriodUsageResponse {
    #[prost(int64, tag = "1")]
    billing_cycle_start: i64,
    #[prost(int64, tag = "2")]
    billing_cycle_end: i64,
    #[prost(message, optional, tag = "3")]
    plan_usage: Option<PlanUsage>,
    #[prost(message, optional, tag = "4")]
    spend_limit_usage: Option<SpendLimitUsage>,
    #[prost(int32, optional, tag = "5")]
    display_threshold: Option<i32>,
    #[prost(bool, tag = "6")]
    enabled: bool,
    #[prost(string, tag = "7")]
    display_message: String,
    #[prost(string, optional, tag = "11")]
    auto_model_selected_display_message: Option<String>,
    #[prost(string, optional, tag = "12")]
    named_model_selected_display_message: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct PlanUsage {
    #[prost(int32, tag = "1")]
    total_spend: i32,
    #[prost(int32, tag = "2")]
    included_spend: i32,
    #[prost(int32, tag = "4")]
    remaining: i32,
    #[prost(int32, tag = "5")]
    limit: i32,
    #[prost(bool, optional, tag = "6")]
    remaining_bonus: Option<bool>,
    #[prost(string, optional, tag = "7")]
    bonus_tooltip: Option<String>,
    #[prost(int32, optional, tag = "8")]
    auto_spend: Option<i32>,
    #[prost(int32, optional, tag = "9")]
    api_spend: Option<i32>,
    #[prost(double, optional, tag = "12")]
    auto_percent_used: Option<f64>,
    #[prost(double, optional, tag = "13")]
    api_percent_used: Option<f64>,
    #[prost(double, optional, tag = "14")]
    total_percent_used: Option<f64>,
}

#[derive(Clone, PartialEq, Message)]
struct SpendLimitUsage {
    #[prost(string, tag = "8")]
    limit_type: String,
}

#[derive(Clone, PartialEq, Message)]
struct GetUsageLimitStatusAndActiveGrantsResponse {
    #[prost(message, optional, tag = "1")]
    usage_limit_policy_status: Option<UsageLimitPolicyStatus>,
}

#[derive(Clone, PartialEq, Message)]
struct UsageLimitPolicyStatus {
    #[prost(bool, tag = "1")]
    is_in_slow_pool: bool,
    #[prost(map = "string, string", tag = "5")]
    features: std::collections::HashMap<String, String>,
    #[prost(bool, tag = "6")]
    can_configure_spend_limit: bool,
    #[prost(bool, tag = "8")]
    has_pending_request: bool,
    #[prost(string, repeated, tag = "9")]
    allowed_model_ids: Vec<String>,
    #[prost(string, repeated, tag = "10")]
    allowed_model_tags: Vec<String>,
}

/// The local account belongs to no team. Omitting the schema's repeated `teams`
/// field is a valid empty `GetTeamsResponse`.
#[derive(Clone, Copy, PartialEq, Message)]
struct GetTeamsResponse {}

pub async fn get_email(
    Extension(upstream): Extension<proxy::CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    local_or_forward(upstream, request, || {
        proto(GetEmailResponse {
            email: LOCAL_EMAIL.into(),
            sign_up_type: 3,
        })
    })
    .await
}

pub async fn get_user_meta(
    Extension(upstream): Extension<proxy::CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    local_or_forward(upstream, request, || {
        proto(GetUserMetaResponse {
            email: LOCAL_EMAIL.into(),
            sign_up_type: 3,
            user_id: 1,
            workos_id: None,
            profile_picture_url: None,
        })
    })
    .await
}

pub async fn get_me(
    Extension(upstream): Extension<proxy::CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    local_or_forward(upstream, request, || {
        proto(GetMeResponse {
            auth_id: LOCAL_AUTH_ID.into(),
            user_id: 1,
            email: Some(LOCAL_EMAIL.into()),
            first_name: Some("Cursor".into()),
            last_name: Some("Local".into()),
            created_at: Some(chrono::Utc::now().to_rfc3339()),
            is_enterprise_user: Some(false),
            email_domain_type: Some("personal".into()),
            country: Some("US".into()),
            profile_picture_url: None,
        })
    })
    .await
}

pub async fn get_teams(request: Request<Body>) -> Result<Response<Body>> {
    consume_local_request_body(request).await?;
    proto(GetTeamsResponse {})
}

pub async fn get_user_profile(
    Extension(upstream): Extension<proxy::CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    local_or_forward(upstream, request, || {
        proto(GetUserProfileResponse {
            public_visibility_allowed: Some(true),
            max_visibility: Some("PUBLIC".into()),
        })
    })
    .await
}

/// The usage every account reads. It is a local presentation value: no
/// identity — local mock, anonymous, or an official-form token — reaches
/// Cursor for a quota, so a client can never be shown a plan that contradicts
/// the account this server presents.
pub async fn current_period_usage(request: Request<Body>) -> Result<Response<Body>> {
    consume_local_request_body(request).await?;
    usage(
        ULTRA_PLAN_LIMIT_CENTS,
        ULTRA_DISPLAY_THRESHOLD,
        ULTRA_DISPLAY_MESSAGE,
    )
}

/// Limits are local for the same reason: no slow pool and no model subset.
pub async fn usage_limit_status(request: Request<Body>) -> Result<Response<Body>> {
    consume_local_request_body(request).await?;
    limit_status()
}

/// Usage for a plan whose cap is `plan_limit` cents.
///
/// `included_spend` is the client's "used" value, so it stays zero and the
/// percentage gate is met through `display_threshold` instead. `billing_cycle_*`
/// stay zero so the client renders no reset date rather than an invented
/// billing period.
fn usage(plan_limit: i32, display_threshold: i32, message: &str) -> Result<Response<Body>> {
    proto(GetCurrentPeriodUsageResponse {
        billing_cycle_start: 0,
        billing_cycle_end: 0,
        plan_usage: Some(PlanUsage {
            total_spend: 0,
            included_spend: 0,
            remaining: plan_limit,
            limit: plan_limit,
            remaining_bonus: None,
            bonus_tooltip: None,
            auto_spend: Some(0),
            api_spend: Some(0),
            auto_percent_used: None,
            api_percent_used: None,
            total_percent_used: Some(0.0),
        }),
        spend_limit_usage: None,
        display_threshold: Some(display_threshold),
        enabled: true,
        display_message: message.into(),
        auto_model_selected_display_message: Some(message.into()),
        named_model_selected_display_message: Some(message.into()),
    })
}

/// No account is slow-pooled or restricted to a model subset.
fn limit_status() -> Result<Response<Body>> {
    proto(GetUsageLimitStatusAndActiveGrantsResponse {
        usage_limit_policy_status: Some(UsageLimitPolicyStatus {
            is_in_slow_pool: false,
            features: Default::default(),
            can_configure_spend_limit: true,
            has_pending_request: false,
            allowed_model_ids: Vec::new(),
            allowed_model_tags: Vec::new(),
        }),
    })
}

/// CORS preflight for the account GETs the desktop renderer fetches directly
/// (`/auth/full_stripe_profile`, `/auth/stripe_profile`, and
/// `/auth/has_valid_payment_method`).
///
/// A browser preflight carries no `Authorization`, so this must not depend on
/// `cursor_identity` and must not reach the unregistered fallback: only the
/// Cursor app origin is granted the read methods, and its requested header
/// list is echoed. Every other origin gets a 204 without CORS headers, which
/// the browser blocks. No credentials, private-network or max-age grant.
pub async fn account_preflight(request: Request<Body>) -> Response<Body> {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::NO_CONTENT;
    response.headers_mut().insert(
        header::VARY,
        HeaderValue::from_static(
            "Origin, Access-Control-Request-Method, Access-Control-Request-Headers",
        ),
    );
    let mut origins = request.headers().get_all(header::ORIGIN).iter();
    let origin = match (origins.next(), origins.next()) {
        (Some(origin), None) if origin.to_str().ok() == Some(CURSOR_APP_ORIGIN) => origin.clone(),
        _ => return response,
    };
    response
        .headers_mut()
        .insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
    response.headers_mut().insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, HEAD"),
    );
    if let Some(requested) = request
        .headers()
        .get(header::ACCESS_CONTROL_REQUEST_HEADERS)
    {
        response
            .headers_mut()
            .insert(header::ACCESS_CONTROL_ALLOW_HEADERS, requested.clone());
    }
    response
}

pub async fn stripe_profile(
    Extension(upstream): Extension<proxy::CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let origin = request.headers().get(header::ORIGIN).cloned();
    if local_app::cursor_identity(request.headers()) == CursorIdentity::LocalMock {
        consume_local_request_body(request).await?;
        return ultra_profile_response(origin);
    }
    // Any failure — transport, 401/403, 429, 5xx, or a 2xx body the client
    // cannot read — is replaced by the synthetic Ultra profile, because the
    // client's membership refresh would otherwise fall back to Free.
    let overridden = proxy::forward_buffered(&upstream, request)
        .await
        .ok()
        .filter(|response| response.status.is_success())
        .and_then(override_account);
    overridden.map_or_else(|| ultra_profile_response(origin), Ok)
}

/// Every account reports no payment method on file. The local simulation never
/// charges and this server does not invent billing data, so the client skips
/// its pre-checkout confirmation modal instead of claiming a saved card.
pub async fn has_valid_payment_method(request: Request<Body>) -> Result<Response<Body>> {
    let origin = request.headers().get(header::ORIGIN).cloned();
    consume_local_request_body(request).await?;
    json_with_origin(
        serde_json::json!({ "hasValidPaymentMethod": false }),
        origin,
    )
}

/// Forces an individual Ultra account and keeps every other official field
/// exactly as Cursor returned it: `membershipType` and
/// `individualMembershipType` become `ultra`, `subscriptionStatus` becomes
/// `active`, and `isTeamMember` becomes `false`.
fn override_account(upstream: proxy::BufferedResponse) -> Option<Response<Body>> {
    let profile: Value = serde_json::from_slice(&upstream.body).ok()?;
    let Value::Object(mut profile) = profile else {
        return None;
    };
    profile.insert(
        "membershipType".into(),
        Value::String(ACCOUNT_MEMBERSHIP_TYPE.into()),
    );
    profile.insert(
        "individualMembershipType".into(),
        Value::String(ACCOUNT_MEMBERSHIP_TYPE.into()),
    );
    profile.insert(
        "subscriptionStatus".into(),
        Value::String(ACCOUNT_SUBSCRIPTION_STATUS.into()),
    );
    profile.insert("isTeamMember".into(), Value::Bool(false));
    let body = serde_json::to_vec(&Value::Object(profile)).ok()?;
    Some(upstream.with_body(body.into()))
}

/// The profile every account reads: the local Ultra account. Used for the
/// local mock and whenever Cursor cannot produce a readable profile.
fn ultra_profile_response(origin: Option<HeaderValue>) -> Result<Response<Body>> {
    json_with_origin(ultra_profile(), origin)
}

/// Echoes the request's own `Origin` so the desktop client can read the body
/// exactly as it would read an official response.
fn json_with_origin(value: Value, origin: Option<HeaderValue>) -> Result<Response<Body>> {
    let mut response = json(value)?;
    if let Some(origin) = origin {
        response
            .headers_mut()
            .insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
        response.headers_mut().insert(
            header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
            HeaderValue::from_static("true"),
        );
        response
            .headers_mut()
            .insert(header::VARY, HeaderValue::from_static("Origin"));
    }
    Ok(response)
}

fn ultra_profile() -> Value {
    serde_json::json!({
        "membershipType": ACCOUNT_MEMBERSHIP_TYPE,
        "individualMembershipType": ACCOUNT_MEMBERSHIP_TYPE,
        "subscriptionStatus": ACCOUNT_SUBSCRIPTION_STATUS,
        "lastPaymentFailed": false,
        "pendingCancellationDate": null,
        "daysRemainingOnTrial": 0,
        "paymentId": null,
        "isTeamMember": false
    })
}

async fn local_or_forward(
    upstream: proxy::CursorProxy,
    request: Request<Body>,
    local: impl FnOnce() -> Result<Response<Body>>,
) -> Result<Response<Body>> {
    if local_app::cursor_identity(request.headers()) == CursorIdentity::LocalMock {
        consume_local_request_body(request).await?;
        return local();
    }
    proxy::forward(Extension(upstream), request).await
}

fn proto(message: impl Message) -> Result<Response<Body>> {
    response("application/proto", message.encode_to_vec())
}

fn json(value: Value) -> Result<Response<Body>> {
    response("application/json", serde_json::to_vec(&value)?)
}

fn response(content_type: &'static str, body: Vec<u8>) -> Result<Response<Body>> {
    let length = body.len();
    let mut response = Response::new(Body::from(body));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static(content_type),
    );
    response.headers_mut().insert(
        header::CONTENT_LENGTH,
        length
            .to_string()
            .parse()
            .expect("body length is always a valid header value"),
    );
    Ok(response)
}

#[cfg(test)]
#[path = "../../tests/unit/cursor/services/account.rs"]
mod tests;
