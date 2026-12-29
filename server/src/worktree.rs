//! Independent best-of-n worktree ownership.
//!
//! Rust owns the physical directory and branch for each best-of-n child. Local
//! workspaces use local Git; Remote workspaces use the online child Bidi
//! hidden Shell or the offline direct SSH implementation of [`RemoteGit`]. The
//! manager never falls back to local Git for a remote row and never deletes a
//! path it cannot prove belongs to the registered child.

use std::{
    collections::HashMap,
    fmt,
    future::Future,
    path::{Component, Path, PathBuf},
    pin::Pin,
    process::Stdio,
    sync::{Arc, Mutex as StdMutex},
    time::Duration,
};

use prost::Message;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::process::Command;
use url::Url;

use crate::{
    cursor::{
        protocol::proto::agent::v1 as agent,
        transport::{BidiRemoteGit, TransportHandle},
    },
    local_loop::{ExecEvent, Frame},
    store::{now_ms, ActiveClear, NewWorktree, Store, WorktreeRecord, WorktreeState},
    Error, Result,
};

pub const BEST_OF_N_SUBAGENT: &str = "best-of-n-runner";
const GIT_TIMEOUT: Duration = Duration::from_secs(60);
/// Total pre-terminal budget for worktree settle plus remote channel release.
pub const WORKTREE_CLEANUP_BUDGET: Duration = Duration::from_secs(10);
const WORKTREE_DIR: &str = ".cursor-worktrees";
const BRANCH_PREFIX: &str = "cursor/best-of-n/";
const BRANCH_LIMIT: usize = 200;

/// Deterministic identity of a worktree before it exists on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreePlan {
    pub conversation_id: String,
    pub repo_root: PathBuf,
    pub path: PathBuf,
    pub branch: String,
    pub remote: bool,
}

/// The child's explicit parent/tool identity, carried by its first packet.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
pub struct ChildIdentity {
    pub subagent_kind: String,
    pub parent_conversation_id: String,
    pub parent_tool_call_id: String,
}

/// Workspace evidence from the child first packet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkspaceKind {
    Local(PathBuf),
    Remote(RemoteSshTarget),
}

/// The persisted SSH identity and remote POSIX repository path from a child
/// workspace URI. The URI is stored in `repo_root`; Git receives only `path`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteSshTarget {
    pub host: String,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub path: PathBuf,
    uri: String,
    ssh_host: String,
}

impl RemoteSshTarget {
    pub fn new(
        host: impl Into<String>,
        user: Option<String>,
        port: Option<u16>,
        path: PathBuf,
    ) -> Result<Self> {
        let host = host.into();
        let mut url = Url::parse(&format!("ssh://{host}"))
            .map_err(|error| Error::Protocol(format!("invalid Remote SSH host {host}: {error}")))?;
        if url.host_str().is_none() || url.host_str() != Some(host.as_str()) {
            return Err(Error::Protocol(format!("invalid Remote SSH host {host}")));
        }
        if let Some(user) = user.as_deref() {
            url.set_username(user).map_err(|_| {
                Error::Protocol("invalid Remote SSH username in workspace URI".into())
            })?;
        }
        url.set_port(port)
            .map_err(|_| Error::Protocol("invalid Remote SSH port".into()))?;
        let path_text = path.to_str().ok_or_else(|| {
            Error::Protocol("Remote SSH workspace path must be valid UTF-8".into())
        })?;
        validate_remote_path(&path)?;
        url.set_path(path_text);
        Self::parse(url.as_str())
    }

    pub fn parse(uri: &str) -> Result<Self> {
        let (validated_uri, zone) = validate_ipv6_zone(uri)?;
        let url = Url::parse(validated_uri.as_ref())
            .map_err(|error| Error::Protocol(format!("invalid Remote SSH URI {uri}: {error}")))?;
        if url.scheme() != "ssh" {
            return Err(Error::Protocol(format!(
                "Remote SSH workspace URI must use ssh: {uri}"
            )));
        }
        if url.password().is_some() || url.query().is_some() || url.fragment().is_some() {
            return Err(Error::Protocol(
                "Remote SSH workspace URI cannot contain a password, query, or fragment".into(),
            ));
        }
        let host = url
            .host_str()
            .filter(|host| !host.is_empty())
            .ok_or_else(|| Error::Protocol(format!("workspace URI {uri} has no remote host")))?
            .to_owned();
        let ssh_host = match url.host() {
            Some(url::Host::Ipv6(address)) => address.to_string(),
            _ => host.clone(),
        };
        let (host, ssh_host) = zone.unwrap_or((host, ssh_host));
        let user = if url.username().is_empty() {
            None
        } else {
            Some(percent_decode(url.username())?)
        };
        let path = PathBuf::from(percent_decode(url.path())?);
        validate_remote_path(&path)?;
        let port = explicit_url_port(uri, &url);
        Ok(Self {
            host,
            user,
            port,
            path,
            uri: uri.to_owned(),
            ssh_host,
        })
    }

    pub fn uri(&self) -> &str {
        &self.uri
    }

    /// OpenSSH accepts IPv6 literals without URI brackets. Zone identifiers
    /// use the SSH `%iface` spelling rather than the URI `%25` escape.
    pub(crate) fn ssh_host(&self) -> &str {
        &self.ssh_host
    }
}

type ZoneValidation<'a> = (std::borrow::Cow<'a, str>, Option<(String, String)>);

/// Validates an RFC 6874 zone before `url::Url`, which does not accept scoped
/// IPv6 literals. The original URI remains durable; only validation is sanitized.
fn validate_ipv6_zone(uri: &str) -> Result<ZoneValidation<'_>> {
    let Some((_, suffix)) = uri.split_once("://") else {
        return Ok((uri.into(), None));
    };
    let authority = suffix.split(['/', '?', '#']).next().unwrap_or_default();
    let host_start = authority.rfind('@').map_or(0, |index| index + 1);
    let host_and_port = &authority[host_start..];
    if !host_and_port.starts_with('[') {
        return Ok((uri.into(), None));
    }
    let Some(close) = host_and_port.find(']') else {
        return Err(Error::Protocol(
            "Remote SSH IPv6 literal has an unclosed bracket".into(),
        ));
    };
    let literal = &host_and_port[1..close];
    let Some((address, encoded_zone)) = literal.split_once("%25") else {
        return Ok((uri.into(), None));
    };
    address
        .parse::<std::net::Ipv6Addr>()
        .map_err(|error| Error::Protocol(format!("invalid Remote SSH IPv6 literal: {error}")))?;
    let zone = percent_decode(encoded_zone)?;
    if zone.is_empty()
        || !zone
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err(Error::Protocol(
            "Remote SSH IPv6 zone must be a nonempty unreserved interface name".into(),
        ));
    }
    let host = format!("[{literal}]");
    let ssh_host = format!("{address}%{zone}");
    let authority_start = uri.len() - suffix.len();
    let validated = format!(
        "{}[{}]{}{}",
        &uri[..authority_start + host_start],
        address,
        &host_and_port[close + 1..],
        &uri[authority_start + authority.len()..]
    );
    Ok((validated.into(), Some((host, ssh_host))))
}

/// `url::Url` elides an explicit default SSH port. Recover only that validated
/// authority suffix so an explicit `:22` still overrides the SSH config.
fn explicit_url_port(uri: &str, url: &Url) -> Option<u16> {
    if let Some(port) = url.port() {
        return Some(port);
    }
    let authority = uri
        .split_once("://")
        .map(|(_, rest)| rest.split(['/', '?', '#']).next().unwrap_or_default())?;
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let port = if host.starts_with('[') {
        host.split_once("]:").map(|(_, port)| port)
    } else {
        host.rsplit_once(':').map(|(_, port)| port)
    }?;
    (!port.is_empty()).then(|| port.parse().ok()).flatten()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BestOfNChild {
    pub identity: ChildIdentity,
    pub workspace: WorkspaceKind,
}

#[derive(Clone)]
pub struct PrepareChild {
    pub conversation_id: String,
    pub request_id: String,
    pub identity: ChildIdentity,
    pub workspace: WorkspaceKind,
    pub remote_handle: Option<Arc<TransportHandle>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreparedOrigin {
    /// The ownership row was created by this prepare.
    New,
    /// A deterministic worktree existed without a row and was adopted.
    Adopted,
    /// An existing row was resumed; `paused` records the pre-resume state.
    Existing { paused: bool },
}

#[derive(Clone, Debug)]
pub struct PreparedWorktree {
    pub record: WorktreeRecord,
    pub origin: PreparedOrigin,
}

impl std::ops::Deref for PreparedWorktree {
    type Target = WorktreeRecord;

    fn deref(&self) -> &Self::Target {
        &self.record
    }
}

/// Internal result of one bounded pre-terminal worktree cleanup attempt. It is
/// only traced; it is never persisted and never changes the execution terminal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorktreeCleanupOutcome {
    Cleaned,
    RetainedPaused,
    RetainedDirty,
    RetainedTimeout,
    RetainedFailed(String),
}

impl fmt::Display for WorktreeCleanupOutcome {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cleaned => formatter.write_str("cleaned"),
            Self::RetainedPaused => formatter.write_str("retained-paused"),
            Self::RetainedDirty => formatter.write_str("retained-dirty"),
            Self::RetainedTimeout => formatter.write_str("retained-timeout"),
            Self::RetainedFailed(reason) => write!(formatter, "retained-failed: {reason}"),
        }
    }
}

/// Synchronously unbinds the remote channel on every exit path, including a
/// dropped cleanup future. `unbind` is idempotent.
struct RemoteChannelRelease<'a> {
    manager: &'a WorktreeManager,
    conversation_id: &'a str,
    armed: bool,
}

impl<'a> RemoteChannelRelease<'a> {
    fn new(manager: &'a WorktreeManager, conversation_id: &'a str) -> Self {
        Self {
            manager,
            conversation_id,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for RemoteChannelRelease<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.manager.release_remote_channel(self.conversation_id);
        }
    }
}

