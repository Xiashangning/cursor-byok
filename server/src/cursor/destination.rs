//! Owns the trusted destination contract between the local relay and forwarder.

use axum::http::{HeaderMap, Uri};

use crate::Result;

pub(crate) const CURSOR_UPSTREAM: &str = "https://api2.cursor.sh";
pub(crate) const UPSTREAM_URL_HEADER: &str = "x-server-upstream-url";

pub(crate) fn is_cursor_host(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    matches!(host.as_str(), "api2.cursor.sh" | "api3.cursor.sh") || host.ends_with(".cursor.sh")
}

/// Preserves the original Cursor URL before the relay rewrites the request to
/// the loopback backend. The forwarder validates it before using it.
pub(crate) fn preserve_upstream_url(headers: &mut HeaderMap, original: &Uri) {
    if let Ok(value) = original.to_string().parse() {
        headers.insert(UPSTREAM_URL_HEADER, value);
    }
}

/// Reads a relay-provided destination, failing closed unless it identifies a
/// Cursor HTTPS host. Direct backend requests use the configured fallback.
pub(crate) fn upstream_url(headers: &HeaderMap, fallback: &str, path: &str) -> Result<String> {
    let Some(value) = headers.get(UPSTREAM_URL_HEADER) else {
        return Ok(format!("{fallback}{path}"));
    };
    let value = value
        .to_str()
        .map_err(|error| crate::Error::Protocol(format!("invalid upstream URL header: {error}")))?;
    let url = reqwest::Url::parse(value)
        .map_err(|error| crate::Error::Protocol(format!("invalid upstream URL: {error}")))?;
    let host = url.host_str().unwrap_or_default();
    if url.scheme() != "https" || !is_cursor_host(host) {
        return Err(crate::Error::Protocol(
            "upstream URL must target a Cursor HTTPS host".into(),
        ));
    }
    Ok(url.into())
}

#[cfg(test)]
#[path = "../tests/unit/cursor/destination.rs"]
mod tests;
