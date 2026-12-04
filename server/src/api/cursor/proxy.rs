//! Selects local handling or the configured official Cursor upstream.
use std::time::Instant;

use axum::{
    body::{to_bytes, Body, Bytes},
    extract::Extension,
    http::{header, Request, Response},
};

use crate::{
    cursor::destination::{self, UPSTREAM_URL_HEADER},
    Result,
};

const BUFFERED_REQUEST_LIMIT: usize = 64 * 1024 * 1024;

#[derive(Clone)]
struct HeaderDeadline(std::result::Result<tokio::time::Instant, String>);

/// Capture the absolute deadline before buffering, model lookup or route waits.
/// Validation is applied only if this request is actually forwarded upstream.
pub(super) fn capture_request_deadline(request: &mut Request<Body>) {
    let deadline = request_deadline(request.headers(), tokio::time::Instant::now()).map_err(
        |error| match error {
            crate::Error::Protocol(message) => message,
            error => error.to_string(),
        },
    );
    request.extensions_mut().insert(HeaderDeadline(deadline));
}

#[cfg(test)]
#[derive(Clone)]
pub(crate) struct HeaderExpiry(pub tokio_util::sync::CancellationToken);

fn header_deadline(parts: &axum::http::request::Parts) -> Result<tokio::time::Instant> {
    if let Some(deadline) = parts.extensions.get::<HeaderDeadline>() {
        return deadline.0.clone().map_err(crate::Error::Protocol);
    }
    request_deadline(&parts.headers, tokio::time::Instant::now())
}

fn request_deadline(
    headers: &axum::http::HeaderMap,
    started: tokio::time::Instant,
) -> Result<tokio::time::Instant> {
    let budget = std::time::Duration::from_secs(30);
    let client_budget = crate::cursor::protocol::connect::parse_timeout_ms(headers)?
        .map(std::time::Duration::from_millis);
    Ok(started + client_budget.map_or(budget, |client| client.min(budget)))
}

#[derive(Clone)]
pub struct CursorProxy {
    clients: crate::network::NetworkClients,
    upstream: String,
}

pub struct BufferedResponse {
    pub status: axum::http::StatusCode,
    pub headers: axum::http::HeaderMap,
    pub body: Bytes,
}

impl BufferedResponse {
    pub fn into_response(self) -> Response<Body> {
        let body = self.body.clone();
        self.with_body(body)
    }

    pub fn with_body(mut self, body: Bytes) -> Response<Body> {
        self.headers.insert(
            header::CONTENT_LENGTH,
            body.len()
                .to_string()
                .parse()
                .expect("body length is always a valid header value"),
        );
        let mut response = Response::new(Body::from(body));
        *response.status_mut() = self.status;
        *response.headers_mut() = self.headers;
        response
    }
}

impl CursorProxy {
    /// 测试缝:注入指定上游地址(集成测试用本地捕获上游验证转发字节)。
    pub fn for_test(clients: crate::network::NetworkClients, upstream: String) -> Self {
        Self { clients, upstream }
    }

    pub fn cursor(clients: crate::network::NetworkClients) -> Self {
        Self {
            clients,
            upstream: destination::CURSOR_UPSTREAM.into(),
        }
    }

    async fn client(&self) -> Result<reqwest::Client> {
        self.clients.cursor_client().await
    }
}

pub async fn forward(
    Extension(proxy): Extension<CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    forward_request(&proxy, request, None).await
}

pub(crate) async fn forward_to_service(
    proxy: &CursorProxy,
    request: Request<Body>,
    service_url: &str,
) -> Result<Response<Body>> {
    forward_request(proxy, request, Some(service_url)).await
}