/// A remote Git command channel. Online children bind Bidi channels; offline
/// reset constructs direct SSH channels from persisted Remote rows.
/// Implementations preserve process status and never substitute local Git.
pub trait RemoteGit: Send + Sync {
    fn bind(
        &self,
        conversation_id: &str,
        repo_root: &Path,
        handle: Option<Arc<TransportHandle>>,
    ) -> Result<()>;

    fn unbind(&self, conversation_id: &str);

    fn run<'a>(
        &'a self,
        conversation_id: &'a str,
        cwd: &'a Path,
        args: &'a [String],
    ) -> Pin<Box<dyn Future<Output = Result<GitOutput>> + Send + 'a>>;
}

#[derive(Clone)]
pub struct WorktreeManager {
    inner: Arc<Inner>,
}

struct Inner {
    store: Store,
    data_dir: PathBuf,
    remote: Option<Arc<dyn RemoteGit>>,
    dispatches: StdMutex<DispatchBook>,
    /// Serializes prepare/pause/settle/abandon decisions for one manager.
    operation: tokio::sync::Mutex<()>,
    #[cfg(test)]
    hooks: StdMutex<TestHooks>,
}

#[derive(Default)]
struct DispatchBook {
    by_key: HashMap<String, Dispatch>,
    by_exec: HashMap<(String, String, u32), String>,
}

#[cfg(test)]
type TestHook = Box<dyn FnOnce() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send>;

/// Test-only interleaving gates. Production code has no hook field.
#[cfg(test)]
#[derive(Default)]
struct TestHooks {
    after_child_turn_read: Option<TestHook>,
    settles: usize,
    cleanup_budget: Option<Duration>,
}

#[derive(Clone, Debug)]
struct Dispatch {
    parent_conversation_id: String,
    tool_call_id: String,
    request_id: String,
    result: Option<DispatchResult>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum DispatchResult {
    Success,
    Error(String),
}

impl WorktreeManager {
    pub fn from_store(store: Store) -> Result<Self> {
        let database = store.pool().connect_options().get_filename().to_path_buf();
        if database == Path::new(":memory:") {
            return Err(Error::Config(
                "worktree ownership requires a file-backed database".into(),
            ));
        }
        let data_dir = database
            .parent()
            .ok_or_else(|| Error::Config("the database has no instance root".into()))?
            .to_path_buf();
        Ok(Self::new(
            store,
            data_dir,
            Some(Arc::new(BidiRemoteGit::default())),
        ))
    }

    pub fn new(store: Store, data_dir: PathBuf, remote: Option<Arc<dyn RemoteGit>>) -> Self {
        Self {
            inner: Arc::new(Inner {
                store,
                data_dir,
                remote,
                dispatches: StdMutex::new(DispatchBook::default()),
                operation: tokio::sync::Mutex::new(()),
                #[cfg(test)]
                hooks: StdMutex::new(TestHooks::default()),
            }),
        }
    }

    pub fn data_dir(&self) -> &Path {
        &self.inner.data_dir
    }

    pub fn store(&self) -> &Store {
        &self.inner.store
    }

    pub fn release_remote_channel(&self, conversation_id: &str) {
        if let Some(remote) = self.inner.remote.as_ref() {
            remote.unbind(conversation_id);
        }
    }

    fn cleanup_budget(&self) -> Duration {
        #[cfg(test)]
        if let Some(budget) = self.inner.hooks.lock().unwrap().cleanup_budget {
            return budget;
        }
        WORKTREE_CLEANUP_BUDGET
    }

    /// Read-only Exec frames feed dispatch/result evidence. The task ends when
    /// the bridge closes its subscriber; no worktree state is written here.
    pub fn observe(&self, mut events: tokio::sync::mpsc::Receiver<ExecEvent>) {
        let manager = self.clone();
        tokio::spawn(async move {
            while let Some(event) = events.recv().await {
                manager.observe_exec(&event).await;
            }
        });
    }

    pub async fn observe_exec(&self, event: &ExecEvent) {
        let result = match event.direction.as_str() {
            "to_client" => agent::AgentServerMessage::decode(event.data.as_slice())
                .map_err(|error| Error::Protocol(format!("invalid Exec server frame: {error}")))
                .and_then(|message| self.record_server_exec(event, message)),
            "from_client" => match agent::AgentClientMessage::decode(event.data.as_slice()) {
                Ok(message) => self.record_client_exec(event, message).await,
                Err(error) => Err(Error::Protocol(format!(
                    "invalid Exec client frame: {error}"
                ))),
            },
            _ => Ok(()),
        };
        if let Err(error) = result {
            tracing::warn!(%error, "worktree Exec observation failed");
        }
    }

    fn record_server_exec(
        &self,
        event: &ExecEvent,
        message: agent::AgentServerMessage,
    ) -> Result<()> {
        let Some(agent::agent_server_message::Message::ExecServerMessage(exec)) = message.message
        else {
            return Ok(());
        };
        let Some(agent::exec_server_message::Message::SubagentArgs(args)) = exec.message else {
            return Ok(());
        };
        if args.subagent_type != BEST_OF_N_SUBAGENT {
            return Ok(());
        }
        let tool_call_id = args.tool_call_id.trim();
        if tool_call_id.is_empty() {
            return Ok(());
        }
        let parent_conversation_id = args
            .parent_conversation_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(&event.session_id)
            .to_owned();
        let key = dispatch_key(&parent_conversation_id, tool_call_id);
        let exec_key = (event.request_id.clone(), event.turn_id.clone(), exec.id);
        let mut book = self.inner.dispatches.lock().map_err(lock_error)?;
        book.by_exec.insert(exec_key, key.clone());
        book.by_key.entry(key).or_insert_with(|| Dispatch {
            parent_conversation_id,
            tool_call_id: tool_call_id.to_owned(),
            request_id: event.request_id.clone(),
            result: None,
        });
        Ok(())
    }

    async fn record_client_exec(
        &self,
        event: &ExecEvent,
        message: agent::AgentClientMessage,
    ) -> Result<()> {
        match message.message {
            Some(agent::agent_client_message::Message::ExecClientMessage(exec)) => {
                let Some(agent::exec_client_message::Message::SubagentResult(result)) =
                    exec.message
                else {
                    return Ok(());
                };
                let key = {
                    let book = self.inner.dispatches.lock().map_err(lock_error)?;
                    book.by_exec
                        .get(&(event.request_id.clone(), event.turn_id.clone(), exec.id))
                        .cloned()
                };
                let Some(key) = key else {
                    return Ok(());
                };
                let outcome = match result.result {
                    Some(agent::subagent_result::Result::Success(_)) => DispatchResult::Success,
                    Some(agent::subagent_result::Result::Error(error)) => {
                        DispatchResult::Error(error.error)
                    }
                    None => DispatchResult::Error("subagent returned no result".into()),
                };
                self.record_dispatch_result(&key, outcome).await;
            }
            Some(agent::agent_client_message::Message::ExecClientControlMessage(control)) => {
                let (id, error) = match control.message {
                    Some(agent::exec_client_control_message::Message::Throw(throw)) => {
                        (throw.id, throw.error)
                    }
                    Some(agent::exec_client_control_message::Message::StreamClose(close)) => {
                        (close.id, "subagent stream closed without a result".into())
                    }
                    _ => return Ok(()),
                };
                let key = {
                    let book = self.inner.dispatches.lock().map_err(lock_error)?;
                    book.by_exec
                        .get(&(event.request_id.clone(), event.turn_id.clone(), id))
                        .cloned()
                };
                if let Some(key) = key {
                    self.record_dispatch_result(&key, DispatchResult::Error(error))
                        .await;
                }
            }
            _ => {}
        }
        Ok(())
    }

    async fn record_dispatch_result(&self, key: &str, outcome: DispatchResult) {
        let dispatch = {
            let Ok(mut book) = self.inner.dispatches.lock() else {
                return;
            };
            let Some(dispatch) = book.by_key.get_mut(key) else {
                return;
            };
            if dispatch.result.is_some() {
                return;
            }
            dispatch.result = Some(outcome.clone());
            dispatch.clone()
        };
        if let Err(error) = self.apply_dispatch_result(&dispatch, outcome).await {
            tracing::warn!(%error, "failed to apply a best-of-n task result");
        }
    }

    async fn apply_dispatch_result(
        &self,
        dispatch: &Dispatch,
        outcome: DispatchResult,
    ) -> Result<()> {
        let _operation = self.inner.operation.lock().await;
        let Some(row) = self
            .inner
            .store
            .worktree_by_current_dispatch(&dispatch.parent_conversation_id, &dispatch.tool_call_id)
            .await?
        else {
            return Ok(());
        };
        if row.completed_at_ms.is_some() || row.pause_reason.is_some() {
            return Ok(());
        }
        match outcome {
            DispatchResult::Success => {
                // The child turn must also have ended. An active row waits for
                // `child_turn_ended`; an inactive row can be completed now.
                if row.active_request_id.is_none() {
                    self.inner
                        .store
                        .complete_worktree(&row.conversation_id, &dispatch.request_id, now_ms())
                        .await?;
                }
            }
            DispatchResult::Error(message) => {
                tracing::warn!(
                    conversation_id = %row.conversation_id,
                    %message,
                    "best-of-n task failed"
                );
                if row.active_request_id.is_none() {
                    self.settle_ordinary_failure(&row.conversation_id).await;
                }
            }
        }
        Ok(())
    }

    fn dispatch_result(
        &self,
        parent_conversation_id: &str,
        tool_call_id: &str,
    ) -> Option<DispatchResult> {
        self.inner.dispatches.lock().ok().and_then(|book| {
            book.by_key
                .get(&dispatch_key(parent_conversation_id, tool_call_id))
                .and_then(|dispatch| dispatch.result.clone())
        })
    }

