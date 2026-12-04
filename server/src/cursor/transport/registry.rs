//! Request-id-scoped Local output routes and Official passthrough markers.
//!
//! Terminal Local output remains replayable for 600 seconds, then its route
//! and retained bytes are released. Official markers use the same idle bound.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

use tokio::sync::{Mutex, Notify};
use tokio_util::sync::CancellationToken;

use crate::{
    cursor::{
        protocol::connect::{self, ConnectCode, ConnectStreamError},
        switch::SwitchCoordinator,
        transport::{inbox::ProcessInboxBudget, output::POLL_IDLE_TIMEOUT, TransportHandle},
    },
    local_loop::Bridge,
    plugin::PluginRegistry,
    provider::Provider,
    store::Store,
    Error, Result,
};

#[derive(Clone)]
pub struct TransportRegistry {
    inner: Arc<Inner>,
}

struct Inner {
    store: Store,
    plugins: Option<PluginRegistry>,
    bridge: Bridge,
    provider: Arc<dyn Provider>,
    switches: SwitchCoordinator,
    locals: Mutex<HashMap<String, Arc<TransportHandle>>>,
    official: Mutex<HashMap<String, Arc<OfficialMarker>>>,
    waiters: parking_lot::Mutex<HashMap<String, Vec<Arc<Notify>>>>,
    /// Direct parent and root identity per conversation. Entries survive the
    /// parent's Session lifecycle so an active descendant can still resolve
    /// its root; scoped release belongs with subtree cancellation.
    lineage: parking_lot::Mutex<HashMap<String, SessionLineage>>,
    inbox_budget: Arc<ProcessInboxBudget>,
    retention: Duration,
}

/// Resolved identity of one conversation in the active lineage graph.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SessionLineage {
    pub parent_conversation_id: Option<String>,
    pub root_conversation_id: String,
    pub subagent_kind: Option<String>,
    pub parent_tool_call_id: Option<String>,
    checkpoint_children: HashSet<String>,
}

/// Removes exactly this waiter's notification entry on every return or drop.
/// Other waits for the same request, including later generations, are untouched.
struct RouteWaiter {
    inner: Arc<Inner>,
    request_id: String,
    notify: Arc<Notify>,
}

impl RouteWaiter {
    fn new(inner: &Arc<Inner>, request_id: &str) -> Self {
        let notify = Arc::new(Notify::new());
        inner
            .waiters
            .lock()
            .entry(request_id.to_owned())
            .or_default()
            .push(Arc::clone(&notify));
        Self {
            inner: Arc::clone(inner),
            request_id: request_id.to_owned(),
            notify,
        }
    }
}

impl Drop for RouteWaiter {
    fn drop(&mut self) {
        let mut waiters = self.inner.waiters.lock();
        let remove_request = if let Some(current) = waiters.get_mut(&self.request_id) {
            current.retain(|notify| !Arc::ptr_eq(notify, &self.notify));
            current.is_empty()
        } else {
            false
        };
        if remove_request {
            waiters.remove(&self.request_id);
        }
    }
}

struct OfficialMarker {
    last_activity: parking_lot::Mutex<tokio::time::Instant>,
    active: AtomicUsize,
    cancel: CancellationToken,
    idle: Notify,
}

impl OfficialMarker {
    fn new() -> Self {
        Self {
            last_activity: parking_lot::Mutex::new(tokio::time::Instant::now()),
            active: AtomicUsize::new(0),
            cancel: CancellationToken::new(),
            idle: Notify::new(),
        }
    }

    fn touch(&self) {
        *self.last_activity.lock() = tokio::time::Instant::now();
    }

    fn release(&self) {
        self.active.fetch_sub(1, Ordering::AcqRel);
        self.touch();
        if self.active.load(Ordering::Acquire) == 0 {
            self.idle.notify_waiters();
        }
    }
}

#[derive(Clone)]
pub(crate) struct OfficialActivity {
    _inner: Arc<OfficialActivityInner>,
}

struct OfficialActivityInner {
    marker: Arc<OfficialMarker>,
}

impl Drop for OfficialActivityInner {
    fn drop(&mut self) {
        self.marker.release();
    }
}

