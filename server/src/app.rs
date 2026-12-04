//! Assembles server dependencies and starts the application services.
use std::{
    fs,
    future::IntoFuture,
    net::SocketAddr,
    path::{Path, PathBuf},
    process,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex as StdMutex,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

use crate::{
    api,
    config::{Config, ConsoleSource},
    control,
    cursor::transport::TransportRegistry,
    lease::DatabaseLease,
    local_app::CursorHarness,
    local_loop::{
        agent_tools, bridge::Bridge, inference::InferenceService, LocalLoop,
        Options as LocalLoopOptions,
    },
    plugin::{PluginRegistry, PluginRuntime},
    provider::ProviderRouter,
    store::Store,
    Error, Result,
};

/// Process-lifecycle service discovery consumed by `support/cursor-cli`.
/// Keep the filename and JSON fields in sync with `launcher.cjs`.
const RUNTIME_DISCOVERY_FILE: &str = "service.runtime.json";

#[derive(serde::Serialize)]
struct RuntimeDiscoveryRecord {
    pid: u32,
    port: u16,
    started_at_ms: u64,
}

/// The single published runtime location for this App's bound service port.
/// It is not a saved setting: startup replaces stale content and `Drop` removes it.
struct RuntimeDiscovery {
    path: PathBuf,
    published: bool,
}

impl RuntimeDiscovery {
    fn at(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join(RUNTIME_DISCOVERY_FILE),
            published: false,
        }
    }

    fn remove_stale(&self) -> Result<()> {
        match fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    fn publish(&mut self, address: SocketAddr) -> Result<()> {
        let record = RuntimeDiscoveryRecord {
            pid: process::id(),
            port: address.port(),
            started_at_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|elapsed| elapsed.as_millis() as u64)
                .unwrap_or(0),
        };
        let temporary = self
            .path
            .with_file_name(format!(".{RUNTIME_DISCOVERY_FILE}.{}.tmp", process::id()));
        fs::write(&temporary, serde_json::to_vec(&record)?)?;
        if let Err(error) = crate::fs::replace_file(&temporary, &self.path) {
            let _ = fs::remove_file(&temporary);
            return Err(error.into());
        }
        self.published = true;
        Ok(())
    }
}

impl Drop for RuntimeDiscovery {
    fn drop(&mut self) {
        if !self.published {
            return;
        }
        if let Err(error) = fs::remove_file(&self.path) {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(
                    %error,
                    path = %self.path.display(),
                    "failed to remove service runtime discovery file"
                );
            }
        }
    }
}

/// Ties the process endpoint registration to this App instance. If an App is
/// dropped before serving starts, its owner slot is cleared. `serve_on`
/// disarms the guard before its first await: an abort must leave the owner for
/// `shutdown_process` to resume, and normal completion clears it explicitly.
struct ProcessOwnerGuard {
    id: Option<u64>,
    armed: AtomicBool,
    plugins: PluginRegistry,
    quota_refresh: StdMutex<Option<tokio::task::JoinHandle<()>>>,
}

impl ProcessOwnerGuard {
    fn new(
        id: Option<u64>,
        plugins: PluginRegistry,
        quota_refresh: tokio::task::JoinHandle<()>,
    ) -> Self {
        Self {
            id,
            armed: AtomicBool::new(id.is_some()),
            plugins,
            quota_refresh: StdMutex::new(Some(quota_refresh)),
        }
    }

    fn id(&self) -> Option<u64> {
        self.id
    }

    fn disarm(&self) {
        self.armed.store(false, Ordering::Release);
    }

    fn stop_quota_refresh(&self) {
        if let Some(task) = self
            .quota_refresh
            .lock()
            .expect("quota refresh lock poisoned")
            .take()
        {
            task.abort();
        }
        self.plugins.kill_workers_for_drop();
    }

    fn clear(&self) {
        self.stop_quota_refresh();
        if let Some(id) = self.id {
            PluginRegistry::clear_process_owner(id);
        }
        self.disarm();
    }
}

