//! Owns reusable outbound HTTP clients configured from persisted proxy settings.

use std::{
    hash::{Hash, Hasher},
    sync::Arc,
    time::{Duration, Instant},
};

use tokio::sync::RwLock;

use crate::{
    store::{ProxySettingsSecret, Store},
    Error, Result,
};

const LOCAL_NO_PROXY: &str = "localhost,127.0.0.0/8,::1";

/// Cached clients re-check the effective proxy configuration on this interval.
/// reqwest freezes the OS system proxy at build time, so a running process never
/// notices a toggle; comparing a cheap fingerprint rebuilds stale clients within
/// seconds instead of waiting for the next restart.
const FINGERPRINT_CHECK_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Clone)]
pub struct NetworkClients {
    store: Store,
    cache: Arc<RwLock<ClientCache>>,
}

#[derive(Default)]
struct ClientCache {
    default: Option<reqwest::Client>,
    cursor: Option<reqwest::Client>,
    provider: Option<(Duration, reqwest::Client)>,
    /// Fingerprint of the proxy configuration the cached clients were built
    /// with, and when the fingerprint was last recomputed.
    fingerprint: Option<(u64, Instant)>,
}

impl NetworkClients {
    pub fn new(store: Store) -> Self {
        Self {
            store,
            cache: Arc::new(RwLock::new(ClientCache::default())),
        }
    }

    pub async fn default_client(&self) -> Result<reqwest::Client> {
        self.invalidate_if_proxy_changed().await;
        if let Some(client) = self.cache.read().await.default.clone() {
            return Ok(client);
        }
        let mut cache = self.cache.write().await;
        if let Some(client) = cache.default.clone() {
            return Ok(client);
        }
        let client = client_builder(&self.store).await?.build()?;
        cache.default = Some(client.clone());
        Ok(client)
    }

    pub async fn cursor_client(&self) -> Result<reqwest::Client> {
        self.invalidate_if_proxy_changed().await;
        if let Some(client) = self.cache.read().await.cursor.clone() {
            return Ok(client);
        }
        let mut cache = self.cache.write().await;
        if let Some(client) = cache.cursor.clone() {
            return Ok(client);
        }
        let client = client_builder(&self.store)
            .await?
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        cache.cursor = Some(client.clone());
        Ok(client)
    }

    pub async fn provider_client(&self, timeout: Duration) -> Result<reqwest::Client> {
        self.invalidate_if_proxy_changed().await;
        if let Some((_, client)) = self
            .cache
            .read()
            .await
            .provider
            .as_ref()
            .filter(|(cached_timeout, _)| *cached_timeout == timeout)
        {
            return Ok(client.clone());
        }
        let mut cache = self.cache.write().await;
        if let Some((_, client)) = cache
            .provider
            .as_ref()
            .filter(|(cached_timeout, _)| *cached_timeout == timeout)
        {
            return Ok(client.clone());
        }
        let client = client_builder(&self.store)
            .await?
            .timeout(timeout)
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        cache.provider = Some((timeout, client.clone()));
        Ok(client)
    }

    pub async fn invalidate(&self) {
        *self.cache.write().await = ClientCache::default();
    }

    /// Drops cached clients when the effective proxy configuration changed
    /// since they were built. Rate-limited to one fingerprint computation per
    /// `FINGERPRINT_CHECK_INTERVAL`; fingerprint read failures keep the
    /// current cache rather than flushing it spuriously.
    async fn invalidate_if_proxy_changed(&self) {
        {
            let cache = self.cache.read().await;
            if let Some((_, checked_at)) = cache.fingerprint {
                if checked_at.elapsed() < FINGERPRINT_CHECK_INTERVAL {
                    return;
                }
            }
        }
        let Some(fingerprint) = proxy_fingerprint(&self.store).await else {
            return;
        };
        let mut cache = self.cache.write().await;
        match cache.fingerprint {
            Some((cached, _)) if cached == fingerprint => {
                cache.fingerprint = Some((fingerprint, Instant::now()));
            }
            previous => {
                if previous.is_some() {
                    tracing::info!("proxy configuration changed; rebuilding cached HTTP clients");
                }
                *cache = ClientCache {
                    fingerprint: Some((fingerprint, Instant::now())),
                    ..ClientCache::default()
                };
            }
        }
    }
}

/// Hashes everything that influences how outbound clients route requests:
/// the persisted custom proxy settings and, on macOS, the live system proxy
/// (the same HTTP/HTTPS entries hyper-util's `Matcher::from_system` freezes
/// into each reqwest client at build time).
async fn proxy_fingerprint(store: &Store) -> Option<u64> {
    let settings = store.proxy_settings_secret().await.ok()?;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    settings.mode.is_custom().hash(&mut hasher);
    if settings.mode.is_custom() {
        settings.address.hash(&mut hasher);
        settings.auth_enabled.hash(&mut hasher);
        settings.username.hash(&mut hasher);
        settings.password.hash(&mut hasher);
    }
    #[cfg(target_os = "macos")]
    macos::hash_system_proxy(&mut hasher);
    Some(hasher.finish())
}

