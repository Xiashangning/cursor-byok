use super::*;
use crate::store::{ProxyMode, ProxySettingsInput};
use axum::body::to_bytes;
use tower::ServiceExt;

fn recovery_request(
    route: &str,
    payload: &str,
    peer: Option<&str>,
    host: &str,
    origin: &str,
    bearer: Option<&str>,
) -> Request<Body> {
    let mut request = Request::builder()
        .method("POST")
        .uri(format!("/__byok-api__/api/{route}"))
        .header(header::HOST, host)
        .header(header::ORIGIN, origin)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(bearer) = bearer {
        request = request.header(header::AUTHORIZATION, bearer);
    }
    let mut request = request.body(Body::from(payload.to_owned())).unwrap();
    if let Some(peer) = peer {
        request
            .extensions_mut()
            .insert(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
    }
    request
}

async fn check_recovery_authorization(
    route: &str,
    payload: &str,
    confirmation_error: Option<&str>,
) {
    let root = tempfile::tempdir().unwrap();
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let original = store
        .set_proxy_settings(ProxySettingsInput {
            mode: ProxyMode::Custom,
            address: "http://saved.example:8080".into(),
            auth_enabled: true,
            username: "old".into(),
            password: Some("saved password".into()),
        })
        .await
        .unwrap();
    store.set_cursor_takeover_enabled(true).await.unwrap();
    let ca = root.path().join("ca");
    std::fs::create_dir(&ca).unwrap();
    std::fs::write(ca.join("ca.key"), b"fixture key, never a real CA").unwrap();
    let app = super::super::api_router(super::super::test_support::service_for(
        store.clone(),
        root.path(),
    ));
    // Nonlocal requests never inherit localhost's exemption. A valid Bearer
    // still cannot bypass the browser Origin check.
    for (peer, host, origin, bearer, expected) in [
        (
            Some("192.0.2.1:5000"),
            "console.example",
            "https://console.example",
            None,
            StatusCode::UNAUTHORIZED,
        ),
        (
            Some("192.0.2.1:5000"),
            "console.example",
            "https://console.example",
            Some("Bearer wrong"),
            StatusCode::UNAUTHORIZED,
        ),
        (
            Some("192.0.2.1:5000"),
            "localhost:4000",
            "http://localhost:4000",
            None,
            StatusCode::UNAUTHORIZED,
        ),
        (
            None,
            "localhost:4000",
            "http://localhost:4000",
            None,
            StatusCode::UNAUTHORIZED,
        ),
        (
            Some("127.0.0.1:5000"),
            "evil.example:4000",
            "http://evil.example:4000",
            None,
            StatusCode::FORBIDDEN,
        ),
        (
            Some("127.0.0.1:5000"),
            "localhost:4000",
            "https://evil.example",
            Some("Bearer test"),
            StatusCode::FORBIDDEN,
        ),
        (
            Some("192.0.2.1:5000"),
            "console.example",
            "https://evil.example",
            Some("Bearer test"),
            StatusCode::FORBIDDEN,
        ),
    ] {
        let response = app
            .clone()
            .oneshot(recovery_request(route, payload, peer, host, origin, bearer))
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            expected,
            "{route}: {peer:?} {host} {origin}"
        );
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap();
        assert_eq!(
            body["code"],
            if origin == "https://evil.example" {
                "cross_origin_forbidden"
            } else {
                "unauthenticated"
            }
        );
        assert_eq!(store.proxy_settings().await.unwrap(), original, "{route}");
        assert!(store.cursor_takeover_enabled().await.unwrap());
        assert_eq!(
            std::fs::read(ca.join("ca.key")).unwrap(),
            b"fixture key, never a real CA"
        );
        assert_eq!(std::fs::read_dir(&ca).unwrap().count(), 1);
        assert!(!std::fs::read_dir(root.path()).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("ca.previous-")
        }));
    }
    for (peer, host, origin, bearer) in [
        (
            "127.0.0.1:5000",
            "localhost:4000",
            "http://localhost:4000",
            None,
        ),
        ("[::1]:5000", "[::1]:4000", "http://[::1]:4000", None),
        (
            "192.0.2.1:5000",
            "console.example",
            "https://console.example",
            Some("Bearer test"),
        ),
    ] {
        let response = app
            .clone()
            .oneshot(recovery_request(
                route,
                payload,
                Some(peer),
                host,
                origin,
                bearer,
            ))
            .await
            .unwrap();
        let expected = if confirmation_error.is_some() {
            StatusCode::BAD_REQUEST
        } else {
            StatusCode::OK
        };
        assert_eq!(response.status(), expected, "{route}: {peer} {host}");
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap();
        if let Some(message) = confirmation_error {
            assert_eq!(body["code"], "invalid_argument");
            assert_eq!(body["message"], format!("configuration error: {message}"));
            assert_eq!(store.proxy_settings().await.unwrap(), original);
        } else {
            let saved = store.proxy_settings().await.unwrap();
            assert_eq!(saved.address, "http://replacement.example:8081");
            assert_eq!(saved.username, "new");
            assert!(saved.auth_enabled);
            assert!(
                !saved.has_password,
                "explicit empty password must replace the old secret"
            );
            assert_eq!(serde_json::to_value(saved).unwrap(), body);
        }
        assert!(store.cursor_takeover_enabled().await.unwrap());
        assert_eq!(
            std::fs::read(ca.join("ca.key")).unwrap(),
            b"fixture key, never a real CA"
        );
        assert_eq!(std::fs::read_dir(&ca).unwrap().count(), 1);
    }
    store.pool().close().await;
}