impl Drop for ProcessOwnerGuard {
    fn drop(&mut self) {
        self.stop_quota_refresh();
        if !self.armed.load(Ordering::Acquire) {
            return;
        }
        let Some(id) = self.id else {
            return;
        };
        // Drop cannot await and must not block the runtime. If a complete
        // settlement holds the lock, it owns the owner decision: leave the slot
        // registered (fail-closed) instead of clearing it outside that settlement.
        if let Ok(_settlement) = PROCESS_SETTLEMENT.try_lock() {
            PluginRegistry::clear_process_owner(id);
        }
    }
}

pub struct App {
    config: Config,
    router: axum::Router,
    registry: TransportRegistry,
    harness: CursorHarness,
    /// 本 App 的插件入口;shutdown 时显式 stop-all,不能只靠字段 Drop。
    plugins: PluginRegistry,
    /// 本 App 的进程终点 owner;正常收尾/启动失败/未开始 serve 即 Drop 时清除。
    plugin_owner: ProcessOwnerGuard,
    store: Store,
    runtime_discovery: RuntimeDiscovery,
    /// Lazy Node lifecycle; no child exists until the first Local request.
    local_loop: LocalLoop,
    /// 数据库文件的进程级独占 lease；server 存活期间持有，并且最后释放。
    _lease: DatabaseLease,
}

impl App {
    pub async fn new(mut config: Config) -> Result<Self> {
        // 一个进程只有一个实例数据根；数据库必须是它的直接子文件。校验放在
        // lease、discovery 清理、Store 创建/迁移之前，失败不留下锁、空库或清理副作用。
        let data_dir = crate::config::managed_data_dir()?;
        crate::config::validate_database_in_root(&config.database_url, &data_dir)?;
        // 离线维护与第二个 server 实例必须在打开数据库前被同一个 OS lease 拒绝。
        let lease = DatabaseLease::acquire(&config.database_url)?;
        let runtime_discovery = RuntimeDiscovery::at(&data_dir);
        runtime_discovery.remove_stale()?;
        crate::deno::preflight().map_err(Error::Config)?;
        let store = Store::connect(&config.database_url).await?;
        // 崩溃恢复：provider-only Calls 的 running 行收敛为 interrupted；会话内容
        // 由 Node host store 持有，旧 runtime 状态不再恢复。
        let recovered = store.recover_llm_calls_interrupted().await?;
        if recovered > 0 {
            tracing::info!(recovered, "marked interrupted provider calls on startup");
        }
        let worktrees = crate::worktree::WorktreeManager::from_store(store.clone())?;
        let recovered_worktrees = worktrees.reconcile_startup().await?;
        if recovered_worktrees.active_cleared > 0
            || recovered_worktrees.removed > 0
            || recovered_worktrees.kept > 0
        {
            tracing::info!(
                active_cleared = recovered_worktrees.active_cleared,
                removed = recovered_worktrees.removed,
                kept = recovered_worktrees.kept,
                unverified = recovered_worktrees.unverified.len(),
                "reconciled best-of-n worktrees on startup"
            );
        }
        for unverified in &recovered_worktrees.unverified {
            tracing::warn!(worktree = %unverified, "worktree ownership retained but unverified");
        }
        if config.use_persisted_ports {
            config.apply_persisted_service_port(store.port_settings().await?.service_port);
        }
        let plugin_runtime = PluginRuntime::managed()?;
        let plugins = PluginRegistry::managed(
            store.clone(),
            plugin_runtime.clone(),
            config.app_version.clone(),
        )?;
        let clients = crate::network::NetworkClients::new(store.clone());
        let access_token =
            control::AccessToken::resolve(&store, config.access_token.clone()).await?;
        if !config.listen_addr.ip().is_loopback() {
            tracing::info!(
                %config.listen_addr,
                token = %access_token.current(),
                "non-loopback bind; remote clients must present this access token"
            );
        }
        let provider = std::sync::Arc::new(ProviderRouter::new(
            store.clone(),
            plugins.clone(),
            clients.clone(),
            config.provider_request_timeout,
            config.provider_stream_idle_timeout,
        ));
        let fixed_service_port = config.fixed_service_port();
        let local_loop = LocalLoop::new(LocalLoopOptions::new(
            data_dir.clone(),
            config.local_loop_assets(),
        ));
        let inference = std::sync::Arc::new(InferenceService::new(store.clone(), provider.clone()));
        let bridge = Bridge::new(
            local_loop.clone(),
            "byok".into(),
            inference,
            agent_tools::managed(store.clone()),
        );
        let registry = TransportRegistry::new(
            store.clone(),
            Some(plugins.clone()),
            bridge,
            provider.clone(),
        );
        let control = control::ControlService::new(
            store.clone(),
            provider,
            plugin_runtime,
            plugins.clone(),
            clients.clone(),
            access_token,
            fixed_service_port,
        )?;
        let harness = control.cursor_harness().clone();
        let mut router = api::router(registry.clone(), clients, control.access_token().clone())?;
        router = match &config.console {
            Some(ConsoleSource::Directory(directory)) => {
                router.merge(control::web_router(control.clone(), directory))
            }
            Some(ConsoleSource::Proxy(target)) => {
                router.merge(control::proxy_web_router(control.clone(), target.clone()))
            }
            None => router.merge(control::api_router(control.clone())),
        };
        // Only a fully constructed App hands its registry to the process
        // endpoint. A live owner is never replaced; quota refresh starts last.
        let quota_refresh = plugins.start_quota_refresh();
        let plugin_owner = ProcessOwnerGuard::new(
            plugins.register_process_owner(),
            plugins.clone(),
            quota_refresh,
        );
        Ok(Self {
            router,
            registry,
            harness,
            plugins,
            plugin_owner,
            store,
            config,
            runtime_discovery,
            local_loop,
            _lease: lease,
        })
    }

