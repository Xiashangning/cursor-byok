//! Configures the local application proxy.
use std::{net::SocketAddr, sync::Arc};

use hudsucker::{
    certificate_authority::RcgenAuthority,
    hyper::{Method, Request, Response, StatusCode, Uri},
    rustls::crypto::aws_lc_rs,
    Body, HttpContext, HttpHandler, Proxy, RequestOrResponse,
};
use tokio::{net::TcpListener, sync::oneshot, task::JoinHandle};
use tokio_util::sync::CancellationToken;

use parking_lot::RwLock;

use crate::{
    cursor::{
        destination::{is_cursor_host, preserve_upstream_url},
        services::tab::is_tab_path,
    },
    store::TabMode,
    Error, Result,
};

use super::{ca::LoadedCa, remote_ssh::SkillSyncServer};

#[derive(Default)]
pub struct ProxyRuntime {
    url: Option<String>,
    port: Option<u16>,
    stop: Option<oneshot::Sender<()>>,
    shutdown: Option<CancellationToken>,
    task: Option<JoinHandle<()>>,
    skill_sync: Option<SkillSyncServer>,
}

impl ProxyRuntime {
    pub fn running(&self) -> bool {
        self.task.as_ref().is_some_and(|task| !task.is_finished())
    }
    pub fn url(&self) -> Option<String> {
        self.running().then(|| self.url.clone()).flatten()
    }
    pub fn port(&self) -> Option<u16> {
        if self.running() {
            self.port
        } else {
            None
        }
    }

    pub fn skill_sync(&self) -> Option<SkillSyncServer> {
        self.running().then(|| self.skill_sync.clone()).flatten()
    }

    pub async fn start(
        &mut self,
        backend: SocketAddr,
        ca: LoadedCa,
        requested_port: u16,
        tab_mode: Arc<RwLock<TabMode>>,
        skill_sync: SkillSyncServer,
    ) -> Result<(String, u16)> {
        if let Some(url) = self.url() {
            return Ok((url, self.port.unwrap_or_default()));
        }
        let listener = bind_proxy_listener(requested_port).await?;
        self.start_with_listener(backend, ca, listener, tab_mode, skill_sync)
            .await
    }

    pub(super) async fn start_with_listener(
        &mut self,
        backend: SocketAddr,
        ca: LoadedCa,
        listener: TcpListener,
        tab_mode: Arc<RwLock<TabMode>>,
        skill_sync: SkillSyncServer,
    ) -> Result<(String, u16)> {
        if let Some(url) = self.url() {
            return Ok((url, self.port.unwrap_or_default()));
        }
        let address = listener.local_addr()?;
        let (stop, done) = oneshot::channel();
        let shutdown = CancellationToken::new();
        let authority = RcgenAuthority::new(ca.issuer, 1_000, aws_lc_rs::default_provider());
        let proxy = Proxy::builder()
            .with_listener(listener)
            .with_ca(authority)
            .with_rustls_connector(aws_lc_rs::default_provider())
            .with_http_handler(CursorRelay {
                backend,
                tab_mode,
                skill_sync: skill_sync.clone(),
                shutdown: shutdown.clone(),
            })
            .with_graceful_shutdown(async move {
                let _ = done.await;
            })
            .build()
            .map_err(|error| Error::Store(format!("build Cursor proxy: {error}")))?;
        self.stop = Some(stop);
        self.shutdown = Some(shutdown);
        self.url = Some(format!("http://{address}"));
        self.port = Some(address.port());
        self.skill_sync = Some(skill_sync);
        self.task = Some(tokio::spawn(async move {
            if let Err(error) = proxy.start().await {
                tracing::error!(%error, "Cursor proxy stopped unexpectedly");
            }
        }));
        Ok((self.url.clone().unwrap(), address.port()))
    }

    pub async fn stop(&mut self) {
        // Reject new relay work first; hudsucker's shutdown then cancels and
        // waits for accepted connections and every upgraded tunnel.
        if let Some(shutdown) = self.shutdown.take() {
            shutdown.cancel();
        }
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(task) = self.task.take() {
            if let Err(error) = task.await {
                if !error.is_cancelled() {
                    tracing::warn!(%error, "Cursor proxy task failed during shutdown");
                }
            }
        }
        self.url = None;
        self.port = None;
        self.skill_sync = None;
    }
}