    /// Creates or resumes ownership and verifies the physical worktree before
    /// the caller dispatches the child. Paused rows are verified but are not
    /// converted until the handler has passed pre-dispatch route validation.
    pub async fn prepare_child(&self, input: PrepareChild) -> Result<PreparedWorktree> {
        let _operation = self.inner.operation.lock().await;
        validate_identity(&input.identity)?;
        if let WorkspaceKind::Remote(target) = &input.workspace {
            let remote = self.inner.remote.as_ref().ok_or_else(|| {
                Error::Config("Remote SSH worktree has no remote Git channel".into())
            })?;
            let registered_root = match self
                .inner
                .store
                .worktree(&input.conversation_id)
                .await?
                .filter(|row| row.remote)
            {
                Some(row) => RemoteSshTarget::parse(&row.repo_root)?.path,
                None => target.path.clone(),
            };
            remote.bind(
                &input.conversation_id,
                &registered_root,
                input.remote_handle.clone(),
            )?;
        }
        let result: Result<PreparedWorktree> = async {
        if let Some(row) = self.inner.store.worktree(&input.conversation_id).await? {
            self.verify_resume(&row, &input).await?;
            return match row.state() {
                WorktreeState::Completed => Err(Error::Config(format!(
                    "worktree for {} is completed; a new child cannot reuse it",
                    row.conversation_id
                ))),
                WorktreeState::Paused => Ok(PreparedWorktree {
                    record: row,
                    origin: PreparedOrigin::Existing { paused: true },
                }),
                WorktreeState::Active => {
                    if row.active_request_id.as_deref() == Some(&input.request_id) {
                        Ok(PreparedWorktree {
                            record: row,
                            origin: PreparedOrigin::Existing { paused: false },
                        })
                    } else {
                        Err(Error::Config(format!(
                            "worktree for {} is owned by active request {}",
                            row.conversation_id,
                            row.active_request_id.as_deref().unwrap_or("unknown")
                        )))
                    }
                }
                WorktreeState::Incomplete => {
                    let row = self
                        .inner
                        .store
                        .activate_worktree(
                            &row.conversation_id,
                            &input.request_id,
                            &input.identity.parent_tool_call_id,
                        )
                        .await?;
                    Ok(PreparedWorktree {
                        record: row,
                        origin: PreparedOrigin::Existing { paused: false },
                    })
                }
            };
        }
        let (repo_root, workspace_is_plan) = self.resolve_repo_root(&input).await?;
        let plan = Worktrees::plan(
            &input.conversation_id,
            &repo_root,
            matches!(input.workspace, WorkspaceKind::Remote(_)),
        );
        self.ensure_container(&plan).await?;
        if !plan.remote && path_exists(&plan.path) {
            if self.verify_plan(&plan).await.is_ok() {
                let base_commit = self.head_at(&plan, &plan.path).await?;
                let row = NewWorktree {
                    conversation_id: input.conversation_id.clone(),
                    parent_conversation_id: input.identity.parent_conversation_id.clone(),
                    parent_tool_call_id: input.identity.parent_tool_call_id.clone(),
                    current_parent_tool_call_id: input.identity.parent_tool_call_id.clone(),
                    repo_root: plan.repo_root.to_string_lossy().into_owned(),
                    worktree_path: plan.path.to_string_lossy().into_owned(),
                    branch: plan.branch.clone(),
                    base_commit,
                    remote: false,
                    active_request_id: Some(input.request_id.clone()),
                    created_at_ms: now_ms(),
                };
                self.inner.store.insert_worktree(&row).await?;
                let record = self
                    .inner
                    .store
                    .worktree(&input.conversation_id)
                    .await?
                    .ok_or_else(|| Error::Store("adopted worktree ownership disappeared".into()))?;
                return Ok(PreparedWorktree {
                    record,
                    origin: PreparedOrigin::Adopted,
                });
            }
            let base_commit = self.head(&plan).await?;
            let quarantine = NewWorktree {
                conversation_id: input.conversation_id.clone(),
                parent_conversation_id: input.identity.parent_conversation_id.clone(),
                parent_tool_call_id: input.identity.parent_tool_call_id.clone(),
                current_parent_tool_call_id: input.identity.parent_tool_call_id.clone(),
                repo_root: plan.repo_root.to_string_lossy().into_owned(),
                worktree_path: plan.path.to_string_lossy().into_owned(),
                branch: plan.branch.clone(),
                base_commit,
                remote: false,
                active_request_id: None,
                created_at_ms: now_ms(),
            };
            self.inner.store.insert_worktree(&quarantine).await?;
            return Err(Error::Config(format!(
                "worktree path {} exists without a valid ownership record; the row is quarantined and reset/manual resolution is required",
                plan.path.display()
            )));
        }
        if workspace_is_plan {
            return Err(Error::Config(format!(
                "worktree path {} is missing for the resumed child",
                plan.path.display()
            )));
        }
        let base_commit = self.head(&plan).await?;
        let repo_root = match &input.workspace {
            WorkspaceKind::Remote(target) => target.uri().to_owned(),
            WorkspaceKind::Local(_) => plan.repo_root.to_string_lossy().into_owned(),
        };
        let row = NewWorktree {
            conversation_id: input.conversation_id.clone(),
            parent_conversation_id: input.identity.parent_conversation_id.clone(),
            parent_tool_call_id: input.identity.parent_tool_call_id.clone(),
            current_parent_tool_call_id: input.identity.parent_tool_call_id.clone(),
            repo_root,
            worktree_path: plan.path.to_string_lossy().into_owned(),
            branch: plan.branch.clone(),
            base_commit,
            remote: plan.remote,
            active_request_id: Some(input.request_id.clone()),
            created_at_ms: now_ms(),
        };
        self.inner.store.insert_worktree(&row).await?;
        if let Err(error) = self.create_plan(&plan).await {
            if !plan.remote {
                match path_absent(&plan.path) {
                    Ok(false) => {}
                    Ok(true) => match self.branch_exists(&plan).await {
                        Ok(false) => {}
                        Ok(true) => {
                            let _ = self
                                .inner
                                .store
                                .clear_worktree_active(&input.conversation_id, &input.request_id)
                                .await;
                            return Err(Error::Config(format!(
                                "orphan branch {} exists without a worktree; ownership is quarantined and reset is required: {error}",
                                plan.branch
                            )));
                        }
                        Err(branch) => {
                            // A failed branch probe is not proof of absence: keep
                            // the row for reset/manual resolution instead of
                            // deleting it.
                            let _ = self
                                .inner
                                .store
                                .clear_worktree_active(&input.conversation_id, &input.request_id)
                                .await;
                            return Err(Error::Config(format!(
                                "worktree {} could not be created and its branch state is unverifiable; ownership is retained: {error}; {branch}",
                                plan.path.display()
                            )));
                        }
                    },
                    Err(check) => {
                        let _ = self
                            .inner
                            .store
                            .clear_worktree_active(&input.conversation_id, &input.request_id)
                            .await;
                        return Err(Error::Config(format!(
                            "worktree {} could not be created and its path state is unverifiable; ownership is retained: {error}; {check}",
                            plan.path.display()
                        )));
                    }
                }
            }
            if let Err(cleanup) = self
                .inner
                .store
                .delete_worktree(&input.conversation_id)
                .await
            {
                tracing::warn!(%cleanup, "failed to delete an ownership row after create failure");
            }
            if path_exists(&plan.path) {
                if let Err(cleanup) = self.remove_plan(&plan).await {
                    tracing::warn!(%cleanup, "failed to remove a partially created worktree");
                }
            }
            return Err(error);
        }
        let record = self
            .inner
            .store
            .worktree(&input.conversation_id)
            .await?
            .ok_or_else(|| Error::Store("worktree ownership disappeared after insert".into()))?;
        Ok(PreparedWorktree {
            record,
            origin: PreparedOrigin::New,
        })
        }
        .await;
        if result.is_err() && matches!(input.workspace, WorkspaceKind::Remote(_)) {
            if let Some(remote) = self.inner.remote.as_ref() {
                remote.unbind(&input.conversation_id);
            }
        }
        result
    }

    /// Commits a prepared child immediately before `start_turn`. Only this
    /// transition clears a pause; a route-claim failure never reaches it.
    pub async fn activate_prepared_child(
        &self,
        prepared: &PreparedWorktree,
        request_id: &str,
        current_parent_tool_call_id: &str,
    ) -> Result<WorktreeRecord> {
        let _operation = self.inner.operation.lock().await;
        match prepared.origin {
            PreparedOrigin::New | PreparedOrigin::Adopted => {
                let row = self
                    .inner
                    .store
                    .worktree(&prepared.record.conversation_id)
                    .await?
                    .ok_or_else(|| Error::Config("prepared worktree disappeared".into()))?;
                if row.active_request_id.as_deref() != Some(request_id) {
                    return Err(Error::Config(format!(
                        "worktree for {} is not owned by prepared request {request_id}",
                        row.conversation_id
                    )));
                }
                Ok(row)
            }
            PreparedOrigin::Existing { paused } => {
                if !paused {
                    let row = self
                        .inner
                        .store
                        .worktree(&prepared.record.conversation_id)
                        .await?
                        .ok_or_else(|| Error::Config("prepared worktree disappeared".into()))?;
                    if row.active_request_id.as_deref() != Some(request_id) {
                        return Err(Error::Config(format!(
                            "worktree for {} is not owned by prepared request {request_id}",
                            row.conversation_id
                        )));
                    }
                    return Ok(row);
                }
                self.inner
                    .store
                    .activate_worktree(
                        &prepared.record.conversation_id,
                        request_id,
                        current_parent_tool_call_id,
                    )
                    .await
            }
        }
    }

    /// The switch coordinator calls this before a model-switch cancellation. The directory and
    /// branch survive a restart and are not treated as crash garbage.
    pub async fn pause_for_model_switch(
        &self,
        conversation_id: &str,
        request_id: &str,
    ) -> Result<WorktreeRecord> {
        let _operation = self.inner.operation.lock().await;
        self.inner
            .store
            .pause_worktree(conversation_id, request_id)
            .await
    }