#[derive(Clone)]
pub enum TransportRoute {
    Local(Arc<TransportHandle>),
    Official,
    Unknown,
}

impl TransportRegistry {
    pub fn new(
        store: Store,
        plugins: Option<PluginRegistry>,
        bridge: Bridge,
        provider: Arc<dyn Provider>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                store,
                plugins,
                bridge,
                provider,
                switches: SwitchCoordinator::new(),
                locals: Mutex::new(HashMap::new()),
                official: Mutex::new(HashMap::new()),
                waiters: parking_lot::Mutex::new(HashMap::new()),
                lineage: parking_lot::Mutex::new(HashMap::new()),
                inbox_budget: ProcessInboxBudget::new(),
                retention: POLL_IDLE_TIMEOUT,
            }),
        }
    }

    /// Test constructor: a registry with a real bridge facade and no plugin
    /// directory. No Node process starts until a Local turn is dispatched.
    #[cfg(any(test, feature = "test-support"))]
    pub fn test_new(store: Store, provider: Arc<dyn Provider>) -> Self {
        Self::test_new_with_plugins(store, None, provider)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn test_new_with_plugins(
        store: Store,
        plugins: Option<PluginRegistry>,
        provider: Arc<dyn Provider>,
    ) -> Self {
        use crate::local_loop::{
            agent_tools, bridge::Bridge, inference::InferenceService, LocalLoop,
            Options as LocalLoopOptions,
        };
        let data_dir = std::env::temp_dir().join(format!("byok-test-{}", uuid::Uuid::new_v4()));
        let local_loop = LocalLoop::new(LocalLoopOptions::new(
            data_dir,
            crate::local_loop::assets_dir(),
        ));
        let inference = Arc::new(InferenceService::new(store.clone(), provider.clone()));
        let bridge = Bridge::new(
            local_loop,
            "test".into(),
            inference,
            agent_tools::managed(store.clone()),
        );
        Self::new(store, plugins, bridge, provider)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn with_retention(mut self, retention: Duration) -> Self {
        Arc::get_mut(&mut self.inner)
            .expect("retention is configured before cloning the registry")
            .retention = retention;
        self
    }

    pub fn store(&self) -> &Store {
        &self.inner.store
    }

    pub fn plugins(&self) -> Option<&PluginRegistry> {
        self.inner.plugins.as_ref()
    }

    pub fn provider(&self) -> Arc<dyn Provider> {
        Arc::clone(&self.inner.provider)
    }

    pub fn bridge(&self) -> &Bridge {
        &self.inner.bridge
    }

    pub fn switches(&self) -> &SwitchCoordinator {
        &self.inner.switches
    }

    /// Registers this conversation's direct parent and derives its root from
    /// the parent's recorded lineage. A parent not seen in this process is the
    /// only available lineage evidence and is therefore treated as the root.
    pub(crate) fn record_lineage(
        &self,
        conversation_id: &str,
        parent_conversation_id: Option<&str>,
    ) -> Result<SessionLineage> {
        let mut lineage = self.inner.lineage.lock();
        let requested_parent = parent_conversation_id.map(str::to_owned);
        if let Some(existing) = lineage.get(conversation_id) {
            if existing.parent_conversation_id != requested_parent {
                return Err(Error::Protocol(format!(
                    "conversation-identity-inconsistent: conversation {conversation_id} was already registered with parent {:?}, not {:?}",
                    existing.parent_conversation_id, requested_parent
                )));
            }
            return Ok(existing.clone());
        }
        let root_conversation_id = match parent_conversation_id {
            None => conversation_id.to_owned(),
            Some(parent) => lineage
                .get(parent)
                .map(|record| record.root_conversation_id.clone())
                .unwrap_or_else(|| parent.to_owned()),
        };
        let record = SessionLineage {
            parent_conversation_id: requested_parent,
            root_conversation_id,
            subagent_kind: None,
            parent_tool_call_id: None,
            checkpoint_children: HashSet::new(),
        };
        lineage.insert(conversation_id.to_owned(), record.clone());
        Ok(record)
    }

    pub(crate) fn lineage(&self, conversation_id: &str) -> Option<SessionLineage> {
        self.inner.lineage.lock().get(conversation_id).cloned()
    }

    pub(crate) fn record_checkpoint_children<'a>(
        &self,
        conversation_id: &str,
        children: impl Iterator<Item = &'a str>,
    ) {
        let children = children
            .filter(|child| !child.is_empty() && *child != conversation_id)
            .map(str::to_owned)
            .collect();
        if let Some(record) = self.inner.lineage.lock().get_mut(conversation_id) {
            record.checkpoint_children = children;
        }
    }

    pub(crate) fn parent_from_checkpoint(&self, child_id: &str) -> Option<String> {
        let lineage = self.inner.lineage.lock();
        let mut parents = lineage
            .iter()
            .filter(|(_, entry)| entry.checkpoint_children.contains(child_id));
        let (parent, _) = parents.next()?;
        parents.next().is_none().then(|| parent.clone())
    }

    pub(crate) fn record_subagent_identity(
        &self,
        conversation_id: &str,
        kind: &str,
        tool_call_id: &str,
    ) -> Result<()> {
        let mut entries = self.inner.lineage.lock();
        let entry = entries.get_mut(conversation_id).ok_or_else(|| {
            Error::Protocol("conversation identity must register lineage first".into())
        })?;
        if entry.parent_conversation_id.is_none() {
            return Err(Error::Protocol(
                "a root conversation cannot become a subagent".into(),
            ));
        }
        if entry
            .subagent_kind
            .as_deref()
            .is_some_and(|known| known != kind)
        {
            return Err(Error::Protocol(format!(
                "conversation-identity-inconsistent: subagent {conversation_id} changed its kind"
            )));
        }
        entry.subagent_kind = Some(kind.to_owned());
        entry.parent_tool_call_id = Some(tool_call_id.to_owned());
        Ok(())
    }

    pub(crate) fn inbox_budget(&self) -> Arc<ProcessInboxBudget> {
        Arc::clone(&self.inner.inbox_budget)
    }

    pub async fn insert_local(&self, handle: Arc<TransportHandle>) {
        let request_id = handle.request_id().to_owned();
        self.inner
            .locals
            .lock()
            .await
            .insert(request_id.clone(), Arc::clone(&handle));
        self.retain_local(request_id, handle);
    }

    pub(crate) async fn complete_initial_append(
        &self,
        request_id: &str,
        session_id: &str,
    ) -> TransportRoute {
        let handle = {
            let mut locals = self.inner.locals.lock().await;
            if let Some(handle) = locals.get(request_id) {
                return TransportRoute::Local(Arc::clone(handle));
            }
            let official = self.inner.official.lock().await;
            if let Some(marker) = official.get(request_id) {
                marker.touch();
                return TransportRoute::Official;
            }
            let handle = TransportHandle::completed_initial_append(request_id, session_id);
            locals.insert(request_id.to_owned(), Arc::clone(&handle));
            handle
        };
        self.retain_local(request_id.to_owned(), Arc::clone(&handle));
        TransportRoute::Local(handle)
    }

    fn retain_local(&self, request_id: String, handle: Arc<TransportHandle>) {
        self.wake(&request_id);
        let registry = Self {
            inner: Arc::clone(&self.inner),
        };
        tokio::spawn(async move {
            handle.wait_closed().await;
            tokio::time::sleep(registry.inner.retention).await;
            if registry.remove_local(&request_id, &handle).await {
                handle.release().await;
            }
        });
    }

    pub async fn local(&self, request_id: &str) -> Option<Arc<TransportHandle>> {
        self.inner.locals.lock().await.get(request_id).cloned()
    }

    /// Removes only the handle whose terminal timer expired. A request id that
    /// was independently rebound cannot have its replacement deleted.
    pub async fn remove_local(&self, request_id: &str, expected: &Arc<TransportHandle>) -> bool {
        let mut locals = self.inner.locals.lock().await;
        if locals
            .get(request_id)
            .is_some_and(|current| Arc::ptr_eq(current, expected))
        {
            locals.remove(request_id);
            return true;
        }
        false
    }

    pub async fn mark_official(&self, request_id: &str) {
        {
            let mut official = self.inner.official.lock().await;
            if let Some(marker) = official.get(request_id) {
                marker.touch();
                return;
            }
            official.insert(request_id.to_owned(), Arc::new(OfficialMarker::new()));
        }
        self.wake(request_id);
        self.spawn_official_retention(request_id);
    }

    /// Atomically replaces the temporary child Local route with Official. A
    /// concurrent RunSSE/RunPoll route lookup sees either complete side, never
    /// an unknown gap between releasing one owner and publishing the other.
    pub async fn handoff_official(
        &self,
        request_id: &str,
        expected: &Arc<TransportHandle>,
    ) -> bool {
        {
            let mut locals = self.inner.locals.lock().await;
            if !locals
                .get(request_id)
                .is_some_and(|current| Arc::ptr_eq(current, expected))
            {
                return false;
            }
            let mut official = self.inner.official.lock().await;
            locals.remove(request_id);
            official
                .entry(request_id.to_owned())
                .or_insert_with(|| Arc::new(OfficialMarker::new()))
                .touch();
        }
        self.wake(request_id);
        self.spawn_official_retention(request_id);
        true
    }

    fn spawn_official_retention(&self, request_id: &str) {
        let registry = Self {
            inner: Arc::clone(&self.inner),
        };
        let request_id = request_id.to_owned();
        tokio::spawn(async move {
            loop {
                let marker = registry
                    .inner
                    .official
                    .lock()
                    .await
                    .get(&request_id)
                    .cloned();
                let Some(marker) = marker else {
                    return;
                };
                let now = tokio::time::Instant::now();
                let deadline = if marker.active.load(Ordering::Acquire) > 0 {
                    now + registry.inner.retention
                } else {
                    *marker.last_activity.lock() + registry.inner.retention
                };
                tokio::time::sleep_until(deadline).await;
                let now = tokio::time::Instant::now();
                let expired = marker.active.load(Ordering::Acquire) == 0
                    && *marker.last_activity.lock() + registry.inner.retention <= now;
                if expired {
                    let current = registry
                        .inner
                        .official
                        .lock()
                        .await
                        .get(&request_id)
                        .cloned();
                    if current.is_some_and(|current| Arc::ptr_eq(&current, &marker)) {
                        registry.remove_official(&request_id).await;
                    }
                    return;
                }
            }
        });
    }

    pub async fn is_official(&self, request_id: &str) -> bool {
        self.inner.official.lock().await.contains_key(request_id)
    }

    pub async fn remove_official(&self, request_id: &str) -> bool {
        self.inner
            .official
            .lock()
            .await
            .remove(request_id)
            .is_some()
    }

    async fn touch_official(&self, request_id: &str) -> bool {
        let official = self.inner.official.lock().await;
        if let Some(marker) = official.get(request_id) {
            marker.touch();
            return true;
        }
        false
    }

    /// Keeps an Official route alive while its upstream response body exists and
    /// makes that body cancellable for a model switch. A cancelled body ends with
    /// a single Connect Canceled terminal instead of a silent EOF.
    pub(crate) async fn keep_official_active(
        &self,
        request_id: &str,
        response: axum::response::Response,
    ) -> axum::response::Response {
        let marker = self.inner.official.lock().await.get(request_id).cloned();
        let Some(marker) = marker else {
            return response;
        };
        marker.active.fetch_add(1, Ordering::AcqRel);
        marker.touch();
        let cancel = marker.cancel.clone();
        let activity = OfficialActivity {
            _inner: Arc::new(OfficialActivityInner {
                marker: Arc::clone(&marker),
            }),
        };
        let (mut parts, body) = response.into_parts();
        parts.headers.remove(axum::http::header::CONTENT_LENGTH);
        let connect_stream = parts.status.is_success()
            && parts
                .headers
                .get(axum::http::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.split(';').next())
                .is_some_and(|value| {
                    value
                        .trim()
                        .eq_ignore_ascii_case("application/connect+proto")
                });
        let mut stream = body.into_data_stream();
        let body = axum::body::Body::from_stream(async_stream::stream! {
            let _activity = activity;
            let mut decoder = connect_stream.then(connect::FrameDecoder::default);
            let mut terminal = false;
            loop {
                tokio::select! {
                    _ = cancel.cancelled(), if !terminal => {
                        let terminal_frame = connect::encode_error_end_stream(&ConnectStreamError {
                            code: ConnectCode::Canceled,
                            message: "official request cancelled for a model switch".into(),
                            details: Vec::new(),
                        }).expect("static cancellation terminal encodes");
                        yield Ok::<_, std::io::Error>(terminal_frame);
                        return;
                    }
                    next = futures_util::StreamExt::next(&mut stream) => {
                        match next {
                            Some(Ok(bytes)) => {
                                if let Some(decoder) = &mut decoder {
                                    let frames = match decoder.push(&bytes) {
                                        Ok(frames) => frames,
                                        Err(error) => {
                                            yield Err(std::io::Error::other(error.to_string()));
                                            return;
                                        }
                                    };
                                    terminal = frames.iter().any(|(flags, _)| {
                                        flags & connect::END_STREAM_FLAG != 0
                                    });
                                }
                                yield Ok(bytes);
                                if terminal {
                                    return;
                                }
                            }
                            Some(Err(error)) => {
                                yield Err(std::io::Error::other(error.to_string()));
                                return;
                            }
                            None => return,
                        }
                    }
                }
            }
        });
        axum::response::Response::from_parts(parts, body)
    }

    /// Cancels one active Official upstream stream and waits until its body
    /// owner observed the real end. Unknown or already idle routes report false.
    pub async fn cancel_official(&self, request_id: &str) -> bool {
        let marker = self.inner.official.lock().await.get(request_id).cloned();
        let Some(marker) = marker else {
            return false;
        };
        marker.cancel.cancel();
        marker.touch();
        true
    }

    pub async fn official_busy(&self, request_id: &str) -> bool {
        self.inner
            .official
            .lock()
            .await
            .get(request_id)
            .is_some_and(|marker| marker.active.load(Ordering::Acquire) > 0)
    }

    pub async fn wait_official_idle(&self, request_id: &str, timeout: Duration) -> bool {
        let marker = self.inner.official.lock().await.get(request_id).cloned();
        let Some(marker) = marker else {
            return true;
        };
        tokio::time::timeout(timeout, async {
            loop {
                let notified = marker.idle.notified();
                if marker.active.load(Ordering::Acquire) == 0 {
                    return;
                }
                notified.await;
            }
        })
        .await
        .is_ok()
    }

    pub async fn route(&self, request_id: &str) -> TransportRoute {
        if let Some(handle) = self.local(request_id).await {
            return TransportRoute::Local(handle);
        }
        if self.touch_official(request_id).await {
            return TransportRoute::Official;
        }
        TransportRoute::Unknown
    }

    /// Waits for a first append to publish this request's route. Concurrent
    /// BidiAppend uploads can arrive before the seqno=0 RunRequest is decoded.
    pub async fn wait_route(&self, request_id: &str, timeout: Duration) -> TransportRoute {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            match self.route(request_id).await {
                TransportRoute::Unknown => {}
                route => return route,
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return TransportRoute::Unknown;
            }
            let waiter = RouteWaiter::new(&self.inner, request_id);
            let notified = waiter.notify.notified();
            match self.route(request_id).await {
                TransportRoute::Unknown => {}
                route => return route,
            }
            tokio::select! {
                _ = notified => {}
                _ = tokio::time::sleep(remaining) => {}
            }
        }
    }

    fn wake(&self, request_id: &str) {
        let waiters = self.inner.waiters.lock().remove(request_id);
        if let Some(waiters) = waiters {
            for waiter in waiters {
                // Each waiter has its own Notify. `notify_one` preserves a permit
                // if publication wins before this task polls `notified`.
                waiter.notify_one();
            }
        }
    }

    pub async fn shutdown(&self) -> Result<()> {
        self.inner
            .bridge
            .shutdown()
            .await
            .map_err(|error| Error::Protocol(error.to_string()))
    }
}

#[cfg(test)]
#[path = "../../tests/unit/cursor/transport/registry.rs"]
mod tests;
