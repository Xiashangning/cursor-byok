//! Core-owned loopback callback transport for plugin OAuth authorization-code flows.
use std::{net::SocketAddr, sync::Arc, time::Duration};

use axum::{
    extract::{Query, State},
    http::{HeaderMap, Uri},
    response::Html,
    routing::get,
    Router,
};
use serde::Deserialize;
use tokio::sync::{oneshot, Mutex};
use tokio_util::sync::CancellationToken;

use crate::{Error, Result};

const CALLBACK_RESPONSE_TIMEOUT: Duration = Duration::from_secs(120);

pub(super) struct CallbackResult {
    pub code: Option<String>,
    pub parameters: serde_json::Map<String, serde_json::Value>,
}

pub(super) struct CallbackRequest {
    pub result: std::result::Result<CallbackResult, String>,
    pub response: oneshot::Sender<CallbackOutcome>,
}

#[derive(Debug)]
pub(super) struct CallbackOutcome {
    pub success: bool,
    pub message: Option<String>,
}

pub(super) struct CallbackHandle {
    pub redirect_uri: String,
    pub receiver: oneshot::Receiver<CallbackRequest>,
    shutdown: CancellationToken,
}

impl Drop for CallbackHandle {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

#[derive(Clone)]
struct CallbackState {
    expected_state: String,
    vendor_parameters: bool,
    plugin_name: String,
    plugin_icon: String,
    resource_name: serde_json::Value,
    sender: Arc<Mutex<Option<oneshot::Sender<CallbackRequest>>>>,
    shutdown: CancellationToken,
}

#[derive(Deserialize)]
struct CallbackStateQuery {
    state: Option<String>,
}

pub(super) async fn bind(
    port: Option<u16>,
    path: &str,
    expected_state: String,
    vendor_parameters: bool,
    plugin_name: String,
    plugin_icon: String,
    resource_name: serde_json::Value,
) -> Result<CallbackHandle> {
    // OAuth callbacks are literal local paths, never route patterns or URLs.
    if !path.starts_with('/')
        || path.starts_with("//")
        || path
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace() || "{}*:?#\\".contains(ch))
    {
        return Err(Error::Config(
            "plugin OAuth callback must be a literal absolute path".into(),
        ));
    }
    let address = SocketAddr::from(([127, 0, 0, 1], port.unwrap_or(0)));
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .map_err(|error| {
            Error::Config(format!(
                "cannot bind plugin OAuth callback at {address}: {error}"
            ))
        })?;
    let local_address = listener.local_addr()?;
    let redirect_uri = format!("http://127.0.0.1:{}{path}", local_address.port());
    let (sender, receiver) = oneshot::channel();
    let shutdown = CancellationToken::new();
    let route = path.to_owned();
    let state = CallbackState {
        expected_state,
        vendor_parameters,
        plugin_name,
        plugin_icon,
        resource_name,
        sender: Arc::new(Mutex::new(Some(sender))),
        shutdown: shutdown.clone(),
    };
    let router = Router::new()
        .route(&route, get(handle_callback))
        .with_state(state);
    let graceful = shutdown.clone();
    tokio::spawn(async move {
        if let Err(error) = axum::serve(listener, router)
            .with_graceful_shutdown(async move { graceful.cancelled().await })
            .await
        {
            tracing::debug!(%error, "plugin OAuth callback server stopped");
        }
    });
    Ok(CallbackHandle {
        redirect_uri,
        receiver,
        shutdown,
    })
}