    /// Cleans a prepared child that failed before dispatch. A newly created
    /// clean worktree is removed; an adopted or resumed worktree is never
    /// deleted, and a resumed paused row gets its pause marker back. The one
    /// cleanup budget bounds both worktree work and remote channel release.
    pub async fn abandon_child(
        &self,
        prepared: &PreparedWorktree,
        request_id: &str,
    ) -> WorktreeCleanupOutcome {
        let conversation_id = prepared.record.conversation_id.as_str();
        let release = RemoteChannelRelease::new(self, conversation_id);
        let budget = self.cleanup_budget();
        let attempt = async {
            let _operation = self.inner.operation.lock().await;
            let result: Result<WorktreeCleanupOutcome> = async {
                match prepared.origin {
                    PreparedOrigin::New => {
                        match self
                            .inner
                            .store
                            .clear_worktree_active(conversation_id, request_id)
                            .await?
                        {
                            ActiveClear::Cleared(_) => {
                                Ok(self.settle_ordinary_failure(conversation_id).await)
                            }
                            ActiveClear::Paused(_) => Ok(WorktreeCleanupOutcome::RetainedPaused),
                            ActiveClear::Completed(_) | ActiveClear::Missing => {
                                Ok(WorktreeCleanupOutcome::Cleaned)
                            }
                            ActiveClear::NotOwner(row) => Ok(not_owner_outcome(&row)),
                        }
                    }
                    PreparedOrigin::Adopted => {
                        match self
                            .inner
                            .store
                            .clear_worktree_active(conversation_id, request_id)
                            .await?
                        {
                            ActiveClear::Paused(_) => Ok(WorktreeCleanupOutcome::RetainedPaused),
                            ActiveClear::NotOwner(row) => Ok(not_owner_outcome(&row)),
                            _ => Ok(WorktreeCleanupOutcome::Cleaned),
                        }
                    }
                    PreparedOrigin::Existing { paused } => {
                        if paused {
                            self.inner
                                .store
                                .restore_paused_worktree(conversation_id, request_id)
                                .await?;
                            Ok(WorktreeCleanupOutcome::RetainedPaused)
                        } else {
                            match self
                                .inner
                                .store
                                .clear_worktree_active(conversation_id, request_id)
                                .await?
                            {
                                ActiveClear::Paused(_) => {
                                    Ok(WorktreeCleanupOutcome::RetainedPaused)
                                }
                                ActiveClear::NotOwner(row) => Ok(not_owner_outcome(&row)),
                                _ => Ok(WorktreeCleanupOutcome::Cleaned),
                            }
                        }
                    }
                }
            }
            .await;
            match result {
                Ok(outcome) => outcome,
                Err(error) => {
                    tracing::warn!(
                        %error,
                        conversation_id,
                        "failed to abandon a best-of-n child"
                    );
                    WorktreeCleanupOutcome::RetainedFailed(error.to_string())
                }
            }
        };
        let outcome = tokio::time::timeout(budget, attempt)
            .await
            .unwrap_or(WorktreeCleanupOutcome::RetainedTimeout);
        drop(release);
        if !matches!(
            outcome,
            WorktreeCleanupOutcome::Cleaned | WorktreeCleanupOutcome::RetainedPaused
        ) {
            tracing::warn!(
                conversation_id,
                outcome = %outcome,
                "worktree abandonment retained ownership"
            );
        }
        outcome
    }

    /// Settles the child at the transport's pre-terminal boundary with one
    /// total budget covering worktree settle and remote channel release.
    /// `cleanup_safe` is true only for a real Node `turn_end` whose Exec drain
    /// finished as `drained` or `not_applicable`; every other terminal retains
    /// ownership and the tree while releasing the remote channel.
    /// A closed commit watch without a published commit or compensation keeps
    /// ownership and the tree.
    /// Timeout/failure retains ownership for startup/manual reconciliation.
    pub async fn settle_local_child_before_terminal(
        &self,
        conversation_id: &str,
        request_id: &str,
        completed: bool,
        process_lost: bool,
        cleanup_safe: bool,
        mut committed: tokio::sync::watch::Receiver<u8>,
    ) -> WorktreeCleanupOutcome {
        let mut release = RemoteChannelRelease::new(self, conversation_id);
        let budget = self.cleanup_budget();
        let mut committed_live = true;
        let attempt = async {
            loop {
                match *committed.borrow_and_update() {
                    2 => {
                        committed_live = false;
                        return WorktreeCleanupOutcome::RetainedFailed(
                            "turn was not committed".into(),
                        );
                    }
                    1 => break,
                    _ => {}
                }
                if committed.changed().await.is_err() {
                    return WorktreeCleanupOutcome::RetainedFailed("turn was not committed".into());
                }
            }
            if process_lost {
                return WorktreeCleanupOutcome::RetainedFailed("process-lost".into());
            }
            if !cleanup_safe {
                return WorktreeCleanupOutcome::RetainedFailed("turn did not drain".into());
            }
            self.child_turn_ended(conversation_id, request_id, completed)
                .await
        };
        let outcome = tokio::time::timeout(budget, attempt)
            .await
            .unwrap_or(WorktreeCleanupOutcome::RetainedTimeout);
        if !committed_live {
            release.disarm();
        }
        drop(release);
        if !matches!(
            outcome,
            WorktreeCleanupOutcome::Cleaned | WorktreeCleanupOutcome::RetainedPaused
        ) {
            tracing::warn!(
                conversation_id,
                outcome = %outcome,
                "worktree pre-terminal cleanup retained ownership"
            );
        }
        outcome
    }

    /// Settles the child at the transport's pre-terminal boundary. Remote
    /// cleanup therefore finishes while its Bidi inbox and OutputHub still
    /// exist; failure retains ownership and cannot delay the terminal forever.
    pub fn watch_local_turn(
        &self,
        handle: Arc<TransportHandle>,
        conversation_id: String,
        request_id: String,
        committed: tokio::sync::watch::Receiver<u8>,
    ) {
        let manager = self.clone();
        handle.on_before_terminal(move |completed, process_lost, cleanup_safe| {
            let manager = manager.clone();
            let conversation_id = conversation_id.clone();
            let request_id = request_id.clone();
            let committed = committed.clone();
            Box::pin(async move {
                manager
                    .settle_local_child_before_terminal(
                        &conversation_id,
                        &request_id,
                        completed,
                        process_lost,
                        cleanup_safe,
                        committed,
                    )
                    .await
            })
        });
    }

    /// Settles a Local child turn. `completed` is the explicit end-stream
    /// success marker; cancellation and error use the same safe cleanup path.
    /// The operation lock and conditional store transition prevent a stale row
    /// snapshot from clearing a concurrent model-switch pause.
    pub async fn child_turn_ended(
        &self,
        conversation_id: &str,
        request_id: &str,
        completed: bool,
    ) -> WorktreeCleanupOutcome {
        let _operation = self.inner.operation.lock().await;
        let result: Result<WorktreeCleanupOutcome> = async {
            let Some(row) = self.inner.store.worktree(conversation_id).await? else {
                return Ok(WorktreeCleanupOutcome::Cleaned);
            };
            #[cfg(test)]
            self.run_after_child_turn_read_hook().await;
            if row.active_request_id.as_deref() != Some(request_id) {
                return Ok(not_owner_outcome(&row));
            }
            let outcome = self.dispatch_result(
                &row.parent_conversation_id,
                &row.current_parent_tool_call_id,
            );
            match (completed, outcome) {
                (true, Some(DispatchResult::Success)) => {
                    self.inner
                        .store
                        .complete_worktree(conversation_id, request_id, now_ms())
                        .await?;
                    Ok(WorktreeCleanupOutcome::Cleaned)
                }
                (true, None) => {
                    let _ = self
                        .inner
                        .store
                        .clear_worktree_active(conversation_id, request_id)
                        .await?;
                    Ok(WorktreeCleanupOutcome::Cleaned)
                }
                _ => match self
                    .inner
                    .store
                    .clear_worktree_active(conversation_id, request_id)
                    .await?
                {
                    ActiveClear::Cleared(_) => {
                        Ok(self.settle_ordinary_failure(conversation_id).await)
                    }
                    ActiveClear::Paused(_) => Ok(WorktreeCleanupOutcome::RetainedPaused),
                    ActiveClear::Completed(_) | ActiveClear::Missing => {
                        Ok(WorktreeCleanupOutcome::Cleaned)
                    }
                    ActiveClear::NotOwner(row) => Ok(not_owner_outcome(&row)),
                },
            }
        }
        .await;
        match result {
            Ok(outcome) => outcome,
            Err(error) => {
                tracing::warn!(%error, conversation_id, "failed to settle a best-of-n child turn");
                WorktreeCleanupOutcome::RetainedFailed(error.to_string())
            }
        }
    }

    /// Ordinary failure/cancel: remove only a clean, proven worktree. A failed
    /// cleanup leaves the ownership row for reset/manual resolution. The row is
    /// re-read so a paused/completed or newly owned row is never deleted.
    async fn settle_ordinary_failure(&self, conversation_id: &str) -> WorktreeCleanupOutcome {
        let row = match self.inner.store.worktree(conversation_id).await {
            Ok(Some(row)) => row,
            Ok(None) => return WorktreeCleanupOutcome::Cleaned,
            Err(error) => {
                tracing::warn!(
                    %error,
                    conversation_id,
                    "failed to read worktree ownership before cleanup"
                );
                return WorktreeCleanupOutcome::RetainedFailed(error.to_string());
            }
        };
        let state = row.state();
        if state != WorktreeState::Incomplete {
            return match state {
                WorktreeState::Paused => WorktreeCleanupOutcome::RetainedPaused,
                WorktreeState::Completed => WorktreeCleanupOutcome::Cleaned,
                _ => WorktreeCleanupOutcome::RetainedFailed("worktree acquired a new owner".into()),
            };
        }
        #[cfg(test)]
        self.record_settle();
        match self.remove_worktree_locked(&row).await {
            Ok(()) => {
                if let Err(error) = self.inner.store.delete_worktree(&row.conversation_id).await {
                    tracing::warn!(%error, "failed to delete settled worktree ownership");
                    WorktreeCleanupOutcome::RetainedFailed(error.to_string())
                } else {
                    WorktreeCleanupOutcome::Cleaned
                }
            }
            Err(error) => {
                tracing::warn!(
                    %error,
                    conversation_id = %row.conversation_id,
                    "worktree cleanup failed; ownership retained"
                );
                removal_failure_outcome(error)
            }
        }
    }