#[tokio::test]
async fn proxy_replace_requires_real_router_authorization_and_keeps_explicit_replace_semantics() {
    check_recovery_authorization(
        "settings/proxy/replace",
        r#"{"mode":"custom","address":"http://replacement.example:8081","auth_enabled":true,"username":"new","password":""}"#,
        None,
    ).await;
}

const SETTINGS_BYTES: &[u8] = b"{\"editor.fontSize\": 14}\n";
const OLD_KEY: &[u8] = b"damaged previous key";
const OLD_CERT: &[u8] = b"damaged previous certificate";

struct CaRebuild {
    root: tempfile::TempDir,
    store: Store,
    harness: crate::local_app::CursorHarness,
    settings_path: std::path::PathBuf,
    body: serde_json::Value,
}

/// Rebuilds a damaged CA pair through the real HTTP router with an explicit
/// confirmation and returns everything the observations below need.
async fn rebuild_damaged_ca_through_router() -> CaRebuild {
    let root = tempfile::tempdir().unwrap();
    let store = Store::connect("sqlite::memory:").await.unwrap();
    store.set_cursor_takeover_enabled(false).await.unwrap();
    let settings_path = root.path().join("settings.json");
    std::fs::write(&settings_path, SETTINGS_BYTES).unwrap();
    let ca = root.path().join("ca");
    std::fs::create_dir(&ca).unwrap();
    std::fs::write(ca.join("ca.key"), OLD_KEY).unwrap();
    std::fs::write(ca.join("ca.crt"), OLD_CERT).unwrap();
    let mut service = super::super::test_support::service_for(store.clone(), root.path());
    service.cursor_harness =
        crate::local_app::CursorHarness::at(store.clone(), root.path().to_path_buf())
            .with_settings_path(settings_path.clone());
    let harness = service.cursor_harness.clone();
    let app = super::super::api_router(service);
    let response = app
        .oneshot(recovery_request(
            "harness/cursor/ca/rebuild",
            r#"{"confirm":true}"#,
            Some("127.0.0.1:5000"),
            "localhost:4000",
            "http://localhost:4000",
            None,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap();
    CaRebuild {
        root,
        store,
        harness,
        settings_path,
        body,
    }
}

#[tokio::test]
async fn confirmed_ca_rebuild_through_real_router_publishes_pair_and_keeps_archive() {
    use x509_parser::prelude::FromDer;

    let CaRebuild {
        root,
        store,
        harness,
        settings_path,
        body,
    } = rebuild_damaged_ca_through_router().await;

    // The rebuild never installs a root and never starts takeover.
    assert_ne!(body["ca"], "trusted");
    // `ca_error` exists exactly when the OS trust observation failed, so the
    // coupling is asserted instead of accepting either outcome for `ca`.
    assert_eq!(
        body["ca"] == "error",
        body["ca_error"]
            .as_str()
            .is_some_and(|error| !error.is_empty()),
        "{body}"
    );
    assert!(body["proxy_url"].is_null());
    assert_eq!(body["settings_applied"], false);
    assert_eq!(body["managed_residue"], false);
    assert!(body["settings_error"].is_null());
    assert!(!store.cursor_takeover_enabled().await.unwrap());
    assert!(harness.proxy_port().await.is_none());
    assert_eq!(std::fs::read(&settings_path).unwrap(), SETTINGS_BYTES);

    let ca = root.path().join("ca");
    let cert_pem = std::fs::read(ca.join("ca.crt")).unwrap();
    let key_pem = std::fs::read_to_string(ca.join("ca.key")).unwrap();
    assert_ne!(cert_pem, OLD_CERT);
    assert_ne!(key_pem.as_bytes(), OLD_KEY);
    let cert_der = pem::parse(cert_pem).unwrap();
    let (_, cert) =
        x509_parser::certificate::X509Certificate::from_der(cert_der.contents()).unwrap();
    let key = rcgen::KeyPair::from_pem(&key_pem).unwrap();
    assert_eq!(
        cert.public_key().subject_public_key.data.as_ref(),
        key.public_key_raw()
    );
    let archives: Vec<_> = std::fs::read_dir(root.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("ca.previous-")
        })
        .collect();
    assert_eq!(archives.len(), 1);
    assert_eq!(std::fs::read(archives[0].join("ca.key")).unwrap(), OLD_KEY);
    assert_eq!(std::fs::read(archives[0].join("ca.crt")).unwrap(), OLD_CERT);
    store.pool().close().await;
}

/// Platform-gated because the strict observation needs the OS trust query to
/// succeed: macOS reads the keychain through `security`, Windows enumerates the
/// root store, and Linux reads the anchor file. On a host where that query
/// itself fails the router reports `error` with a `ca_error`, which the
/// platform-independent test above accepts and couples; this test pins the
/// normal outcome instead of accepting either.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test]
async fn confirmed_ca_rebuild_reports_untrusted_when_the_os_trust_query_is_readable() {
    let rebuild = rebuild_damaged_ca_through_router().await;
    assert_eq!(
        rebuild.body["ca"], "untrusted",
        "a freshly generated CA is never in the OS trust store: {}",
        rebuild.body
    );
    assert!(rebuild.body["ca_error"].is_null());
}

#[tokio::test]
async fn ca_rebuild_requires_real_router_authorization_before_explicit_confirmation() {
    check_recovery_authorization(
        "harness/cursor/ca/rebuild",
        r#"{"confirm":false}"#,
        Some("CA rebuild requires explicit confirmation"),
    )
    .await;
}