    pub fn merge_router(mut self, router: axum::Router) -> Self {
        self.router = self.router.merge(router);
        self
    }

    pub async fn bind(&self) -> Result<TcpListener> {
        match bind_service_listener(&self.config).await {
            Ok(listener) => Ok(listener),
            Err(error) => {
                // Every host (standalone serve and desktop setup) gets the same
                // startup-failure cleanup, including quota workers started before bind.
                self.abort_startup().await;
                Err(error)
            }
        }
    }

    pub fn harness(&self) -> CursorHarness {
        self.harness.clone()
    }

    pub fn store(&self) -> Store {
        self.store.clone()
    }

    /// The lazy local-loop owner used by the target transport.
    pub fn local_loop(&self) -> &LocalLoop {
        &self.local_loop
    }

    /// Cleans the dependencies started by `App::new` when `serve_on` cannot
    /// begin serving. The normal path uses the same explicit shutdown calls.
    async fn abort_startup(&self) {
        // Disarm before the first await: if cleanup panics, App Drop must not
        // clear the process owner that the endpoint needs for a retry.
        self.plugin_owner.disarm();
        if let Err(error) = self.harness.disable().await {
            tracing::warn!(%error, "failed to disable Cursor harness after startup error");
        }
        if let Err(error) = self.registry.shutdown().await {
            tracing::warn!(%error, "failed to close transport after startup error");
        }
        if let Err(error) = self.local_loop.shutdown().await {
            tracing::warn!(%error, "failed to stop the local-loop Node after startup error");
        }
        // Startup cleanup is a complete settlement: publish stop/reap errors
        // before releasing the owner so a later endpoint reports them once.
        {
            let _settlement = PROCESS_SETTLEMENT.lock().await;
            let carried = settlement_failure_pending();
            let stopped = self.plugins.shutdown().await;
            let stopped_ok = stopped.is_ok();
            if let Err(error) = stopped {
                tracing::error!(%error, "failed to stop plugin workers after startup error");
                record_settlement_failure("plugin stop", error);
            }
            let reaped = crate::plugin::finish_reaps().await;
            let reaped_ok = reaped.is_ok();
            if let Err(error) = reaped {
                tracing::error!(%error, "plugin reap deadline was exceeded after startup error");
                record_settlement_failure("plugin reap", error);
            }
            if stopped_ok && reaped_ok && !carried {
                self.release_plugin_owner();
            } else {
                tracing::error!("startup plugin cleanup failed; retaining the process owner");
            }
        }
    }