    /// Startup reconciliation runs before any Node lifecycle exists. Paused and
    /// completed rows are preserved. A stale local active owner is cleared only
    /// after its worktree is proven valid; an unverifiable row is kept and
    /// reported instead of aborting App startup. Remote active ownership is
    /// logically cleared without local path guessing.
    pub async fn reconcile_startup(&self) -> Result<RecoveryReport> {
        let _operation = self.inner.operation.lock().await;
        let mut report = RecoveryReport::default();
        for row in self.inner.store.worktrees().await? {
            match row.state() {
                WorktreeState::Paused | WorktreeState::Completed => report.kept += 1,
                WorktreeState::Active => {
                    if row.remote {
                        if let Some(request_id) = row.active_request_id.as_deref() {
                            if let ActiveClear::Cleared(_) = self
                                .inner
                                .store
                                .clear_worktree_active(&row.conversation_id, request_id)
                                .await?
                            {
                                report.active_cleared += 1;
                            }
                        }
                        if self.inner.remote.is_none() {
                            report.unverified.push(format!(
                                "{}: remote channel unavailable; remote ownership retained",
                                row.conversation_id
                            ));
                        } else if let Err(error) = self.verify_record(&row).await {
                            report
                                .unverified
                                .push(format!("{}: {error}", row.conversation_id));
                        }
                        report.kept += 1;
                        continue;
                    }
                    match self.verify_record(&row).await {
                        Ok(()) => {
                            if let Some(request_id) = row.active_request_id.as_deref() {
                                if let ActiveClear::Cleared(_) = self
                                    .inner
                                    .store
                                    .clear_worktree_active(&row.conversation_id, request_id)
                                    .await?
                                {
                                    report.active_cleared += 1;
                                }
                            }
                            report.kept += 1;
                        }
                        Err(error) => match self.owned_path_absent(&row).await {
                            Ok(true) => {
                                self.inner
                                    .store
                                    .delete_worktree(&row.conversation_id)
                                    .await?;
                                report.removed += 1;
                            }
                            Ok(false) => {
                                report.kept += 1;
                                report
                                    .unverified
                                    .push(format!("{}: {error}", row.conversation_id));
                            }
                            Err(second) => {
                                report.kept += 1;
                                report.unverified.push(format!(
                                    "{}: {error}; path absence also unverifiable: {second}",
                                    row.conversation_id
                                ));
                            }
                        },
                    }
                }
                WorktreeState::Incomplete => {
                    if row.remote {
                        if self.inner.remote.is_some() {
                            if let Err(error) = self.verify_record(&row).await {
                                report
                                    .unverified
                                    .push(format!("{}: {error}", row.conversation_id));
                            }
                        }
                        report.kept += 1;
                        continue;
                    }
                    match self.verify_record(&row).await {
                        Ok(()) => report.kept += 1,
                        Err(error) => match self.owned_path_absent(&row).await {
                            Ok(true) => {
                                self.inner
                                    .store
                                    .delete_worktree(&row.conversation_id)
                                    .await?;
                                report.removed += 1;
                            }
                            Ok(false) => {
                                report.kept += 1;
                                report
                                    .unverified
                                    .push(format!("{}: {error}", row.conversation_id));
                            }
                            Err(second) => {
                                report.kept += 1;
                                report.unverified.push(format!(
                                    "{}: {error}; path absence also unverifiable: {second}",
                                    row.conversation_id
                                ));
                            }
                        },
                    }
                }
            }
        }
        Ok(report)
    }

    /// Whole-batch preflight for offline reset. Active, dirty, locked,
    /// submodule, or unprovable rows block before the first deletion. Remote
    /// worktrees check `.gitmodules` plus `git submodule status` over direct
    /// SSH; branch-only retries have no worktree left to inspect. No server-local
    /// Git command is attempted for a Remote row.
    pub async fn preflight_reset(&self) -> Result<Vec<WorktreeRecord>> {
        let rows = self.inner.store.worktrees().await?;
        for row in &rows {
            if row.remote && self.inner.remote.is_none() {
                return Err(Error::Config(format!(
                    "worktree reset blocked: {} is a Remote SSH worktree and has no remote channel",
                    row.conversation_id
                )));
            }
            if row.active_request_id.is_some() {
                return Err(Error::Config(format!(
                    "worktree reset blocked: {} still has an active request",
                    row.conversation_id
                )));
            }
            self.preflight_remove(row).await?;
        }
        Ok(rows)
    }

    /// Removes one preflighted row. Returns a partial-progress error; earlier
    /// rows stay removed and the caller must not claim a full reset.
    pub async fn remove_preflighted(&self, row: &WorktreeRecord) -> Result<()> {
        let _operation = self.inner.operation.lock().await;
        self.remove_worktree_locked(row).await?;
        self.inner
            .store
            .delete_worktree(&row.conversation_id)
            .await?;
        Ok(())
    }

    async fn verify_resume(&self, row: &WorktreeRecord, input: &PrepareChild) -> Result<()> {
        if row.parent_conversation_id != input.identity.parent_conversation_id {
            return Err(Error::Config(format!(
                "worktree for {} belongs to parent {}",
                row.conversation_id, row.parent_conversation_id
            )));
        }
        let workspace_remote = matches!(input.workspace, WorkspaceKind::Remote(_));
        if row.remote != workspace_remote {
            return Err(Error::Config(format!(
                "worktree for {} changed local/remote execution",
                row.conversation_id
            )));
        }
        let evidence = match &input.workspace {
            WorkspaceKind::Local(path) => canonical_existing(path)?,
            WorkspaceKind::Remote(target) => target.path.clone(),
        };
        let row_root = if row.remote {
            RemoteSshTarget::parse(&row.repo_root)?.path
        } else {
            PathBuf::from(&row.repo_root)
        };
        let row_path = PathBuf::from(&row.worktree_path);
        if !row.remote {
            let root = canonical_existing(&row_root)?;
            let path = canonical_existing(&row_path)?;
            if evidence != root && evidence != path {
                return Err(Error::Config(format!(
                    "workspace {} does not belong to worktree {}",
                    evidence.display(),
                    row.conversation_id
                )));
            }
        } else {
            let registered = RemoteSshTarget::parse(&row.repo_root)?;
            if let WorkspaceKind::Remote(target) = &input.workspace {
                if target != &registered {
                    return Err(Error::Config(format!(
                        "worktree for {} changed its Remote SSH target",
                        row.conversation_id
                    )));
                }
            }
            if evidence != row_root && evidence != row_path {
                return Err(Error::Config(format!(
                    "remote workspace {} does not belong to worktree {}",
                    evidence.display(),
                    row.conversation_id
                )));
            }
        }
        self.verify_record(row).await
    }

    async fn resolve_repo_root(&self, input: &PrepareChild) -> Result<(PathBuf, bool)> {
        match &input.workspace {
            WorkspaceKind::Remote(target) => Ok((target.path.clone(), false)),
            WorkspaceKind::Local(path) => {
                let workspace = canonical_existing(path)?;
                let root = local_main_root(&workspace).await?;
                if Worktrees::repo_root(&root).await? != root {
                    return Err(Error::Protocol(format!(
                        "workspace {} is not a repository root",
                        workspace.display()
                    )));
                }
                let plan = Worktrees::plan(&input.conversation_id, &root, false);
                if workspace != root && workspace != plan.path {
                    return Err(Error::Protocol(format!(
                        "workspace {} is neither the repository root nor this child's worktree",
                        workspace.display()
                    )));
                }
                let adopt = workspace == plan.path;
                Ok((root, adopt))
            }
        }
    }

    async fn ensure_container(&self, plan: &WorktreePlan) -> Result<()> {
        if plan.remote {
            return Ok(());
        }
        let container = Worktrees::container(&plan.repo_root);
        match std::fs::symlink_metadata(&container) {
            Ok(metadata) if metadata.file_type().is_symlink() => Err(Error::Config(format!(
                "worktree container {} is a symbolic link",
                container.display()
            ))),
            Ok(metadata) if !metadata.is_dir() => Err(Error::Config(format!(
                "worktree container {} is not a directory",
                container.display()
            ))),
            Ok(_) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir(&container)?;
                Ok(())
            }
            Err(error) => Err(error.into()),
        }
    }

    async fn create_plan(&self, plan: &WorktreePlan) -> Result<()> {
        if !plan.remote && std::fs::symlink_metadata(&plan.path).is_ok() {
            return Err(Error::Config(format!(
                "worktree path {} already exists; refusing to overwrite it",
                plan.path.display()
            )));
        }
        let args = vec![
            "worktree".to_string(),
            "add".to_string(),
            "-b".to_string(),
            plan.branch.clone(),
            plan.path.to_string_lossy().into_owned(),
            self.head(plan).await?,
        ];
        self.git(plan, &args).await?;
        if let Err(error) = self.verify_plan(plan).await {
            if let Err(cleanup) = self.remove_plan(plan).await {
                tracing::error!(
                    %cleanup,
                    path = %plan.path.display(),
                    "failed to remove a worktree that failed verification"
                );
            }
            return Err(error);
        }
        Ok(())
    }

