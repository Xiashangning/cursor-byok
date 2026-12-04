//! Guard for the control API: loopback clients pass, remote clients need a Bearer token.
use std::{
    net::SocketAddr,
    sync::{Arc, RwLock},
};

use axum::{
    body::Body,
    extract::{ConnectInfo, FromRequestParts, State},
    http::{header, request::Parts, Request, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use serde::Serialize;

use crate::{store::Store, Error, Result};

#[derive(Clone)]
pub struct AccessToken {
    current: Arc<RwLock<String>>,
    regeneration: Arc<tokio::sync::Mutex<()>>,
    source: AccessTokenSource,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessTokenSource {
    /// CURSOR_ACCESS_TOKEN 固定;服务端不可重新生成。
    Environment,
    /// 自动生成并持久化;可在设置页重新生成。
    Generated,
}

impl AccessToken {
    /// 环境变量优先;否则读库,没有则生成并持久化。
    pub async fn resolve(store: &Store, environment: Option<String>) -> Result<Self> {
        if let Some(token) = environment
            .map(|token| token.trim().to_owned())
            .filter(|token| !token.is_empty())
        {
            return Ok(Self::new(token, AccessTokenSource::Environment));
        }
        let token = match store.access_token().await? {
            Some(token) if !token.is_empty() => token,
            _ => {
                let token = generate();
                store.set_access_token(&token).await?;
                token
            }
        };
        Ok(Self::new(token, AccessTokenSource::Generated))
    }

    pub(crate) fn new(token: String, source: AccessTokenSource) -> Self {
        Self {
            current: Arc::new(RwLock::new(token)),
            regeneration: Arc::new(tokio::sync::Mutex::new(())),
            source,
        }
    }

    pub fn current(&self) -> String {
        self.current
            .read()
            .expect("access token lock poisoned")
            .clone()
    }

    pub fn source(&self) -> AccessTokenSource {
        self.source
    }

    /// 生成并切换到新令牌;环境变量固定的令牌不可重新生成。
    pub async fn regenerate(&self, store: &Store) -> Result<String> {
        if self.source == AccessTokenSource::Environment {
            return Err(Error::Config(
                "access token is set by CURSOR_ACCESS_TOKEN; unset it to regenerate".into(),
            ));
        }
        let _regeneration = self.regeneration.lock().await;
        let token = generate();
        store.set_access_token(&token).await?;
        *self.current.write().expect("access token lock poisoned") = token.clone();
        Ok(token)
    }
}

fn generate() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

/// 对端地址；缺少 ConnectInfo 不授予本机免令牌权限。
pub(crate) struct PeerAddr(Option<SocketAddr>);

impl<S> FromRequestParts<S> for PeerAddr
where
    S: Send + Sync,
{
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        _state: &S,
    ) -> std::result::Result<Self, Self::Rejection> {
        Ok(Self(
            parts
                .extensions
                .get::<ConnectInfo<SocketAddr>>()
                .map(|peer| peer.0),
        ))
    }
}

/// 真实回环对端且使用字面回环/localhost authority 时免令牌；
/// 其他来源或 authority 必须携带有效 Bearer，浏览器还需同源。
pub(crate) async fn require(
    State(token): State<AccessToken>,
    peer: PeerAddr,
    request: Request<Body>,
    next: Next,
) -> Response {
    // The console and API share one HTTP origin, including development via the
    // backend's Vite proxy. Browser requests from another origin never inherit
    // loopback's token exemption (nor gain access by presenting a Bearer token).
    if !browser_origin_allowed(&request) {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "code": "cross_origin_forbidden",
                "message": "control API browser requests must use the same origin"
            })),
        )
            .into_response();
    }
    require_access(State(token), peer, request, next).await
}

/// Token, peer and authority checks for callers with their own origin policy.
pub(crate) async fn require_access(
    State(token): State<AccessToken>,
    peer: PeerAddr,
    request: Request<Body>,
    next: Next,
) -> Response {
    let authorized = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .is_some_and(|presented| presented == token.current());
    let loopback = peer.0.is_some_and(|address| address.ip().is_loopback());
    // TCP loopback is not authority trust: DNS rebinding can deliver an arbitrary
    // domain here. Only literal loopback/localhost hosts inherit the exemption.
    // All other authorities, including a local reverse proxy, need the token.
    let local_authority = local_authority(&request);
    if loopback && !local_authority && !authorized {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "code": "unauthenticated",
                "message": "untrusted control API authority requires an explicit Bearer token"
            })),
        )
            .into_response();
    }
    if (loopback && local_authority) || authorized {
        return next.run(request).await;
    }
    (
        StatusCode::UNAUTHORIZED,
        [(header::WWW_AUTHENTICATE, "Bearer")],
        Json(serde_json::json!({
            "code": "unauthenticated",
            "message": "remote access requires Authorization: Bearer <access token>"
        })),
    )
        .into_response()
}

fn local_authority(request: &Request<Body>) -> bool {
    request_authority(request).is_some_and(|authority| match authority.host() {
        host if host.eq_ignore_ascii_case("localhost") => true,
        host => host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<std::net::IpAddr>()
            .is_ok_and(|address| address.is_loopback()),
    })
}

/// Native desktop capabilities are local-only, even for authenticated remote users.
pub async fn require_local(request: Request<Body>, next: Next) -> Response {
    let loopback = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .is_some_and(|peer| peer.0.ip().is_loopback());
    if loopback && local_authority(&request) && browser_origin_allowed(&request) {
        next.run(request).await
    } else {
        (
            StatusCode::FORBIDDEN,
            "native desktop action requires trusted local access",
        )
            .into_response()
    }
}

fn request_authority(request: &Request<Body>) -> Option<axum::http::uri::Authority> {
    let host = request.headers().get(header::HOST)?.to_str().ok()?;
    host.parse().ok()
}

fn browser_origin_allowed(request: &Request<Body>) -> bool {
    let mut origins = request.headers().get_all(header::ORIGIN).iter();
    let Some(origin) = origins.next() else {
        // Native CLI clients do not send Origin. Cross-site browser fetches do.
        return request
            .headers()
            .get("sec-fetch-site")
            .is_none_or(|site| site != "cross-site");
    };
    if origins.next().is_some() {
        return false;
    }
    let Some(origin) = origin
        .to_str()
        .ok()
        .and_then(|value| url::Url::parse(value).ok())
    else {
        return false;
    };
    if !matches!(origin.scheme(), "http" | "https")
        || !origin.username().is_empty()
        || origin.password().is_some()
        || origin.path() != "/"
        || origin.query().is_some()
        || origin.fragment().is_some()
    {
        return false;
    }
    let Some(authority) = request_authority(request) else {
        return false;
    };
    // Compare the actual Host authority, never Forwarded/X-Forwarded-*.
    // TLS termination does not grant access: nonlocal authorities still need
    // Bearer authentication even when the terminating peer is loopback.
    let Ok(target) = url::Url::parse(&format!("{}://{authority}", origin.scheme())) else {
        return false;
    };
    origin.host() == target.host()
        && origin.port_or_known_default() == target.port_or_known_default()
}

#[cfg(test)]
#[path = "../tests/unit/control/auth.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/unit/control/auth_boundary.rs"]
mod auth_boundary_tests;

#[cfg(test)]
#[path = "../tests/unit/control/auth_origin.rs"]
mod auth_origin_tests;

#[cfg(test)]
#[path = "../tests/unit/control/recovery_auth.rs"]
mod recovery_auth_tests;