async fn handle_callback(
    State(state): State<CallbackState>,
    headers: HeaderMap,
    Query(query): Query<CallbackStateQuery>,
    uri: Uri,
) -> Html<String> {
    let locale = callback_locale(&headers);
    if !state.vendor_parameters && query.state.as_deref() != Some(state.expected_state.as_str()) {
        return Html(render_page(
            &state,
            locale,
            false,
            Some(localized(
                locale,
                "授权状态不匹配，请返回应用后重试。",
                "Authorization state did not match. Return to the app and try again.",
            )),
        ));
    }

    // Vendor browser callbacks are in-memory only. They never enter logs or
    // callback pages; only the plugin worker receives these parameters.
    let mut parameters = uri
        .query()
        .map(|query| url::form_urlencoded::parse(query.as_bytes()))
        .into_iter()
        .flatten()
        .filter(|(name, _)| name != "state")
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .fold(serde_json::Map::new(), |mut parameters, (name, value)| {
            match parameters.get_mut(&name) {
                None => {
                    parameters.insert(name, serde_json::Value::String(value));
                }
                Some(existing) if !existing.is_array() => {
                    let previous = std::mem::replace(existing, serde_json::Value::Null);
                    *existing =
                        serde_json::Value::Array(vec![previous, serde_json::Value::String(value)]);
                }
                Some(serde_json::Value::Array(values)) => {
                    values.push(serde_json::Value::String(value));
                }
                Some(_) => unreachable!("array was handled above"),
            }
            parameters
        });
    let result = if state.vendor_parameters {
        Ok(CallbackResult {
            code: None,
            parameters,
        })
    } else {
        match parameters.remove("code").and_then(|code| {
            code.as_str()
                .filter(|code| !code.trim().is_empty())
                .map(str::to_owned)
        }) {
            Some(code) => Ok(CallbackResult {
                code: Some(code),
                parameters,
            }),
            None => {
                let error = parameters
                    .remove("error_description")
                    .or_else(|| parameters.remove("error"))
                    .and_then(|value| value.as_str().map(str::to_owned))
                    .unwrap_or_else(|| {
                        localized(locale, "授权被取消。", "Authorization was cancelled.").to_owned()
                    });
                Err(error)
            }
        }
    };
    let Some(sender) = state.sender.lock().await.take() else {
        return Html(render_page(
            &state,
            locale,
            false,
            Some(localized(
                locale,
                "该授权回调已被使用。",
                "This authorization callback has already been used.",
            )),
        ));
    };
    let (response, completion) = oneshot::channel();
    if sender.send(CallbackRequest { result, response }).is_err() {
        return Html(render_page(
            &state,
            locale,
            false,
            Some(localized(
                locale,
                "授权会话已结束。",
                "The authorization session has ended.",
            )),
        ));
    }

    let outcome = tokio::time::timeout(CALLBACK_RESPONSE_TIMEOUT, completion).await;
    state.shutdown.cancel();
    match outcome {
        Ok(Ok(outcome)) => Html(render_page(
            &state,
            locale,
            outcome.success,
            outcome.message.as_deref(),
        )),
        _ => Html(render_page(
            &state,
            locale,
            false,
            Some(localized(
                locale,
                "添加资源超时，请返回应用后重试。",
                "Adding the resource timed out. Return to the app and try again.",
            )),
        )),
    }
}

fn callback_locale(headers: &HeaderMap) -> &'static str {
    headers
        .get(axum::http::header::ACCEPT_LANGUAGE)
        .and_then(|value| value.to_str().ok())
        .filter(|value| value.to_ascii_lowercase().starts_with("zh"))
        .map(|_| "zh-CN")
        .unwrap_or("en-US")
}

fn localized<'a>(locale: &str, chinese: &'a str, english: &'a str) -> &'a str {
    if locale == "zh-CN" {
        chinese
    } else {
        english
    }
}

fn localized_value(value: &serde_json::Value, locale: &str) -> String {
    value
        .as_str()
        .map(str::to_owned)
        .or_else(|| {
            value
                .get(locale)
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        })
        .or_else(|| {
            value
                .get("en-US")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        })
        .or_else(|| {
            value
                .as_object()?
                .values()
                .find_map(serde_json::Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| localized(locale, "资源", "resource").to_owned())
}

fn escape_html(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn render_page(
    state: &CallbackState,
    locale: &str,
    success: bool,
    message: Option<&str>,
) -> String {
    let plugin_name = escape_html(&state.plugin_name);
    let plugin_icon = escape_html(&state.plugin_icon);
    let resource_name = escape_html(&localized_value(&state.resource_name, locale));
    let title = if success {
        localized(locale, "资源添加成功", "Resource added")
    } else {
        localized(locale, "资源添加失败", "Could not add resource")
    };
    let detail = message.map(escape_html).unwrap_or_else(|| {
        if success {
            localized(
                locale,
                "已为该插件添加资源。",
                "A resource has been added for this plugin.",
            )
            .to_owned()
        } else {
            localized(
                locale,
                "请返回应用后重试。",
                "Return to the app and try again.",
            )
            .to_owned()
        }
    });
    let close = localized(
        locale,
        "您现在可以关闭本页面并返回 Cursor BYOK。",
        "You can now close this page and return to Cursor BYOK.",
    );
    format!(
        r#"<!doctype html>
<html lang="{locale}"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; img-src data:; style-src 'unsafe-inline'">
<title>{title}</title><style>
:root{{color-scheme:light dark}}body{{margin:0;min-height:100vh;display:grid;place-items:center;font:15px system-ui,-apple-system,sans-serif;background:Canvas;color:CanvasText}}main{{width:min(420px,calc(100vw - 48px));text-align:center}}img{{width:56px;height:56px;object-fit:contain}}h1{{font-size:20px;margin:16px 0 6px}}.plugin{{opacity:.72;margin-bottom:24px}}.resource{{font-weight:600;margin:8px 0}}.detail{{opacity:.82;line-height:1.6}}.close{{opacity:.62;margin-top:24px;font-size:13px}}
</style></head><body><main><img src="{plugin_icon}" alt=""><h1>{title}</h1><div class="plugin">{plugin_name}</div><div class="resource">{resource_name}</div><div class="detail">{detail}</div><div class="close">{close}</div></main></body></html>"#
    )
}

#[cfg(test)]
#[path = "../tests/unit/plugin/oauth_callback.rs"]
mod tests;