    async fn verify_plan(&self, plan: &WorktreePlan) -> Result<()> {
        let listing = self.worktree_listing(plan).await?;
        let expected = plan.path.to_string_lossy();
        let branch = format!("refs/heads/{}", plan.branch);
        if owned_worktree_block(&listing, &expected, &branch).is_none() {
            return Err(Error::Config(format!(
                "{} is not the registered worktree for branch {}",
                plan.path.display(),
                plan.branch
            )));
        }
        let head = self
            .git_at(
                plan,
                &plan.path,
                &["rev-parse".to_string(), "HEAD".to_string()],
            )
            .await?;
        if head.trim().is_empty() {
            return Err(Error::Config(format!(
                "worktree {} has no commit",
                plan.path.display()
            )));
        }
        Ok(())
    }

    async fn worktree_listing(&self, plan: &WorktreePlan) -> Result<String> {
        self.git(
            plan,
            &[
                "worktree".to_string(),
                "list".to_string(),
                "--porcelain".to_string(),
            ],
        )
        .await
    }

    async fn verify_record(&self, row: &WorktreeRecord) -> Result<()> {
        let plan = self.expected_plan(row)?;
        self.verify_plan(&plan).await
    }

    fn expected_plan(&self, row: &WorktreeRecord) -> Result<WorktreePlan> {
        let repo_root = if row.remote {
            RemoteSshTarget::parse(&row.repo_root)?.path
        } else {
            canonical_existing(Path::new(&row.repo_root))?
        };
        let plan = Worktrees::plan(&row.conversation_id, &repo_root, row.remote);
        if plan.path != Path::new(&row.worktree_path) || plan.branch != row.branch {
            return Err(Error::Config(format!(
                "worktree row {} does not own its registered path or branch",
                row.conversation_id
            )));
        }
        Ok(plan)
    }

    /// Remote submodules are checked in the actual worktree before any batch
    /// deletion. Index, untracked, and initialized evidence all block reset;
    /// any Git failure is unverifiable and preserves ownership.
    async fn preflight_remote_submodules(&self, plan: &WorktreePlan) -> Result<()> {
        let declared = self
            .git_at(
                plan,
                &plan.path,
                &[
                    "ls-files".to_string(),
                    "-s".to_string(),
                    "--".to_string(),
                    ".gitmodules".to_string(),
                ],
            )
            .await?;
        let untracked = self
            .git_at(
                plan,
                &plan.path,
                &[
                    "status".to_string(),
                    "--porcelain".to_string(),
                    "--".to_string(),
                    ".gitmodules".to_string(),
                ],
            )
            .await?;
        let initialized = self
            .git_at(
                plan,
                &plan.path,
                &["submodule".to_string(), "status".to_string()],
            )
            .await?;
        if !declared.trim().is_empty()
            || !untracked.trim().is_empty()
            || !initialized.trim().is_empty()
        {
            return Err(Error::Config(format!(
                "worktree {} has submodules; refusing reset",
                plan.path.display()
            )));
        }
        Ok(())
    }

    /// Returns whether the physical worktree is still registered. A branch-only
    /// row is valid after an earlier removal partially completed and is retried.
    async fn preflight_remove(&self, row: &WorktreeRecord) -> Result<bool> {
        let plan = self.expected_plan(row)?;
        if !plan.remote && path_absent(&plan.path)? {
            self.branch_exists(&plan).await?;
            return Ok(false);
        }
        if !plan.remote {
            let metadata = std::fs::symlink_metadata(&plan.path)?;
            if metadata.file_type().is_symlink() {
                return Err(Error::Config(format!(
                    "worktree {} is a symbolic link; refusing to remove it",
                    plan.path.display()
                )));
            }
            if !metadata.is_dir() {
                return Err(Error::Config(format!(
                    "worktree {} is not a directory",
                    plan.path.display()
                )));
            }
            if plan.path.join(".gitmodules").exists() {
                return Err(Error::Config(format!(
                    "worktree {} has submodules; refusing reset",
                    plan.path.display()
                )));
            }
        }
        let listing = self.worktree_listing(&plan).await?;
        let expected = plan.path.to_string_lossy();
        let branch = format!("refs/heads/{}", plan.branch);
        let Some(block) = owned_worktree_block(&listing, &expected, &branch) else {
            if plan.remote && !worktree_path_is_listed(&listing, &expected) {
                self.branch_exists(&plan).await?;
                return Ok(false);
            }
            return Err(Error::Config(format!(
                "{} is not the registered worktree for branch {}",
                plan.path.display(),
                plan.branch
            )));
        };
        if plan.remote {
            self.preflight_remote_submodules(&plan).await?;
        }
        let head = self
            .git_at(
                &plan,
                &plan.path,
                &["rev-parse".to_string(), "HEAD".to_string()],
            )
            .await?;
        if head.trim().is_empty() {
            return Err(Error::Config(format!(
                "worktree {} has no commit",
                plan.path.display()
            )));
        }
        if block
            .lines()
            .any(|line| line == "locked" || line.starts_with("locked "))
        {
            return Err(Error::Config(format!(
                "worktree {} is locked; refusing reset",
                plan.path.display()
            )));
        }
        let status = self
            .git_at(
                &plan,
                &plan.path,
                &["status".to_string(), "--porcelain".to_string()],
            )
            .await?;
        if !status.trim().is_empty() {
            return Err(Error::Config(format!(
                "worktree {} has uncommitted changes; refusing reset",
                plan.path.display()
            )));
        }
        Ok(true)
    }

    /// Removes only a clean, proven worktree. A missing worktree registration
    /// permits branch-only retry; a leftover directory is never deleted by
    /// path alone.
    pub async fn remove_worktree(&self, row: &WorktreeRecord) -> Result<()> {
        let _operation = self.inner.operation.lock().await;
        self.remove_worktree_locked(row).await
    }

    async fn remove_worktree_locked(&self, row: &WorktreeRecord) -> Result<()> {
        let plan = self.expected_plan(row)?;
        if plan.remote {
            if self.inner.remote.is_none() {
                return Err(Error::Config(format!(
                    "Remote SSH worktree {} has no remote channel",
                    row.conversation_id
                )));
            }
            let present = self.preflight_remove(row).await?;
            if present {
                self.git(
                    &plan,
                    &[
                        "worktree".to_string(),
                        "remove".to_string(),
                        plan.path.to_string_lossy().into_owned(),
                    ],
                )
                .await?;
            }
            self.delete_branch(&plan).await?;
            return Ok(());
        }
        if path_absent(&plan.path)? {
            return self.delete_branch(&plan).await;
        }
        self.preflight_remove(row).await?;
        self.git(
            &plan,
            &[
                "worktree".to_string(),
                "remove".to_string(),
                plan.path.to_string_lossy().into_owned(),
            ],
        )
        .await?;
        if !path_absent(&plan.path)? {
            return Err(Error::Config(format!(
                "git left worktree {} on disk",
                plan.path.display()
            )));
        }
        self.delete_branch(&plan).await
    }

    async fn remove_plan(&self, plan: &WorktreePlan) -> Result<()> {
        self.git(
            plan,
            &[
                "worktree".to_string(),
                "remove".to_string(),
                plan.path.to_string_lossy().into_owned(),
            ],
        )
        .await?;
        self.delete_branch(plan).await
    }

    async fn delete_branch(&self, plan: &WorktreePlan) -> Result<()> {
        if !self.branch_exists(plan).await? {
            return Ok(());
        }
        self.git(
            plan,
            &["branch".to_string(), "-D".to_string(), plan.branch.clone()],
        )
        .await?;
        Ok(())
    }

    async fn owned_path_absent(&self, row: &WorktreeRecord) -> Result<bool> {
        let plan = self.expected_plan(row)?;
        if plan.remote {
            return Ok(false);
        }
        if !path_absent(&plan.path)? {
            return Ok(false);
        }
        Ok(!self.branch_exists(&plan).await?)
    }

    /// Local branches require readable loose/packed ref evidence. Remote
    /// branches use a successful ref listing, never a guessed quiet exit code.
    async fn branch_exists(&self, plan: &WorktreePlan) -> Result<bool> {
        let reference = format!("refs/heads/{}", plan.branch);
        if plan.remote {
            let output = self
                .git(
                    plan,
                    &[
                        "for-each-ref".to_string(),
                        "--format=%(objectname)".to_string(),
                        reference,
                    ],
                )
                .await?;
            let mut lines = output.lines();
            let Some(oid) = lines.next() else {
                return Ok(false);
            };
            if lines.next().is_some() || parse_ref_oid(oid).is_none() {
                return Err(Error::Config(format!(
                    "git returned an invalid ref listing for branch {} in {}",
                    plan.branch,
                    plan.repo_root.display()
                )));
            }
            return Ok(true);
        }
        let stored = self.local_branch_oid(plan, &reference).await?;
        let output = self
            .git_allow_failure(
                plan,
                &[
                    "rev-parse".to_string(),
                    "--verify".to_string(),
                    "--quiet".to_string(),
                    reference.clone(),
                ],
            )
            .await?;
        if output.success {
            let resolved = parse_ref_oid(output.stdout.trim()).ok_or_else(|| {
                Error::Config(format!(
                    "git returned an invalid object id for branch {} in {}",
                    plan.branch,
                    plan.repo_root.display()
                ))
            })?;
            return match stored {
                Some(expected) if expected == resolved => Ok(true),
                Some(expected) => Err(Error::Config(format!(
                    "branch {} is inconsistent in {}: refs contain {expected}, git resolved {resolved}",
                    plan.branch,
                    plan.repo_root.display()
                ))),
                None => Err(Error::Config(format!(
                    "git resolved branch {} in {}, but readable loose/packed refs do not contain it",
                    plan.branch,
                    plan.repo_root.display()
                ))),
            };
        }
        if output.code == Some(1) {
            return match stored {
                None => Ok(false),
                Some(_) => Err(Error::Config(format!(
                    "git could not resolve branch {} in {}, but its ref is present and readable",
                    plan.branch,
                    plan.repo_root.display()
                ))),
            };
        }
        Err(Error::Config(format!(
            "cannot verify branch {} in {}: {}",
            plan.branch,
            plan.repo_root.display(),
            output.stderr.trim()
        )))
    }

