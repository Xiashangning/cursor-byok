use super::*;
use crate::store::{ProxyMode, Store};

#[test]
fn commit_locale_respects_language_lists_quality_and_stable_preference() {
    for (value, expected) in [
        ("zh-TW", CommitPromptLocale::ZhCn),
        ("zh-Hant", CommitPromptLocale::ZhCn),
        ("zh-Hans-CN", CommitPromptLocale::ZhCn),
        ("en-AU;q=0.7, zh-Hant;q=0.9", CommitPromptLocale::ZhCn),
        ("zh-CN, en-US;q=0.8", CommitPromptLocale::ZhCn),
        ("en-US;q=0.3, zh-CN;q=0.9", CommitPromptLocale::ZhCn),
        ("en-US, zh-CN", CommitPromptLocale::EnUs),
        ("zh-CN;q=0, en-US", CommitPromptLocale::EnUs),
        ("fr-FR, zh-CN;q=0.7", CommitPromptLocale::ZhCn),
        ("zh-CN;q=invalid, en-US", CommitPromptLocale::EnUs),
        ("zh-CN;q=NaN, en-US", CommitPromptLocale::EnUs),
        ("zh-CN;q=1.5", CommitPromptLocale::EnUs),
    ] {
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT_LANGUAGE, value.parse().unwrap());
        assert_eq!(requested_commit_locale(&headers), expected, "{value}");
    }
}

#[tokio::test]
async fn commit_prompt_language_varies_the_http_response() {
    let directory = tempfile::tempdir().unwrap();
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    let service = super::super::test_support::service_for(store.clone(), directory.path());
    let mut prompts = Vec::new();
    for language in ["zh-TW", "en-AU"] {
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT_LANGUAGE, language.parse().unwrap());
        let response = get_commit(State(service.clone()), headers).await.unwrap();
        assert_eq!(response.headers()[header::VARY], "Accept-Language");
        let body = axum::body::to_bytes(response.into_body(), 65536)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        prompts.push(value["default_prompt"].as_str().unwrap().to_owned());
    }
    assert!(!prompts[0].is_empty());
    assert_ne!(prompts[0], prompts[1]);
    store.pool().close().await;
}

/// Two labelled HTTP proxies plus a service wired to a temporary data root.
/// Each proxy answers with its label and the `proxy-authorization` header it
/// received, so a response proves which proxy client handled the request.
struct OutboundProxies {
    _root: tempfile::TempDir,
    store: Store,
    service: crate::control::ControlService,
    first: std::net::SocketAddr,
    second: std::net::SocketAddr,
    tasks: [tokio::task::JoinHandle<()>; 2],
}

impl OutboundProxies {
    async fn start() -> Self {
        async fn proxy(label: &'static str) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let router = axum::Router::new().fallback(move |headers: HeaderMap| async move {
                format!(
                    "{label}:{}",
                    headers
                        .get("proxy-authorization")
                        .and_then(|value| value.to_str().ok())
                        .unwrap_or("")
                )
            });
            (
                address,
                tokio::spawn(async move { axum::serve(listener, router).await.unwrap() }),
            )
        }
        let root = tempfile::tempdir().unwrap();
        let store = Store::connect("sqlite::memory:").await.unwrap();
        let (first, first_task) = proxy("A").await;
        let (second, second_task) = proxy("B").await;
        // Seed the first proxy before any client is built: the probe must go
        // through A, so the cache-invalidation test can prove it switched to B.
        store.set_proxy_settings(Self::input(first)).await.unwrap();
        let service = super::super::test_support::service_for(store.clone(), root.path());
        Self {
            _root: root,
            store,
            service,
            first,
            second,
            tasks: [first_task, second_task],
        }
    }

    fn input(address: std::net::SocketAddr) -> ProxySettingsInput {
        ProxySettingsInput {
            mode: ProxyMode::Custom,
            address: format!("http://{address}"),
            ..Default::default()
        }
    }

    async fn probe(&self) -> String {
        self.service
            .clients
            .default_client()
            .await
            .unwrap()
            .get("http://unit.invalid/cache-probe")
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap()
    }

    async fn finish(self) {
        for task in self.tasks {
            task.abort();
            let _ = task.await;
        }
        self.store.pool().close().await;
    }
}

#[tokio::test]
async fn replacing_proxy_settings_invalidates_the_cached_client() {
    let proxies = OutboundProxies::start().await;
    assert_eq!(proxies.probe().await, "A:");

    let saved = proxies
        .service
        .replace_proxy_settings(ProxySettingsInput {
            mode: ProxyMode::Custom,
            address: format!("http://{}", proxies.second),
            auth_enabled: true,
            username: "new".into(),
            password: Some("pass".into()),
        })
        .await
        .unwrap();

    assert_eq!(saved.address, format!("http://{}", proxies.second));
    assert_eq!(saved.username, "new");
    assert_eq!(
        proxies.probe().await,
        "B:Basic bmV3OnBhc3M=",
        "the cached client must be rebuilt from the replaced settings"
    );
    proxies.finish().await;
}

#[tokio::test]
async fn complete_proxy_replacement_requires_an_explicit_password_when_authentication_is_enabled() {
    let proxies = OutboundProxies::start().await;
    let before = proxies.store.proxy_settings().await.unwrap();

    let error = proxies
        .service
        .replace_proxy_settings(ProxySettingsInput {
            mode: ProxyMode::Custom,
            address: format!("http://{}", proxies.second),
            auth_enabled: true,
            username: "new".into(),
            password: None,
        })
        .await
        .unwrap_err();

    assert_eq!(
        error.to_string(),
        "configuration error: complete proxy replacement requires an explicit password when authentication is enabled"
    );
    assert_eq!(proxies.store.proxy_settings().await.unwrap(), before);
    proxies.finish().await;
}

#[tokio::test]
async fn proxy_settings_pointing_at_the_local_proxy_are_rejected_and_leave_the_saved_row_unchanged()
{
    let proxies = OutboundProxies::start().await;
    let saved = proxies
        .service
        .replace_proxy_settings(OutboundProxies::input(proxies.first))
        .await
        .unwrap();
    // The backend address is the second proxy, so an outbound proxy pointing at
    // it would loop back into this process.
    proxies
        .service
        .cursor_harness()
        .set_backend_addr(proxies.second);

    let error = proxies
        .service
        .replace_proxy_settings(OutboundProxies::input(proxies.second))
        .await
        .unwrap_err();

    assert_eq!(
        error.to_string(),
        "configuration error: proxy address cannot point to the Cursor BYOK local proxy"
    );
    assert_eq!(proxies.store.proxy_settings().await.unwrap(), saved);
    assert!(proxies
        .service
        .cursor_harness()
        .proxy_port()
        .await
        .is_none());
    proxies.finish().await;
}
