//! Cursor takeover: CA trust, proxy and settings lifecycle, account state, and Remote SSH.
mod account;
mod ca;
pub mod cursor_cleanup;
mod process;
mod proxy;
mod remote_ssh;
mod settings;

use std::{
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, Weak},
    time::Duration,
};

use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use tokio::{sync::Mutex, task::JoinHandle, time::Instant};

use crate::{
    store::{ProxySettings, ProxySettingsInput, Store, TabMode, TabSettings},
    Error, Result,
};

use self::{ca::CaManager, proxy::ProxyRuntime};
pub(crate) use remote_ssh::DirectSshRemoteGit;

use axum::http::{header, HeaderMap};

/// The account identity used for one Cursor request.
///
/// Local mock is the default. Official identity is selected only by an explicit,
/// non-empty bearer token that is not the injected local token. A missing,
/// empty, malformed, or local token never guesses an official source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CursorIdentity {
    LocalMock,
    Official,
}

pub(crate) fn cursor_identity(headers: &HeaderMap) -> CursorIdentity {
    let Some(token) = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
    else {
        return CursorIdentity::LocalMock;
    };
    if token.is_empty() || token.trim() != token || account::is_local_cursor_token(token) {
        return CursorIdentity::LocalMock;
    }
    CursorIdentity::Official
}

#[cfg(test)]
pub(crate) fn local_cursor_authorization() -> String {
    format!("Bearer {}", account::local_token().unwrap())
}

fn integration_prerequisites_ready(ca: &CaState, backend_ready: bool) -> bool {
    matches!(ca, CaState::Ready) && backend_ready
}

fn should_terminate_cursor(explicit: bool, settings_applied: bool) -> bool {
    explicit && !settings_applied
}

fn integration_state(proxy_running: bool, settings_applied: bool) -> IntegrationState {
    match (proxy_running, settings_applied) {
        (false, false) => IntegrationState::Disabled,
        (true, true) => IntegrationState::Enabled,
        _ => IntegrationState::Degraded,
    }
}

/// Host forms that resolve to this machine's loopback listener but are not
/// recognized by the literal loopback check in `network::reject_self_proxy`.
/// The returned value is only a comparison copy; persisted settings keep the
/// user's original address.
fn canonical_loopback_ip(address: std::net::IpAddr) -> Option<&'static str> {
    match address {
        std::net::IpAddr::V4(ip) if ip.is_loopback() || ip.is_unspecified() => Some("127.0.0.1"),
        std::net::IpAddr::V6(ip) if ip.is_loopback() || ip.is_unspecified() => Some("[::1]"),
        std::net::IpAddr::V6(ip) => ip
            .to_ipv4_mapped()
            .filter(|ip| ip.is_loopback() || ip.is_unspecified())
            .map(|_| "127.0.0.1"),
        _ => None,
    }
}

