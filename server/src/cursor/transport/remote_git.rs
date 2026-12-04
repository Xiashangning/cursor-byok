//! Production RemoteGit over the child Bidi hidden-shell channel.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use crate::{
    cursor::transport::TransportHandle,
    worktree::{posix_argument, GitOutput, RemoteGit},
    Error, Result,
};

const REMOTE_GIT_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Default)]
pub struct BidiRemoteGit {
    channels: Arc<Mutex<HashMap<String, RemoteChannel>>>,
}

struct RemoteChannel {
    repo_root: PathBuf,
    handle: Arc<TransportHandle>,
}

impl BidiRemoteGit {
    fn channel(&self, conversation_id: &str) -> Result<RemoteChannel> {
        let channels = self
            .channels
            .lock()
            .map_err(|error| Error::Store(format!("remote Git channel map poisoned: {error}")))?;
        channels
            .get(conversation_id)
            .map(|channel| RemoteChannel {
                repo_root: channel.repo_root.clone(),
                handle: Arc::clone(&channel.handle),
            })
            .ok_or_else(|| {
                Error::Config(format!(
                    "Remote SSH worktree {conversation_id} has no bound child Bidi channel"
                ))
            })
    }
}

impl RemoteGit for BidiRemoteGit {
    fn bind(
        &self,
        conversation_id: &str,
        repo_root: &Path,
        handle: Option<Arc<TransportHandle>>,
    ) -> Result<()> {
        let handle = handle.ok_or_else(|| {
            Error::Config(format!(
                "Remote SSH worktree {conversation_id} requires a child Bidi channel"
            ))
        })?;
        let mut channels = self
            .channels
            .lock()
            .map_err(|error| Error::Store(format!("remote Git channel map poisoned: {error}")))?;
        if let Some(current) = channels.get(conversation_id) {
            if !current.handle.is_terminal() && current.handle.request_id() != handle.request_id() {
                return Err(Error::Config(format!(
                    "Remote SSH worktree {conversation_id} already has an active child Bidi channel"
                )));
            }
        }
        channels.insert(
            conversation_id.to_owned(),
            RemoteChannel {
                repo_root: repo_root.to_path_buf(),
                handle,
            },
        );
        Ok(())
    }

    fn unbind(&self, conversation_id: &str) {
        if let Ok(mut channels) = self.channels.lock() {
            channels.remove(conversation_id);
        }
    }

    fn run<'a>(
        &'a self,
        conversation_id: &'a str,
        cwd: &'a Path,
        args: &'a [String],
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<GitOutput>> + Send + 'a>> {
        Box::pin(async move {
            let channel = self.channel(conversation_id)?;
            if cwd != channel.repo_root && !cwd.starts_with(&channel.repo_root) {
                return Err(Error::Config(format!(
                    "remote Git directory {} escapes the registered repository {}",
                    cwd.display(),
                    channel.repo_root.display()
                )));
            }
            let command = std::iter::once("LC_ALL=C git".to_owned())
                .chain(args.iter().map(|arg| posix_argument(arg)))
                .collect::<Vec<_>>()
                .join(" ");
            let output = channel
                .handle
                .request_hidden_shell(
                    command,
                    cwd.to_string_lossy().into_owned(),
                    REMOTE_GIT_TIMEOUT,
                )
                .await?;
            Ok(GitOutput {
                success: output.succeeded && output.code == Some(0),
                code: output.code,
                stdout: output.stdout,
                stderr: output.stderr,
            })
        })
    }
}

#[cfg(test)]
#[path = "../../tests/unit/cursor/transport/remote_git.rs"]
mod tests;