#[cfg(target_os = "macos")]
mod macos {
    use std::hash::Hasher;

    use system_configuration::core_foundation::base::CFType;
    use system_configuration::core_foundation::dictionary::CFDictionary;
    use system_configuration::core_foundation::number::CFNumber;
    use system_configuration::core_foundation::string::{CFString, CFStringRef};
    use system_configuration::dynamic_store::SCDynamicStoreBuilder;
    use system_configuration::sys::schema_definitions::{
        kSCPropNetProxiesHTTPEnable, kSCPropNetProxiesHTTPPort, kSCPropNetProxiesHTTPProxy,
        kSCPropNetProxiesHTTPSEnable, kSCPropNetProxiesHTTPSPort, kSCPropNetProxiesHTTPSProxy,
    };

    pub fn hash_system_proxy(hasher: &mut impl Hasher) {
        let Some(store) = SCDynamicStoreBuilder::new("cursor-byok").build() else {
            return;
        };
        let Some(proxies) = store.get_proxies() else {
            return;
        };
        unsafe {
            hash_setting(
                &proxies,
                kSCPropNetProxiesHTTPEnable,
                kSCPropNetProxiesHTTPProxy,
                kSCPropNetProxiesHTTPPort,
                hasher,
            );
            hash_setting(
                &proxies,
                kSCPropNetProxiesHTTPSEnable,
                kSCPropNetProxiesHTTPSProxy,
                kSCPropNetProxiesHTTPSPort,
                hasher,
            );
        }
    }

    fn hash_setting(
        proxies: &CFDictionary<CFString, CFType>,
        enable_key: CFStringRef,
        host_key: CFStringRef,
        port_key: CFStringRef,
        hasher: &mut impl Hasher,
    ) {
        let enabled = proxies
            .find(enable_key)
            .and_then(|flag| flag.downcast::<CFNumber>())
            .and_then(|flag| flag.to_i32())
            .unwrap_or(0);
        hasher.write_i32(enabled);
        if enabled == 1 {
            if let Some(host) = proxies
                .find(host_key)
                .and_then(|host| host.downcast::<CFString>())
            {
                hasher.write(host.to_string().as_bytes());
            }
            if let Some(port) = proxies
                .find(port_key)
                .and_then(|port| port.downcast::<CFNumber>())
                .and_then(|port| port.to_i32())
            {
                hasher.write_i32(port);
            }
        }
    }
}

pub async fn client_builder(store: &Store) -> Result<reqwest::ClientBuilder> {
    let settings = store.proxy_settings_secret().await?;
    // Use the platform TLS stack for compatibility with provider gateways that
    // only offer legacy TLS 1.2 cipher suites unsupported by rustls.
    let mut builder = reqwest::Client::builder().use_native_tls();
    if settings.mode.is_custom() {
        builder = builder.proxy(custom_proxy(&settings)?);
    }
    Ok(builder)
}

pub async fn client(store: &Store) -> Result<reqwest::Client> {
    Ok(client_builder(store).await?.build()?)
}

fn custom_proxy(settings: &ProxySettingsSecret) -> Result<reqwest::Proxy> {
    let mut proxy = reqwest::Proxy::all(&settings.address)?
        .no_proxy(reqwest::NoProxy::from_string(LOCAL_NO_PROXY));
    if settings.auth_enabled {
        proxy = proxy.basic_auth(&settings.username, &settings.password);
    }
    Ok(proxy)
}

pub fn reject_self_proxy(address: &str, local_proxy_port: u16) -> Result<()> {
    if local_proxy_port == 0 {
        return Ok(());
    }
    let url = url::Url::parse(address)
        .map_err(|error| Error::Config(format!("invalid proxy address: {error}")))?;
    if url.port_or_known_default() == Some(local_proxy_port) && url_host_is_loopback(&url) {
        return Err(Error::Config(
            "proxy address cannot point to the Cursor BYOK local proxy".into(),
        ));
    }
    Ok(())
}

fn url_host_is_loopback(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(host)) => {
            host.trim_end_matches('.').eq_ignore_ascii_case("localhost")
        }
        Some(url::Host::Ipv4(address)) => address.is_loopback(),
        Some(url::Host::Ipv6(address)) => address.is_loopback(),
        None => false,
    }
}

#[cfg(test)]
#[path = "tests/unit/network/clients.rs"]
mod tests;