const BIND_ERROR_PREFIX: &str = "cannot bind the Cursor proxy";

pub(super) async fn bind_proxy_listener(requested_port: u16) -> Result<TcpListener> {
    let requested = SocketAddr::from(([127, 0, 0, 1], requested_port));
    TcpListener::bind(requested).await.map_err(|error| {
        if requested_port == 0 {
            Error::Config(format!(
                "{BIND_ERROR_PREFIX} listener on {requested} (port 0 asks the OS to choose a free port): {error}"
            ))
        } else {
            Error::Config(format!(
                "{BIND_ERROR_PREFIX} port {requested_port} on {requested}: {error}; change proxy_port in Settings -> Ports (/settings/ports, network_ports.proxy_port) or stop the process using it. The Cursor proxy does not fall back to a random port."
            ))
        }
    })
}

#[derive(Clone)]
struct CursorRelay {
    backend: SocketAddr,
    tab_mode: Arc<RwLock<TabMode>>,
    skill_sync: SkillSyncServer,
    shutdown: CancellationToken,
}

impl CursorRelay {
    fn route_request(&self, mut request: Request<Body>) -> RequestOrResponse {
        if self.shutdown.is_cancelled() {
            return Response::builder()
                .status(StatusCode::SERVICE_UNAVAILABLE)
                .header("connection", "close")
                .body(Body::from("Cursor integration is disabled"))
                .expect("static disabled response")
                .into();
        }
        let original = request.uri().clone();
        // Preserve CONNECT authority for TLS interception. The backend's HTTP
        // forwarder cannot bridge upgraded connections, so keep those upstream.
        if request.method() == Method::CONNECT || request.headers().contains_key("upgrade") {
            return request.into();
        }
        if request.method() == Method::GET {
            if let Some(script) = self.skill_sync.script_for_path(original.path()) {
                let (status, body) = match script {
                    Ok(script) => (StatusCode::OK, script),
                    Err(error) => {
                        tracing::warn!(%error, "failed to prepare user skills for Remote SSH");
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "Cursor BYOK could not prepare the local user skills.\n".into(),
                        )
                    }
                };
                return Response::builder()
                    .status(status)
                    .header("content-type", "text/plain; charset=utf-8")
                    .header("cache-control", "no-store")
                    .body(Body::from(body))
                    .expect("static Remote SSH skill response is valid")
                    .into();
            }
        }
        // Route every Cursor-host request through the local backend instead of
        // letting hudsucker dial the official upstream directly: direct dials
        // hang (~75s) on networks that only allow proxied egress. The backend
        // owns the exact local handler table and forwards its unmatched paths
        // through the configured outbound proxy. TAB Direct stays upstream.
        let route_locally = is_cursor_host(original.host().unwrap_or_default())
            && should_route_locally(original.path(), *self.tab_mode.read());
        if route_locally {
            preserve_upstream_url(request.headers_mut(), &original);
            let path = original
                .path_and_query()
                .map(|value| value.as_str())
                .unwrap_or("/");
            if let Ok(uri) = format!("http://{}{}", self.backend, path).parse::<Uri>() {
                *request.uri_mut() = uri;
            }
        }
        request.into()
    }
}

impl HttpHandler for CursorRelay {
    async fn handle_request(
        &mut self,
        _ctx: &HttpContext,
        request: Request<Body>,
    ) -> RequestOrResponse {
        self.route_request(request)
    }

    async fn should_intercept_connect(
        &mut self,
        _ctx: &HttpContext,
        request: &Request<Body>,
    ) -> bool {
        request
            .uri()
            .authority()
            .is_some_and(|authority| is_cursor_host(authority.host()))
    }

    async fn should_intercept_tls(
        &mut self,
        _ctx: &HttpContext,
        hello: hudsucker::rustls::server::ClientHello<'_>,
    ) -> bool {
        hello.server_name().is_some_and(is_cursor_host)
    }
}

fn should_route_locally(path: &str, tab_mode: TabMode) -> bool {
    !is_tab_path(path) || tab_mode != TabMode::Direct
}

#[cfg(test)]
#[path = "../tests/unit/local_app/proxy_stop.rs"]
mod proxy_stop_tests;

#[cfg(test)]
#[path = "../tests/unit/local_app/proxy.rs"]
mod tests;