    async fn local_branch_oid(
        &self,
        plan: &WorktreePlan,
        reference: &str,
    ) -> Result<Option<String>> {
        let expected = Worktrees::plan(&plan.conversation_id, &plan.repo_root, plan.remote);
        if expected.branch != plan.branch || reference != format!("refs/heads/{}", expected.branch)
        {
            return Err(Error::Config(format!(
                "branch {} is not the verified Git branch for worktree {}",
                plan.branch, plan.conversation_id
            )));
        }
        let output = self
            .git(
                plan,
                &["rev-parse".to_string(), "--git-common-dir".to_string()],
            )
            .await?;
        let common = output.trim();
        if common.is_empty() {
            return Err(Error::Config(format!(
                "git returned no common directory for {}",
                plan.repo_root.display()
            )));
        }
        let common = if Path::new(common).is_absolute() {
            PathBuf::from(common)
        } else {
            plan.repo_root.join(common)
        };
        let common = common.canonicalize().map_err(|error| {
            Error::Config(format!(
                "cannot resolve Git common directory {}: {error}",
                common.display()
            ))
        })?;
        if !read_git_directory(&common)? {
            return Err(Error::Config(format!(
                "Git common directory {} is missing",
                common.display()
            )));
        }
        let loose = read_loose_ref(&common, reference)?;
        let packed_path = common.join("packed-refs");
        let packed = match std::fs::read_to_string(&packed_path) {
            Ok(contents) => read_packed_ref(&contents, reference, &packed_path)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                return Err(Error::Config(format!(
                    "cannot read Git packed refs {}: {error}",
                    packed_path.display()
                )));
            }
        };
        match (loose, packed) {
            (Some(loose), Some(packed)) if loose != packed => Err(Error::Config(format!(
                "branch {reference} has conflicting loose and packed object ids in {}",
                common.display()
            ))),
            (loose, packed) => Ok(loose.or(packed)),
        }
    }

    async fn head(&self, plan: &WorktreePlan) -> Result<String> {
        self.head_at(plan, &plan.repo_root).await
    }

    async fn head_at(&self, plan: &WorktreePlan, cwd: &Path) -> Result<String> {
        let head = self
            .git_at(plan, cwd, &["rev-parse".to_string(), "HEAD".to_string()])
            .await?;
        let head = head.trim().to_owned();
        if head.is_empty() {
            return Err(Error::Config(format!(
                "{} has no HEAD commit",
                cwd.display()
            )));
        }
        Ok(head)
    }

    async fn git(&self, plan: &WorktreePlan, args: &[String]) -> Result<String> {
        self.git_at(plan, &plan.repo_root, args).await
    }

    async fn git_at(&self, plan: &WorktreePlan, cwd: &Path, args: &[String]) -> Result<String> {
        let output = self.git_allow_failure_at(plan, cwd, args).await?;
        if !output.success {
            return Err(Error::Config(format!(
                "git {} failed in {}: {}",
                args.join(" "),
                cwd.display(),
                output.stderr.trim()
            )));
        }
        Ok(output.stdout)
    }

    async fn git_allow_failure(&self, plan: &WorktreePlan, args: &[String]) -> Result<GitOutput> {
        self.git_allow_failure_at(plan, &plan.repo_root, args).await
    }

    async fn git_allow_failure_at(
        &self,
        plan: &WorktreePlan,
        cwd: &Path,
        args: &[String],
    ) -> Result<GitOutput> {
        if plan.remote {
            let remote = self.inner.remote.as_ref().ok_or_else(|| {
                Error::Config("Remote SSH worktree has no remote Git channel".into())
            })?;
            return remote.run(&plan.conversation_id, cwd, args).await;
        }
        local_git(cwd, args).await
    }

    pub fn workspace_override(row: &WorktreeRecord) -> Result<Value> {
        let repo_root = if row.remote {
            RemoteSshTarget::parse(&row.repo_root)?
                .path
                .to_string_lossy()
                .into_owned()
        } else {
            row.repo_root.clone()
        };
        Ok(json!({
            "repo_root": repo_root,
            "worktree_path": row.worktree_path,
            "branch": row.branch,
            "base_commit": row.base_commit,
            "remote": row.remote,
        }))
    }
}

/// Deterministic interleaving gates used only by the unit tests.
#[cfg(test)]
impl WorktreeManager {
    fn set_after_child_turn_read_hook(&self, hook: TestHook) {
        self.inner.hooks.lock().unwrap().after_child_turn_read = Some(hook);
    }

    fn settle_count(&self) -> usize {
        self.inner.hooks.lock().unwrap().settles
    }

    async fn run_after_child_turn_read_hook(&self) {
        let hook = self
            .inner
            .hooks
            .lock()
            .unwrap()
            .after_child_turn_read
            .take();
        if let Some(hook) = hook {
            hook().await;
        }
    }

    fn record_settle(&self) {
        self.inner.hooks.lock().unwrap().settles += 1;
    }

    fn set_cleanup_budget_for_test(&self, budget: Duration) {
        self.inner.hooks.lock().unwrap().cleanup_budget = Some(budget);
    }
}

/// True only when Node settled the turn with a drained Exec set. Any pending
/// Exec (timeout/disconnected) means a Shell may still be using the worktree.
pub fn turn_end_drain_safe(frame: &Frame) -> bool {
    matches!(
        frame
            .field("drain")
            .and_then(|drain| drain.get("status"))
            .and_then(serde_json::Value::as_str),
        Some("drained" | "not_applicable")
    )
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecoveryReport {
    pub active_cleared: usize,
    pub removed: usize,
    pub kept: usize,
    pub unverified: Vec<String>,
}

fn dispatch_key(parent_conversation_id: &str, tool_call_id: &str) -> String {
    format!("{parent_conversation_id}\0{tool_call_id}")
}

fn lock_error<T>(error: std::sync::PoisonError<T>) -> Error {
    Error::Store(format!("worktree dispatch state poisoned: {error}"))
}

fn not_owner_outcome(row: &WorktreeRecord) -> WorktreeCleanupOutcome {
    match row.state() {
        WorktreeState::Paused => WorktreeCleanupOutcome::RetainedPaused,
        WorktreeState::Active => WorktreeCleanupOutcome::RetainedFailed(format!(
            "worktree is owned by active request {}",
            row.active_request_id.as_deref().unwrap_or("unknown")
        )),
        WorktreeState::Completed | WorktreeState::Incomplete => WorktreeCleanupOutcome::Cleaned,
    }
}

fn removal_failure_outcome(error: Error) -> WorktreeCleanupOutcome {
    let message = error.to_string();
    if message.contains("has uncommitted changes") {
        WorktreeCleanupOutcome::RetainedDirty
    } else {
        WorktreeCleanupOutcome::RetainedFailed(message)
    }
}

fn validate_identity(identity: &ChildIdentity) -> Result<()> {
    if identity.subagent_kind != BEST_OF_N_SUBAGENT {
        return Err(Error::Protocol(format!(
            "worktree child kind must be {BEST_OF_N_SUBAGENT}"
        )));
    }
    for (field, value) in [
        ("parent_conversation_id", &identity.parent_conversation_id),
        ("parent_tool_call_id", &identity.parent_tool_call_id),
    ] {
        if value.trim().is_empty() {
            return Err(Error::Protocol(format!(
                "worktree-identity-required: {field} is empty"
            )));
        }
    }
    Ok(())
}

/// Uses the same validated parent identity as every other native child Run.
pub fn best_of_n_child(
    request: &agent::AgentRunRequest,
    identity: ChildIdentity,
) -> Result<BestOfNChild> {
    validate_identity(&identity)?;
    let state = request.conversation_state.as_ref().ok_or_else(|| {
        Error::Protocol("worktree-identity-required: child has no conversation state".into())
    })?;
    let current_env = request
        .action
        .as_ref()
        .and_then(|action| match action.action.as_ref()? {
            agent::conversation_action::Action::UserMessageAction(user) => {
                user.request_context.as_ref()?.env.as_ref()
            }
            _ => None,
        });
    let uris = current_env
        .map(|env| env.workspace_paths.as_slice())
        .unwrap_or(&state.previous_workspace_uris);
    Ok(BestOfNChild {
        identity,
        workspace: workspace_from_uris(uris)?,
    })
}

fn workspace_from_uris(uris: &[String]) -> Result<WorkspaceKind> {
    let mut found: Option<WorkspaceKind> = None;
    for uri in uris
        .iter()
        .map(String::as_str)
        .filter(|uri| !uri.is_empty())
    {
        let candidate = parse_workspace_uri(uri)?;
        match &found {
            Some(existing) if existing != &candidate => {
                return Err(Error::Protocol(
                    "worktree-workspace-required: child names more than one workspace".into(),
                ));
            }
            Some(_) => {}
            None => found = Some(candidate),
        }
    }
    found.ok_or_else(|| {
        Error::Protocol("worktree-workspace-required: child names no workspace".into())
    })
}

fn parse_workspace_uri(uri: &str) -> Result<WorkspaceKind> {
    if uri.starts_with('/') {
        return Ok(WorkspaceKind::Local(PathBuf::from(uri)));
    }
    if uri
        .get(..6)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("ssh://"))
    {
        return Ok(WorkspaceKind::Remote(RemoteSshTarget::parse(uri)?));
    }
    let url = Url::parse(uri)
        .map_err(|error| Error::Protocol(format!("invalid workspace URI {uri}: {error}")))?;
    if url.scheme() == "file" {
        let path = url
            .to_file_path()
            .map_err(|_| Error::Protocol(format!("file workspace URI has no local path: {uri}")))?;
        return Ok(WorkspaceKind::Local(path));
    }
    Ok(WorkspaceKind::Remote(RemoteSshTarget::parse(uri)?))
}

