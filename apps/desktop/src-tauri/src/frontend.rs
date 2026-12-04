//! Serves Tauri's embedded frontend assets through the local HTTP server.

use axum::{
    body::Body,
    extract::State,
    http::{header, HeaderValue, Response, StatusCode, Uri},
    routing::get,
    Router,
};
use cursor_server::store::{DesktopSettings, Store};
use tauri::AppHandle;

#[derive(Clone)]
struct FrontendState {
    app: AppHandle,
    store: Store,
}

pub(crate) fn router(app: AppHandle, store: Store) -> Router {
    Router::new()
        .route("/__byok-api__/", get(asset))
        .route("/__byok-api__/{*path}", get(asset))
        .with_state(FrontendState { app, store })
}

async fn asset(State(state): State<FrontendState>, uri: Uri) -> Response<Body> {
    let path = uri
        .path()
        .strip_prefix("/__byok-api__/")
        .filter(|path| !path.is_empty())
        .unwrap_or("index.html");
    let Some(asset) = state.app.asset_resolver().get(path.to_string()) else {
        return Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(Body::empty())
            .expect("static not-found response");
    };
    let index = path == "index.html";
    let bytes = if index {
        let settings = state.store.desktop_settings().await.unwrap_or_default();
        inject_startup_preferences(&asset.bytes, &settings)
    } else {
        asset.bytes
    };
    let mut response = Response::new(Body::from(bytes));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&asset.mime_type)
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    if let Some(csp) = asset.csp_header.and_then(|value| value.parse().ok()) {
        response
            .headers_mut()
            .insert(header::CONTENT_SECURITY_POLICY, csp);
    }
    if index {
        // The document embeds the current theme and locale preference.
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    response
}

/// Replaces the startup preference placeholders before any page script runs.
/// IndexedDB/localStorage are not used: the values come straight from SQLite.
fn inject_startup_preferences(html: &[u8], settings: &DesktopSettings) -> Vec<u8> {
    let Ok(html) = std::str::from_utf8(html) else {
        return html.to_vec();
    };
    let theme = if settings.theme == "default-light" {
        "default-light"
    } else {
        "default-dark"
    };
    let locale = match settings.locale.as_str() {
        "zh-CN" => "zh-CN",
        "en-US" => "en-US",
        _ => "system",
    };
    html.replace("__BYOK_THEME__", theme)
        .replace("__BYOK_LOCALE__", locale)
        .into_bytes()
}

#[cfg(test)]
mod tests {
    use super::inject_startup_preferences;
    use cursor_server::store::DesktopSettings;

    fn html() -> &'static [u8] {
        br#"<meta name="byok-theme" content="__BYOK_THEME__" /><meta name="byok-locale" content="__BYOK_LOCALE__" />"#
    }

    #[test]
    fn startup_preferences_replace_the_placeholders() {
        let settings = DesktopSettings {
            theme: "default-light".into(),
            locale: "zh-CN".into(),
            ..DesktopSettings::default()
        };

        assert_eq!(
            String::from_utf8(inject_startup_preferences(html(), &settings)).unwrap(),
            r#"<meta name="byok-theme" content="default-light" /><meta name="byok-locale" content="zh-CN" />"#
        );
    }

    #[test]
    fn unknown_startup_preferences_fall_back_to_dark_and_system() {
        let settings = DesktopSettings {
            theme: "solarized".into(),
            locale: "fr-FR".into(),
            ..DesktopSettings::default()
        };

        assert_eq!(
            String::from_utf8(inject_startup_preferences(html(), &settings)).unwrap(),
            r#"<meta name="byok-theme" content="default-dark" /><meta name="byok-locale" content="system" />"#
        );
    }
}