fn canonical_self_target(address: &str) -> String {
    let Ok(mut url) = url::Url::parse(address) else {
        return address.into();
    };
    let replacement = match url.host() {
        Some(url::Host::Domain(host)) => {
            let host = host.trim_end_matches('.');
            let lower = host.to_ascii_lowercase();
            if lower == "localhost" || lower.ends_with(".localhost") {
                Some("127.0.0.1")
            } else {
                host.parse::<std::net::IpAddr>()
                    .ok()
                    .and_then(canonical_loopback_ip)
            }
        }
        Some(url::Host::Ipv4(ip)) => canonical_loopback_ip(std::net::IpAddr::V4(ip)),
        Some(url::Host::Ipv6(ip)) => canonical_loopback_ip(std::net::IpAddr::V6(ip)),
        None => None,
    };
    let Some(host) = replacement else {
        return address.into();
    };
    if url.set_host(Some(host)).is_err() {
        return address.into();
    }
    url.to_string()
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaState {
    Missing,
    Untrusted,
    Ready,
    Invalid,
    /// The status observation failed; `ca_error` contains the actual cause.
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IntegrationState {
    Disabled,
    Enabled,
    Degraded,
}

#[derive(Clone, Debug, Serialize)]
pub struct CursorHarnessStatus {
    pub platform: &'static str,
    pub ca: CaState,
    pub ca_error: Option<String>,
    pub backup_error: Option<String>,
    pub managed_residue: bool,
    pub settings_error: Option<String>,
    pub integration: IntegrationState,
    pub settings_applied: bool,
    pub proxy_url: Option<String>,
    pub ca_install_command: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
pub struct SetEnabled {
    pub enabled: bool,
}

#[derive(Clone)]
pub struct CursorHarness {
    inner: Arc<Inner>,
}

struct Inner {
    store: Store,
    ca: CaManager,
    ca_initialization: Mutex<()>,
    lifecycle: Mutex<()>,
    settings_maintenance: parking_lot::Mutex<Option<JoinHandle<()>>>,
    remote_ssh_dir: PathBuf,
    #[cfg(any(test, feature = "test-support"))]
    settings_path: Option<PathBuf>,
    #[cfg(any(test, feature = "test-support"))]
    account_state_db_path: Option<PathBuf>,
    backend_addr: RwLock<Option<SocketAddr>>,
    tab_mode: Arc<RwLock<TabMode>>,
    proxy: Mutex<ProxyRuntime>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        if let Some(task) = self.settings_maintenance.get_mut().take() {
            task.abort();
        }
    }
}

const SETTINGS_CHECK_PERIOD: Duration = Duration::from_secs(60);

// Every cleanup is evaluated before this function is called; report all failures.
fn cleanup_result(results: impl IntoIterator<Item = (&'static str, Result<()>)>) -> Result<()> {
    let mut errors = Vec::new();
    for (action, result) in results {
        if let Err(error) = result {
            tracing::warn!(action, %error, "Cursor integration cleanup failed");
            errors.push(format!("{action}: {error}"));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(Error::Store(format!(
            "Cursor integration cleanup incomplete: {}",
            errors.join("; ")
        )))
    }
}

async fn maintain_http_transport(inner: Weak<Inner>) {
    let mut ticks = tokio::time::interval_at(
        Instant::now() + SETTINGS_CHECK_PERIOD,
        SETTINGS_CHECK_PERIOD,
    );
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        ticks.tick().await;
        let result = {
            let Some(inner) = inner.upgrade() else {
                break;
            };
            CursorHarness { inner }.maintenance_tick().await
        };
        match result {
            Some(Ok(true)) => tracing::info!("restored Cursor HTTP/1.1 transport settings"),
            Some(Ok(false)) => {}
            Some(Err(error)) => {
                tracing::warn!(%error, "failed to maintain Cursor HTTP/1.1 transport settings");
            }
            None => break,
        }
    }
}

impl CursorHarness {
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn with_settings_path(mut self, path: PathBuf) -> Self {
        Arc::get_mut(&mut self.inner).unwrap().settings_path = Some(path);
        self
    }

    fn cursor_settings_path(&self) -> Result<PathBuf> {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(path) = &self.inner.settings_path {
            return Ok(path.clone());
        }
        settings::path()
    }

    fn account_state_db_path(&self) -> Result<PathBuf> {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(path) = &self.inner.account_state_db_path {
            return Ok(path.clone());
        }
        account::state_db_path()
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn account_state_db_path_for_test(&self) -> PathBuf {
        self.inner
            .account_state_db_path
            .clone()
            .expect("test construction injects an isolated Cursor account DB")
    }

    async fn maintenance_tick(&self) -> Option<Result<bool>> {
        let _lifecycle = self.inner.lifecycle.lock().await;
        let proxy = self.inner.proxy.lock().await;
        if !proxy.running() {
            return None;
        }
        Some(
            self.cursor_settings_path()
                .and_then(|path| remote_ssh::maintain_transport(&path, &self.inner.remote_ssh_dir)),
        )
    }

    fn start_settings_maintenance(&self) {
        let mut task = self.inner.settings_maintenance.lock();
        if task.as_ref().is_some_and(|task| !task.is_finished()) {
            return;
        }
        *task = Some(tokio::spawn(maintain_http_transport(Arc::downgrade(
            &self.inner,
        ))));
    }

    fn stop_settings_maintenance(&self) {
        if let Some(task) = self.inner.settings_maintenance.lock().take() {
            task.abort();
        }
    }

    pub fn new(store: Store) -> Result<Self> {
        Ok(Self::at(store, crate::config::managed_data_dir()?))
    }

    pub(crate) fn at(store: Store, data_dir: PathBuf) -> Self {
        Self {
            inner: Arc::new(Inner {
                store,
                ca: CaManager::at(data_dir.join("ca")),
                ca_initialization: Mutex::new(()),
                lifecycle: Mutex::new(()),
                settings_maintenance: parking_lot::Mutex::new(None),
                remote_ssh_dir: data_dir.join(remote_ssh::DIRECTORY_NAME),
                #[cfg(any(test, feature = "test-support"))]
                settings_path: None,
                #[cfg(any(test, feature = "test-support"))]
                account_state_db_path: Some(data_dir.join("cursor-state.vscdb")),
                backend_addr: RwLock::new(None),
                tab_mode: Arc::new(RwLock::new(TabMode::default())),
                proxy: Mutex::new(ProxyRuntime::default()),
            }),
        }
    }

    pub fn set_backend_addr(&self, addr: SocketAddr) {
        *self.inner.backend_addr.write() = Some(addr);
    }

    pub async fn proxy_port(&self) -> Option<u16> {
        self.inner.proxy.lock().await.port()
    }

    pub async fn cleanup_stale_settings(&self) -> Result<()> {
        let _lifecycle = self.inner.lifecycle.lock().await;
        self.cleanup_stale_settings_locked().await
    }

    async fn cleanup_stale_settings_locked(&self) -> Result<()> {
        if self.inner.proxy.lock().await.running() {
            return Ok(());
        }
        let path = self.cursor_settings_path()?;
        let values = match settings::read_at(&path) {
            Ok(values) => values,
            Err(error) => {
                // Unreadable or malformed settings must not abort desktop
                // startup; the managed residue stays for the next launch.
                tracing::warn!(
                    %error,
                    "cannot read Cursor settings during startup cleanup; retrying on next launch"
                );
                return Ok(());
            }
        };
        let managed_proxy = settings::managed_proxy_values(&values);
        let managed_ssh = remote_ssh::settings_managed(&values, &self.inner.remote_ssh_dir);
        if !managed_proxy && !managed_ssh && !remote_ssh::has_backup(&self.inner.remote_ssh_dir) {
            return Ok(());
        }
        self.stop_settings_maintenance();
        self.inner.proxy.lock().await.stop().await;
        // Clear while the stale managed settings/backup still establish ownership.
        self.clear_cached_server_config_best_effort().await;
        if let Err(error) = remote_ssh::disable(&path, &self.inner.remote_ssh_dir) {
            tracing::warn!(
                action = "clean stale Cursor integration settings",
                %error,
                "startup cleanup will retry on next launch"
            );
        }
        Ok(())
    }

    fn settings_applied(&self, proxy_url: &str) -> Result<bool> {
        let values = settings::read_at(&self.cursor_settings_path()?)?;
        Ok(
            remote_ssh::proxy_settings_match(&values, &self.inner.remote_ssh_dir, proxy_url)
                && settings::proxy_values_match(&values, proxy_url),
        )
    }

    /// Observes the integration without starting or stopping it.
    pub async fn status(&self) -> Result<CursorHarnessStatus> {
        let (ca, ca_error) = match self.inner.ca.state() {
            Ok(ca) => (ca, None),
            Err(error) => (CaState::Error, Some(error.to_string())),
        };
        let backup_error = remote_ssh::backup_error(&self.inner.remote_ssh_dir);
        let backup_residue =
            remote_ssh::has_backup(&self.inner.remote_ssh_dir) || backup_error.is_some();
        let proxy = self.inner.proxy.lock().await;
        let proxy_url = proxy.url();
        let settings = self.cursor_settings_path().and_then(|path| {
            settings::read_at(&path).map_err(|error| {
                Error::Config(format!("read Cursor settings {}: {error}", path.display()))
            })
        });
        let (settings_applied, managed_residue, settings_error) = match settings {
            Ok(values) => {
                let applied = proxy_url.as_deref().is_some_and(|url| {
                    remote_ssh::proxy_settings_match(&values, &self.inner.remote_ssh_dir, url)
                        && settings::proxy_values_match(&values, url)
                });
                let residue = backup_residue
                    || settings::managed_proxy_values(&values)
                    || remote_ssh::settings_managed(&values, &self.inner.remote_ssh_dir);
                (applied, residue, None)
            }
            Err(error) => {
                let mut message = error.to_string();
                if backup_residue {
                    message.push_str(&format!(
                        "; integration backup path: {}. Manually repair the settings file, then refresh status; disable restores exact originals only from a valid backup; unreadable settings will not be overwritten",
                        self.inner.remote_ssh_dir.join("cursor-settings-backup.json").display(),
                    ));
                }
                (false, backup_residue, Some(message))
            }
        };
        let integration = if settings_error.is_some()
            || matches!(ca, CaState::Invalid | CaState::Error)
            || backup_error.is_some()
            || (!proxy.running() && managed_residue)
        {
            IntegrationState::Degraded
        } else {
            integration_state(proxy.running(), settings_applied)
        };
        Ok(CursorHarnessStatus {
            platform: std::env::consts::OS,
            ca,
            ca_error,
            backup_error,
            managed_residue,
            settings_error,
            integration,
            settings_applied,
            proxy_url,
            ca_install_command: self.inner.ca.install_command(),
        })
    }

    /// Restores the integration once the server has established its backend address.
    /// A configured proxy port that cannot bind is fatal; other restore errors
    /// remain degraded and do not take the local server down.
    pub async fn restore_on_startup(&self) -> Result<()> {
        let _lifecycle = self.inner.lifecycle.lock().await;
        if let Err(error) = self.cleanup_stale_settings_locked().await {
            tracing::warn!(%error, "startup integration cleanup needs manual repair");
        }
        let ca = match self.inner.ca.state() {
            Ok(ca) => ca,
            Err(error) => {
                tracing::warn!(%error, "failed to read CA state during startup");
                return Ok(());
            }
        };
        let restore = match self.inner.store.cursor_takeover_enabled().await {
            Ok(restore) => restore,
            Err(error) => {
                tracing::warn!(%error, "failed to read Cursor integration preference during startup");
                return Ok(());
            }
        };
        if restore && integration_prerequisites_ready(&ca, self.inner.backend_addr.read().is_some())
        {
            let listener = if self.inner.proxy.lock().await.running() {
                None
            } else {
                let requested_port = match self.inner.store.port_settings().await {
                    Ok(settings) => settings.proxy_port,
                    Err(error) => {
                        tracing::warn!(%error, "failed to restore Cursor harness during startup");
                        return Ok(());
                    }
                };
                // Startup fails directly from the real bind result; all later
                // restore errors retain their existing degraded behavior.
                match proxy::bind_proxy_listener(requested_port).await {
                    Ok(listener) => Some(listener),
                    Err(error) => return Err(error),
                }
            };
            if let Err(error) = self.enable_locked(false, listener).await {
                tracing::warn!(%error, "failed to restore Cursor harness during startup");
            }
        }
        Ok(())
    }

    pub async fn initialize_ca(&self) -> Result<CursorHarnessStatus> {
        let _lifecycle = self.inner.lifecycle.lock().await;
        let _initialization = self.inner.ca_initialization.lock().await;
        let manager = self.inner.ca.clone();
        tokio::task::spawn_blocking(move || manager.initialize_local())
            .await
            .map_err(|error| Error::Store(format!("CA initialization task failed: {error}")))??;
        self.status().await
    }

    pub async fn rebuild_ca(&self, confirmed: bool) -> Result<CursorHarnessStatus> {
        let _lifecycle = self.inner.lifecycle.lock().await;
        if !confirmed {
            return Err(Error::Config(
                "CA rebuild requires explicit confirmation".into(),
            ));
        }
        if self.inner.proxy.lock().await.running() {
            return Err(Error::Config(
                "disable Cursor integration before rebuilding its CA".into(),
            ));
        }
        let _initialization = self.inner.ca_initialization.lock().await;
        let manager = self.inner.ca.clone();
        tokio::task::spawn_blocking(move || manager.rebuild(confirmed))
            .await
            .map_err(|error| Error::Store(format!("CA rebuild task failed: {error}")))??;
        self.status().await
    }

    pub async fn set_enabled(&self, enabled: bool) -> Result<CursorHarnessStatus> {
        let _lifecycle = self.inner.lifecycle.lock().await;
        if enabled {
            self.enable_locked(true, None).await?;
            self.inner.store.set_cursor_takeover_enabled(true).await?;
        } else {
            let cleanup = self.disable_locked().await;
            // The user's explicit off choice must survive a cleanup error and restart.
            // Server shutdown calls disable(), which deliberately preserves this preference.
            let preference = self.inner.store.set_cursor_takeover_enabled(false).await;
            cleanup_result([
                ("disable takeover", cleanup),
                ("save disabled preference", preference),
            ])?;
        }
        self.status().await
    }

    pub async fn set_proxy_settings(&self, settings: ProxySettingsInput) -> Result<ProxySettings> {
        let _lifecycle = self.inner.lifecycle.lock().await;
        if settings.mode.is_custom() {
            self.reject_self_target(&settings.address, self.inner.proxy.lock().await.port())?;
        }
        self.inner.store.set_proxy_settings(settings).await
    }

    pub async fn replace_proxy_settings(
        &self,
        settings: ProxySettingsInput,
    ) -> Result<ProxySettings> {
        let _lifecycle = self.inner.lifecycle.lock().await;
        if settings.mode.is_custom() {
            self.reject_self_target(&settings.address, self.inner.proxy.lock().await.port())?;
        }
        self.inner.store.replace_proxy_settings(settings).await
    }

    pub async fn set_tab_settings(&self, settings: TabSettings) -> Result<TabSettings> {
        let _lifecycle = self.inner.lifecycle.lock().await;
        if let Some(url) = settings.service_url() {
            self.reject_self_target(url, self.inner.proxy.lock().await.port())?;
        }
        let saved = self.inner.store.set_tab_settings(settings).await?;
        *self.inner.tab_mode.write() = saved.mode;
        Ok(saved)
    }

    async fn enable_locked(
        &self,
        explicit: bool,
        listener: Option<tokio::net::TcpListener>,
    ) -> Result<()> {
        let mut proxy = self.inner.proxy.lock().await;
        if let Some(url) = proxy.url() {
            let path = self.cursor_settings_path()?;
            let values = settings::read_at(&path)?;
            if remote_ssh::proxy_settings_match(&values, &self.inner.remote_ssh_dir, &url) {
                // An already-running integration only needs its mutable transport values fixed.
                remote_ssh::maintain_transport(&path, &self.inner.remote_ssh_dir)?;
                self.start_settings_maintenance();
                return Ok(());
            }
        }
        if !matches!(self.inner.ca.state()?, CaState::Ready) {
            return Err(Error::Config(
                "initialize and trust the CA before enabling Cursor".into(),
            ));
        }
        let backend_addr = self
            .inner
            .backend_addr
            .read()
            .ok_or_else(|| Error::Config("desktop management server is not ready".into()))?;
        let settings_applied = proxy
            .url()
            .as_deref()
            .map(|url| self.settings_applied(url))
            .transpose()?
            .unwrap_or(false);
        if should_terminate_cursor(explicit, settings_applied) {
            process::terminate_cursor().await?;
        }
        if proxy.running() {
            if let (Some(url), Some(port), Some(remote_sync)) =
                (proxy.url(), proxy.port(), proxy.remote_sync())
            {
                self.apply_cursor_configuration(&url, port, &remote_sync)
                    .await?;
            }
            self.start_settings_maintenance();
            return Ok(());
        }
        // A failed proxy task must not leave its maintenance loop attached to a restart.
        self.start_proxy_locked(&mut proxy, backend_addr, listener)
            .await
    }

    /// Starts the proxy on the configured port. `proxy_port=0` lets the OS
    /// choose this run's address; the actual port is applied to Cursor's
    /// settings but never written back to the user's saved port.
    async fn start_proxy_locked(
        &self,
        proxy: &mut ProxyRuntime,
        backend_addr: SocketAddr,
        listener: Option<tokio::net::TcpListener>,
    ) -> Result<()> {
        self.stop_settings_maintenance();
        let ca = self.inner.ca.load()?;
        let remote_sync = remote_ssh::RemoteSyncServer::new()?;
        *self.inner.tab_mode.write() = self.inner.store.tab_settings().await?.mode;
        let (url, actual_port) = match listener {
            Some(listener) => {
                proxy
                    .start_with_listener(
                        backend_addr,
                        ca,
                        listener,
                        self.inner.tab_mode.clone(),
                        remote_sync.clone(),
                    )
                    .await?
            }
            None => {
                let requested_port = self.inner.store.port_settings().await?.proxy_port;
                proxy
                    .start(
                        backend_addr,
                        ca,
                        requested_port,
                        self.inner.tab_mode.clone(),
                        remote_sync.clone(),
                    )
                    .await?
            }
        };
        if let Err(error) = self.validate_proxy_targets(actual_port).await {
            proxy.stop().await;
            return Err(error);
        }
        if let Err(error) = self
            .apply_cursor_configuration(&url, actual_port, &remote_sync)
            .await
        {
            proxy.stop().await;
            return Err(error);
        }
        self.start_settings_maintenance();
        Ok(())
    }

    fn reject_self_target(&self, address: &str, proxy_port: Option<u16>) -> Result<()> {
        let address = canonical_self_target(address);
        let backend_port = self.inner.backend_addr.read().map(|address| address.port());
        for port in proxy_port.into_iter().chain(backend_port) {
            crate::network::reject_self_proxy(&address, port)?;
        }
        Ok(())
    }

    async fn validate_proxy_targets(&self, actual_port: u16) -> Result<()> {
        let outbound = self.inner.store.proxy_settings().await?;
        if outbound.mode.is_custom() {
            self.reject_self_target(&outbound.address, Some(actual_port))?;
        }
        if let Some(url) = self.inner.store.tab_settings().await?.service_url() {
            self.reject_self_target(url, Some(actual_port))?;
        }
        Ok(())
    }

    async fn clear_cached_server_config_best_effort(&self) {
        let clear_cache = match self.account_state_db_path() {
            Ok(path) => account::clear_cached_server_config_at(&path).await,
            Err(error) => Err(error),
        };
        // Cache invalidation is best-effort: a locked or unavailable DB must
        // not undo runtime/settings cleanup or make startup/disable fail.
        if let Err(error) = clear_cache {
            tracing::warn!(%error, "failed to clear Cursor cached server config");
        }
    }

    pub async fn disable(&self) -> Result<()> {
        let _lifecycle = self.inner.lifecycle.lock().await;
        self.disable_locked().await
    }

    async fn disable_locked(&self) -> Result<()> {
        self.stop_settings_maintenance();
        let mut proxy = self.inner.proxy.lock().await;
        let proxy_was_running = proxy.running();
        // Stop runtime resources before any fallible filesystem cleanup.
        proxy.stop().await;
        drop(proxy);
        let path = self.cursor_settings_path()?;
        // Capture ownership before settings restoration removes the evidence.
        // The takeover preference defaults to true for startup restoration; it
        // is not proof that this instance ever touched Cursor's account DB.
        let takeover_evidence = proxy_was_running
            || remote_ssh::has_backup(&self.inner.remote_ssh_dir)
            || settings::read_at(&path).is_ok_and(|values| {
                settings::managed_proxy_values(&values)
                    || remote_ssh::settings_managed(&values, &self.inner.remote_ssh_dir)
            });
        let restore = remote_ssh::disable(&path, &self.inner.remote_ssh_dir);
        if takeover_evidence {
            self.clear_cached_server_config_best_effort().await;
        }
        restore
    }

    async fn apply_cursor_configuration(
        &self,
        proxy_url: &str,
        proxy_port: u16,
        remote_sync: &remote_ssh::RemoteSyncServer,
    ) -> Result<()> {
        account::ensure_local_account_at(&self.account_state_db_path()?).await?;
        remote_ssh::enable(
            &self.cursor_settings_path()?,
            &self.inner.remote_ssh_dir,
            proxy_url,
            proxy_port,
            remote_sync,
        )
    }
}

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn enable_remote_ssh_for_test(
    settings_path: &std::path::Path,
    remote_ssh_dir: &std::path::Path,
    proxy_url: &str,
    proxy_port: u16,
    skills_root: &std::path::Path,
) -> Result<()> {
    let remote_sync =
        remote_ssh::RemoteSyncServer::at(skills_root.to_path_buf(), "test-skill-token");
    remote_ssh::enable(
        settings_path,
        remote_ssh_dir,
        proxy_url,
        proxy_port,
        &remote_sync,
    )
}

#[cfg(test)]
#[path = "../tests/unit/local_app/settings_recovery.rs"]
mod settings_recovery_tests;

#[cfg(test)]
#[path = "../tests/unit/local_app/self_target.rs"]
mod self_target_tests;

#[cfg(test)]
#[path = "../tests/unit/local_app/port_allocation.rs"]
mod port_allocation_tests;

#[cfg(test)]
#[path = "../tests/unit/local_app/mod.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/unit/local_app/identity.rs"]
mod identity_tests;

#[cfg(test)]
#[path = "../tests/unit/local_app/settings.rs"]
mod settings_tests;