fn percent_decode(value: &str) -> Result<String> {
    let bytes = value.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = bytes.get(index + 1..index + 3).ok_or_else(|| {
                Error::Protocol(format!("workspace URI has a truncated escape: {value}"))
            })?;
            let text = std::str::from_utf8(hex).map_err(|_| {
                Error::Protocol(format!("workspace URI escape is not UTF-8: {value}"))
            })?;
            output.push(u8::from_str_radix(text, 16).map_err(|_| {
                Error::Protocol(format!("workspace URI has an invalid escape: {value}"))
            })?);
            index += 3;
        } else {
            output.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(output)
        .map_err(|_| Error::Protocol(format!("workspace URI path is not UTF-8: {value}")))
}

fn validate_remote_path(path: &Path) -> Result<PathBuf> {
    if !path.is_absolute() {
        return Err(Error::Config(format!(
            "remote worktree path {} is not absolute",
            path.display()
        )));
    }
    if path.components().any(|component| {
        matches!(
            component,
            Component::ParentDir | Component::CurDir | Component::Prefix(_)
        )
    }) {
        return Err(Error::Config(format!(
            "remote worktree path {} is not normalized",
            path.display()
        )));
    }
    Ok(path.to_path_buf())
}

fn canonical_existing(path: &Path) -> Result<PathBuf> {
    path.canonicalize().map_err(|error| {
        Error::Config(format!(
            "cannot resolve workspace {}: {error}",
            path.display()
        ))
    })
}

/// Resolves the main worktree root even when the child names its own linked
/// worktree as workspace evidence (a resume or an adopted crash orphan).
async fn local_main_root(workspace: &Path) -> Result<PathBuf> {
    let common = local_git(
        workspace,
        &["rev-parse".to_string(), "--git-common-dir".to_string()],
    )
    .await?;
    if !common.success {
        return Err(Error::Config(format!(
            "workspace {} is not a Git repository: {}",
            workspace.display(),
            common.stderr.trim()
        )));
    }
    let common = common.stdout.trim();
    let common = if Path::new(common).is_absolute() {
        PathBuf::from(common)
    } else {
        workspace.join(common)
    };
    let common = canonical_existing(&common)?;
    let root = common.parent().ok_or_else(|| {
        Error::Config(format!(
            "Git common directory {} has no worktree root",
            common.display()
        ))
    })?;
    let root = canonical_existing(root)?;
    if root == workspace {
        return Ok(root);
    }
    let listing = local_git(
        &root,
        &[
            "worktree".to_string(),
            "list".to_string(),
            "--porcelain".to_string(),
        ],
    )
    .await?;
    let main = listing
        .stdout
        .lines()
        .find_map(|line| line.strip_prefix("worktree "))
        .ok_or_else(|| Error::Config("git worktree list has no main worktree".into()))?;
    canonical_existing(Path::new(main))
}

fn path_exists(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

/// `Ok(true)` only for a confirmed missing path. Permission or I/O errors are
/// unverifiable and must never be read as absence when ownership is at stake.
fn path_absent(path: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(Error::Config(format!(
            "cannot check worktree path {}: {error}",
            path.display()
        ))),
    }
}

fn read_git_directory(path: &Path) -> Result<bool> {
    let entries = match std::fs::read_dir(path) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(Error::Config(format!(
                "cannot read Git ref directory {}: {error}",
                path.display()
            )));
        }
    };
    for entry in entries {
        entry.map_err(|error| {
            Error::Config(format!(
                "cannot enumerate Git ref directory {}: {error}",
                path.display()
            ))
        })?;
    }
    Ok(true)
}

fn read_loose_ref(common: &Path, reference: &str) -> Result<Option<String>> {
    let mut directory = common.to_path_buf();
    for component in Path::new(reference)
        .parent()
        .into_iter()
        .flat_map(Path::components)
    {
        directory.push(component.as_os_str());
        if !read_git_directory(&directory)? {
            return Ok(None);
        }
    }
    let path = common.join(reference);
    match std::fs::read_to_string(&path) {
        Ok(contents) => parse_ref_oid(contents.trim_end_matches(['\r', '\n']))
            .map(Some)
            .ok_or_else(|| Error::Config(format!("invalid loose Git ref {}", path.display()))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(Error::Config(format!(
            "cannot read loose Git ref {}: {error}",
            path.display()
        ))),
    }
}

fn read_packed_ref(contents: &str, reference: &str, path: &Path) -> Result<Option<String>> {
    let mut found = None;
    let mut allows_peeled = false;
    for (index, line) in contents.lines().enumerate() {
        if line.is_empty() || line.starts_with('#') {
            allows_peeled = false;
            continue;
        }
        if let Some(oid) = line.strip_prefix('^') {
            if !allows_peeled || parse_ref_oid(oid).is_none() {
                return Err(Error::Config(format!(
                    "invalid packed Git ref {}:{}",
                    path.display(),
                    index + 1
                )));
            }
            allows_peeled = false;
            continue;
        }
        let Some((oid, name)) = line.split_once(' ') else {
            return Err(Error::Config(format!(
                "invalid packed Git ref {}:{}",
                path.display(),
                index + 1
            )));
        };
        let Some(oid) = parse_ref_oid(oid) else {
            return Err(Error::Config(format!(
                "invalid packed Git ref {}:{}",
                path.display(),
                index + 1
            )));
        };
        if !name.starts_with("refs/") || name.chars().any(char::is_whitespace) {
            return Err(Error::Config(format!(
                "invalid packed Git ref name {}:{}",
                path.display(),
                index + 1
            )));
        }
        if name == reference {
            if found.is_some() {
                return Err(Error::Config(format!(
                    "duplicate packed Git ref {reference} in {}",
                    path.display()
                )));
            }
            found = Some(oid);
        }
        allows_peeled = true;
    }
    Ok(found)
}

fn parse_ref_oid(value: &str) -> Option<String> {
    (matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| value.to_ascii_lowercase())
}

fn worktree_path_is_listed(listing: &str, path: &str) -> bool {
    listing
        .lines()
        .any(|line| line == format!("worktree {path}"))
}

fn owned_worktree_block<'a>(listing: &'a str, path: &str, branch: &str) -> Option<&'a str> {
    listing.split("\n\n").find(|block| {
        block.lines().any(|line| line == format!("worktree {path}"))
            && block.lines().any(|line| line == format!("branch {branch}"))
    })
}

#[derive(Clone, Debug)]
pub struct GitOutput {
    pub success: bool,
    /// Process exit code; `None` when the command was signalled.
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

async fn local_git(repo_root: &Path, args: &[String]) -> Result<GitOutput> {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(repo_root)
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = tokio::time::timeout(GIT_TIMEOUT, command.output())
        .await
        .map_err(|_| {
            Error::Config(format!(
                "git {} timed out after {}s",
                args.join(" "),
                GIT_TIMEOUT.as_secs()
            ))
        })??;
    Ok(GitOutput {
        success: output.status.success(),
        code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

pub struct Worktrees;

impl Worktrees {
    /// `path` and `branch` are derived from one sanitized slug, so they stay
    /// aligned across processes.
    pub fn plan(conversation_id: &str, repo_root: &Path, remote: bool) -> WorktreePlan {
        let slug = sanitize(conversation_id);
        WorktreePlan {
            conversation_id: conversation_id.to_owned(),
            repo_root: repo_root.to_path_buf(),
            path: worktree_path(repo_root, &slug),
            branch: format!("{BRANCH_PREFIX}{slug}"),
            remote,
        }
    }

    pub(crate) fn container(repo_root: &Path) -> PathBuf {
        worktree_container(repo_root)
    }

    /// Resolves the canonical repository root and rejects a workspace below it.
    pub async fn repo_root(workspace: &Path) -> Result<PathBuf> {
        let workspace = canonical_existing(workspace)?;
        let output = local_git(
            &workspace,
            &["rev-parse".to_string(), "--show-toplevel".to_string()],
        )
        .await?;
        if !output.success {
            return Err(Error::Config(format!(
                "workspace {} is not a Git repository: {}",
                workspace.display(),
                output.stderr.trim()
            )));
        }
        let root = canonical_existing(Path::new(output.stdout.trim()))?;
        if workspace != root {
            return Err(Error::Protocol(format!(
                "workspace {} is not the repository root {}",
                workspace.display(),
                root.display()
            )));
        }
        Ok(root)
    }
}

fn worktree_path(repo_root: &Path, slug: &str) -> PathBuf {
    let container = worktree_container(repo_root);
    let text = container.to_string_lossy();
    let separator = if text.contains('/') { '/' } else { '\\' };
    let text = text.trim_end_matches(['/', '\\']);
    PathBuf::from(format!("{text}{separator}{slug}"))
}

fn worktree_container(repo_root: &Path) -> PathBuf {
    let root = repo_root.to_string_lossy();
    let separator = if root.contains('/') { '/' } else { '\\' };
    let root = root.trim_end_matches(['/', '\\']);
    PathBuf::from(format!("{root}{separator}{WORKTREE_DIR}"))
}

/// Git refs and path components must be ASCII-safe: every other character is
/// replaced with `-`, which also rules out `.` and `..`. Case is folded to
/// lowercase because a case-insensitive filesystem would map `Child` and
/// `child` to one directory while Git keeps two refs. Any id that had to be
/// rewritten carries a digest of its original spelling.
fn sanitize(conversation_id: &str) -> String {
    let mut slug: String = conversation_id
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                ch.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    if slug.is_empty() {
        slug.push_str("worktree");
    }
    let limit = BRANCH_LIMIT - BRANCH_PREFIX.len();
    if slug != conversation_id || slug.len() > limit {
        slug.truncate(limit - 17);
        let digest = hex::encode(Sha256::digest(conversation_id.as_bytes()));
        slug.push('-');
        slug.push_str(&digest[..16]);
    }
    slug
}

pub(crate) fn posix_argument(value: &str) -> String {
    if !value.is_empty()
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(
                    byte,
                    b'_' | b'@' | b'%' | b'+' | b'=' | b':' | b',' | b'.' | b'/' | b'-'
                )
        })
    {
        return value.to_owned();
    }
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

#[cfg(test)]
#[path = "tests/unit/worktree.rs"]
mod tests;