    fn release_plugin_owner(&self) {
        self.plugin_owner.clear();
    }

    /// Runs the standalone process lifecycle. Ownership starts only after a
    /// successful bind, so a failed attempt cannot stop another App's plugins.
    /// Reusable hosts use `serve_on` and call `shutdown_process` at process exit.
    pub async fn serve(self) -> Result<()> {
        let listener = self.bind().await?;
        let shutdown = CancellationToken::new();
        let server_shutdown = shutdown.clone();
        let server = tokio::spawn(async move {
            // A returned error or panic must wake the process owner as well.
            let _finished = server_shutdown.clone().drop_guard();
            self.serve_on(listener, server_shutdown).await
        });
        tokio::select! {
            () = shutdown_signal() => {
                tracing::info!("shutdown signal received; cancelling active runs");
            }
            () = shutdown.cancelled() => {}
        }
        shutdown_process(server, shutdown).await
    }

    pub async fn serve_on(
        mut self,
        listener: TcpListener,
        shutdown: CancellationToken,
    ) -> Result<()> {
        let address = match listener.local_addr() {
            Ok(address) => address,
            Err(error) => {
                self.abort_startup().await;
                return Err(error.into());
            }
        };
        // From here on an abort must leave the owner for shutdown_process.
        self.plugin_owner.disarm();
        self.harness.set_backend_addr(address);
        if let Err(error) = self.harness.restore_on_startup().await {
            self.abort_startup().await;
            return Err(error);
        }
        if let Err(error) = self.runtime_discovery.publish(address) {
            self.abort_startup().await;
            return Err(error);
        }
        tracing::info!(%address, "cursor server listening");
        let plugin_owner = self.plugin_owner.id();
        let registry = self.registry;
        let harness = self.harness;
        let plugins = self.plugins;
        let local_loop = self.local_loop;
        let http_shutdown = CancellationToken::new();
        let graceful = http_shutdown.clone();
        let server = axum::serve(
            listener,
            self.router
                .into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            graceful.cancelled().await;
        })
        .into_future();
        tokio::pin!(server);

        let mut stopped = tokio::select! {
            result = &mut server => Some(result),
            () = shutdown.cancelled() => None,
        };
        shutdown.cancel();
        // Tool cancellation still needs the HTTP/proxy path for Exec aborts and
        // client acknowledgements. Poll the listener until runtime drain ends.
        let drain = async {
            let transport = registry.shutdown().await;
            let runtime = local_loop
                .shutdown()
                .await
                .map_err(|error| Error::Io(std::io::Error::other(error.to_string())));
            transport.and(runtime)
        };
        tokio::pin!(drain);
        let local_loop_result = if stopped.is_some() {
            drain.await
        } else {
            tokio::select! {
                result = &mut drain => result,
                result = &mut server => {
                    stopped = Some(result);
                    drain.await
                }
            }
        };
        http_shutdown.cancel();
        if let Err(error) = harness.disable().await {
            tracing::warn!(%error, "failed to disable Cursor harness after runtime drain");
        }
        // A complete settlement owns stop-all, final reaps, and the owner
        // clear together. A concurrent success must not clear the slot while
        // this settlement can still report a failure.
        {
            let _settlement = PROCESS_SETTLEMENT.lock().await;
            // A cancelled settlement can leave a failure owed to its caller:
            // report it once here and do not clear the owner.
            let carried = settlement_failure_pending();
            let plugins_result = plugins.shutdown().await;
            let plugins_ok = plugins_result.is_ok();
            if let Err(error) = plugins_result {
                tracing::error!(%error, "failed to stop plugin workers");
                record_settlement_failure("plugin stop", error);
            }
            // Final process-level owner for plugin children that missed the normal
            // reap deadline. This is an awaited join, never a detached reaper.
            let reaps_result = crate::plugin::finish_reaps().await;
            let reaps_ok = reaps_result.is_ok();
            if let Err(error) = reaps_result {
                tracing::error!(%error, "plugin worker reap deadline was exceeded");
                record_settlement_failure("plugin reap", error);
            }
            // Release the process slot only after stop-all and final reaps
            // succeeded and no earlier failure is still owed.
            if plugins_ok && reaps_ok && !carried {
                if let Some(id) = plugin_owner {
                    PluginRegistry::clear_process_owner(id);
                }
            } else {
                tracing::error!("plugin cleanup failed; retaining the process owner for retry");
            }
        }
        let server_result = match stopped {
            Some(result) => result.map_err(Error::from),
            None => {
                // The settlement above already published any stop/reap failure; an
                // abort inside this await leaves them for the next settlement.
                match tokio::time::timeout(Duration::from_secs(10), &mut server).await {
                    Ok(result) => result.map_err(Error::from),
                    Err(_) => {
                        tracing::warn!("graceful shutdown timed out; forcing server close");
                        Ok(())
                    }
                }
            }
        };
        // Report the published failures last; an abort during the server await
        // leaves them in the slot for the next complete settlement.
        let mut results = vec![("server", server_result), ("local-loop", local_loop_result)];
        results.extend(
            take_settlement_failures()
                .into_iter()
                .map(|(label, error)| (label, Err::<(), Error>(error))),
        );
        // The server's own failure wins; plugin shutdown failure is still
        // returned when the server stopped successfully.
        merge_results(results)
    }
}