async fn forward_request(
    proxy: &CursorProxy,
    request: Request<Body>,
    service_url: Option<&str>,
) -> Result<Response<Body>> {
    let started = Instant::now();
    let (parts, body) = request.into_parts();
    let deadline = header_deadline(&parts)?;
    #[cfg(test)]
    let expiry = parts.extensions.get::<HeaderExpiry>().cloned();
    let path = parts
        .uri
        .path_and_query()
        .map_or("/", |value| value.as_str())
        .to_owned();
    let url = match service_url {
        Some(service_url) => format!("{}{}", service_url.trim_end_matches('/'), path),
        None => destination::upstream_url(&parts.headers, &proxy.upstream, &path)?,
    };

    let mut headers = parts.headers;
    headers.remove(UPSTREAM_URL_HEADER);
    headers.remove(header::HOST);
    remove_hop_by_hop_headers(&mut headers);
    // Inspect Connect trailers without altering streamed bytes. Negotiate uncompressed
    // envelopes; HTTP chunk boundaries remain independent of Connect frame boundaries.
    headers.insert(
        "connect-accept-encoding",
        axum::http::HeaderValue::from_static("identity"),
    );
    headers.insert(
        header::ACCEPT_ENCODING,
        axum::http::HeaderValue::from_static("identity"),
    );

    // The timer owns only acquisition of headers, never the returned Body.
    // reqwest RequestBuilder::timeout would also expire a successful long Body.
    let expired = async {
        #[cfg(test)]
        if let Some(expiry) = expiry {
            expiry.0.cancelled().await;
            return;
        }
        tokio::time::sleep_until(deadline).await;
    };
    let send = async {
        let client = proxy.client().await?;
        if headers.contains_key("connect-timeout-ms") {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            headers.insert(
                "connect-timeout-ms",
                axum::http::HeaderValue::from(remaining.as_millis().max(1) as u64),
            );
        }
        client
            .request(parts.method.clone(), url)
            .headers(headers)
            .body(reqwest::Body::wrap_stream(body.into_data_stream()))
            .send()
            .await
            .map_err(crate::Error::from)
    };
    let upstream = tokio::select! {
        biased;
        _ = expired => Err(crate::Error::ProviderStatus {
            status: axum::http::StatusCode::GATEWAY_TIMEOUT,
            message: "official upstream response headers deadline exceeded".into(),
        }),
        response = send => response,
    };

    let upstream = match upstream {
        Ok(response) => response,
        Err(error) => {
            tracing::error!(
                method = %parts.method,
                path,
                elapsed_ms = started.elapsed().as_millis(),
                %error,
                "Cursor upstream request failed"
            );
            return Err(error);
        }
    };

    let status = upstream.status();
    let mut response_headers = upstream.headers().clone();
    remove_hop_by_hop_headers(&mut response_headers);
    let mut response = Response::new(Body::from_stream(upstream.bytes_stream()));
    *response.status_mut() = status;
    *response.headers_mut() = response_headers;

    tracing::info!(
        method = %parts.method,
        path,
        %status,
        elapsed_ms = started.elapsed().as_millis(),
        "forwarded Cursor backend request"
    );
    Ok(response)
}

pub async fn forward_buffered(
    proxy: &CursorProxy,
    request: Request<Body>,
) -> Result<BufferedResponse> {
    let (parts, body) = request.into_parts();
    let path = parts
        .uri
        .path_and_query()
        .map_or("/", |value| value.as_str());
    let url = destination::upstream_url(&parts.headers, &proxy.upstream, path)?;
    let mut headers = parts.headers;
    headers.remove(UPSTREAM_URL_HEADER);
    headers.remove(header::HOST);
    remove_hop_by_hop_headers(&mut headers);
    headers.insert(
        "connect-accept-encoding",
        axum::http::HeaderValue::from_static("identity"),
    );
    headers.insert(
        header::ACCEPT_ENCODING,
        axum::http::HeaderValue::from_static("identity"),
    );
    let body = to_bytes(body, BUFFERED_REQUEST_LIMIT)
        .await
        .map_err(|error| crate::Error::Protocol(format!("cannot read request body: {error}")))?;
    let upstream = proxy
        .client()
        .await?
        .request(parts.method, url)
        .headers(headers)
        .body(body)
        .send()
        .await?;
    let status = upstream.status();
    let mut headers = upstream.headers().clone();
    remove_hop_by_hop_headers(&mut headers);
    let body = upstream.bytes().await?;
    Ok(BufferedResponse {
        status,
        headers,
        body,
    })
}

fn remove_hop_by_hop_headers(headers: &mut axum::http::HeaderMap) {
    let connection_headers = headers
        .get(header::CONNECTION)
        .and_then(|value| value.to_str().ok())
        .map(|value| {
            value
                .split(',')
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    for name in connection_headers {
        headers.remove(name);
    }
    for name in [
        header::CONNECTION,
        header::PROXY_AUTHENTICATE,
        header::PROXY_AUTHORIZATION,
        header::TE,
        header::TRAILER,
        header::TRANSFER_ENCODING,
        header::UPGRADE,
    ] {
        headers.remove(name);
    }
    headers.remove("keep-alive");
}

#[cfg(test)]
#[path = "../../tests/unit/api/cursor/proxy_header.rs"]
mod header_tests;