/// Keep a single error's concrete variant/message, but do not hide other
/// cleanup failures behind the first one.
fn merge_results(results: Vec<(&'static str, Result<()>)>) -> Result<()> {
    let mut errors = Vec::new();
    for (label, result) in results {
        if let Err(error) = result {
            errors.push((label, error));
        }
    }
    match errors.len() {
        0 => Ok(()),
        1 => Err(errors.pop().expect("one cleanup error").1),
        _ => Err(Error::Io(std::io::Error::other(
            errors
                .into_iter()
                .map(|(label, error)| format!("{label}: {error}"))
                .collect::<Vec<_>>()
                .join("; "),
        ))),
    }
}

/// A complete plugin settlement is process-wide: stop-all, final reaps, and
/// the owner clear. Serializing it means a success cannot clear the owner while
/// another settlement is still returning its failure.
static PROCESS_SETTLEMENT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Test-only probe for the plugin-settlement gate. `serve_on` must close the
/// local loop before it takes this gate and release the database lease last.
#[cfg(test)]
pub(crate) fn settlement_gate() -> &'static tokio::sync::Mutex<()> {
    &PROCESS_SETTLEMENT
}

/// Stop/reap failures a complete settlement observed but has not returned yet.
/// Publishing here first means the next settlement reports the same failure once
/// instead of returning `Ok` and clearing the owner.
static SETTLEMENT_FAILURES: StdMutex<Vec<(&'static str, Error)>> = StdMutex::new(Vec::new());

fn record_settlement_failure(label: &'static str, error: Error) {
    SETTLEMENT_FAILURES
        .lock()
        .expect("plugin settlement failures")
        .push((label, error));
}

fn settlement_failure_pending() -> bool {
    !SETTLEMENT_FAILURES
        .lock()
        .expect("plugin settlement failures")
        .is_empty()
}

fn take_settlement_failures() -> Vec<(&'static str, Error)> {
    std::mem::take(
        &mut *SETTLEMENT_FAILURES
            .lock()
            .expect("plugin settlement failures"),
    )
}

/// Test-only one-shot hold after a settlement observed a failure but before it
/// returns; makes the concurrent-success window deterministic.
#[cfg(test)]
static HOLD_FAILED_SETTLEMENT: AtomicBool = AtomicBool::new(false);
#[cfg(test)]
static FAILED_SETTLEMENT_ENTERED: tokio::sync::Notify = tokio::sync::Notify::const_new();
#[cfg(test)]
static FAILED_SETTLEMENT_RELEASE: tokio::sync::Notify = tokio::sync::Notify::const_new();

#[cfg(test)]
fn hold_next_failed_settlement() {
    HOLD_FAILED_SETTLEMENT.store(true, Ordering::Release);
}

#[cfg(test)]
async fn await_failed_settlement_hold() {
    if !HOLD_FAILED_SETTLEMENT.swap(false, Ordering::AcqRel) {
        return;
    }
    FAILED_SETTLEMENT_ENTERED.notify_one();
    FAILED_SETTLEMENT_RELEASE.notified().await;
}

/// Final shutdown for the single process owner, never a per-App or proxy stop.
/// Owns and joins the server task, then stops process plugin workers and awaits
/// final reaps. Transport descendants require their owners' shutdown/join API.
pub async fn shutdown_process(
    server: tokio::task::JoinHandle<Result<()>>,
    shutdown: CancellationToken,
) -> Result<()> {
    shutdown_process_with_grace(server, shutdown, Duration::from_secs(30)).await
}

/// `grace` is the serving task's cleanup budget. Tests use a short value to
/// exercise the abort path deterministically; production always uses 30s.
pub(crate) async fn shutdown_process_with_grace(
    server: tokio::task::JoinHandle<Result<()>>,
    shutdown: CancellationToken,
    grace: Duration,
) -> Result<()> {
    shutdown.cancel();
    let server = join_server(server, grace).await;
    // Only after the serving task returned or was aborted can the worker
    // table be quiescent. Peek the owner inside the settlement lock so a
    // concurrent shutdown cannot clear the same slot first.
    {
        let _settlement = PROCESS_SETTLEMENT.lock().await;
        // A settlement cancelled after observing a stop/reap error left it in
        // this slot. Report it once here instead of clearing the owner with Ok.
        let carried = settlement_failure_pending();
        // The process endpoint borrows this App's worker table. `join_server`
        // aborts the serving task, which may have been interrupted inside its own
        // stop-all; the same registry lets this owner resume it.
        let owner = PluginRegistry::process_owner();
        let plugins = match &owner {
            Some((_, plugins)) => plugins.shutdown().await,
            None => Ok(()),
        };
        let plugins_ok = plugins.is_ok();
        if let Err(error) = plugins {
            tracing::error!(%error, "failed to stop plugin workers at process shutdown");
            record_settlement_failure("plugin stop", error);
        }
        let plugin_reaps = crate::plugin::finish_reaps().await;
        let reaps_ok = plugin_reaps.is_ok();
        if let Err(error) = plugin_reaps {
            tracing::error!(
                %error,
                "plugin worker reap deadline was exceeded at process shutdown"
            );
            record_settlement_failure("plugin reap", error);
        }
        let cleanup_ok = plugins_ok && reaps_ok && !carried;
        #[cfg(test)]
        if !cleanup_ok {
            await_failed_settlement_hold().await;
        }
        if cleanup_ok {
            if let Some((id, _)) = owner {
                PluginRegistry::clear_process_owner(id);
            }
        } else {
            tracing::error!("plugin cleanup failed; retaining the process owner for retry");
        }
    }
    // No await after this point: a cancelled settlement keeps the published
    // failures for the next complete settlement to report once.
    let mut results = vec![("server", server)];
    results.extend(
        take_settlement_failures()
            .into_iter()
            .map(|(label, error)| (label, Err::<(), Error>(error))),
    );
    merge_results(results)
}

async fn join_server(
    mut server: tokio::task::JoinHandle<Result<()>>,
    grace: Duration,
) -> Result<()> {
    match tokio::time::timeout(grace, &mut server).await {
        Ok(result) => result.map_err(|error| Error::Io(std::io::Error::other(error)))?,
        Err(_) => {
            tracing::error!("server cleanup exceeded grace period; aborting and joining owned task; registry descendants are not proven joined");
            server.abort();
            // Cancellation of this owned Tokio task is observed before return.
            // This is not permission to claim its detached descendants joined.
            let _ = server.await;
            Err(Error::Io(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "server cleanup timed out; owned task aborted and joined",
            )))
        }
    }
}

async fn bind_service_listener(config: &Config) -> Result<TcpListener> {
    TcpListener::bind(config.listen_addr)
        .await
        .map_err(|error| config.service_bind_error(error))
}

#[cfg(all(test, unix))]
#[path = "tests/unit/app_lifecycle.rs"]
mod lifecycle_tests;

#[cfg(all(test, unix))]
#[path = "tests/unit/app_cache_init.rs"]
mod cache_init_tests;

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut signal) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            signal.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = terminate => {} }
}
