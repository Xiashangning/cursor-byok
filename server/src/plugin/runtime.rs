//! Tracks Deno runtime readiness and coordinates one initialization task.
use std::{path::PathBuf, sync::Arc};

use parking_lot::Mutex;
use serde::Serialize;
use tokio_util::sync::CancellationToken;

use super::installation;
use crate::{
    config,
    deno::{self, RuntimeAsset},
    store::Store,
    Error, Result,
};

#[derive(Clone)]
pub struct PluginRuntime {
    inner: Arc<PluginRuntimeInner>,
}

struct PluginRuntimeInner {
    root: PathBuf,
    asset: Option<RuntimeAsset>,
    /// Deno shipped with the desktop installer; when present no download is
    /// needed and this path takes precedence over the managed copy.
    bundled_executable: Option<PathBuf>,
    /// The only owner of initialization progress and the validation result.
    /// `status` is derived from it plus the executable on disk; there is no
    /// second cached readiness flag.
    state: Mutex<RuntimeState>,
    #[cfg(test)]
    test_executable: Mutex<Option<Option<PathBuf>>>,
}

#[derive(Default)]
struct RuntimeState {
    /// The cancellation token lives with the phase it belongs to, so there is
    /// no way for "initializing" and "cancelled" to describe different tasks.
    initialization: Option<Initialization>,
    downloaded_bytes: u64,
    total_bytes: Option<u64>,
    error: Option<String>,
    /// Set only after this process ran a successful `deno --version` check.
    validated: bool,
}

struct Initialization {
    phase: PluginRuntimePhase,
    cancellation: CancellationToken,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PluginRuntimeState {
    Uninitialized,
    Initializing,
    Ready,
    Failed,
    Unsupported,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PluginRuntimePhase {
    Checking,
    Downloading,
    Verifying,
    Installing,
    Validating,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct PluginRuntimeStatus {
    pub state: PluginRuntimeState,
    pub version: String,
    pub target: Option<String>,
    pub phase: Option<PluginRuntimePhase>,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub error: Option<String>,
}

impl PluginRuntimeStatus {
    fn unsupported() -> Self {
        Self {
            state: PluginRuntimeState::Unsupported,
            version: deno::version().into(),
            target: None,
            phase: None,
            downloaded_bytes: 0,
            total_bytes: None,
            error: Some(format!(
                "unsupported platform: {}/{}",
                std::env::consts::OS,
                std::env::consts::ARCH
            )),
        }
    }
}

impl PluginRuntime {
    pub fn managed() -> Result<Self> {
        Self::at(config::managed_data_dir()?.join("plugins").join("runtime"))
    }

    pub fn at(root: PathBuf) -> Result<Self> {
        let bundled = deno::bundled().map_err(Error::Config)?;
        Self::with_bundled(root, bundled)
    }

    fn with_bundled(root: PathBuf, bundled_executable: Option<PathBuf>) -> Result<Self> {
        std::fs::create_dir_all(&root)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700))?;
        }
        let asset = RuntimeAsset::current();
        let runtime = Self {
            inner: Arc::new(PluginRuntimeInner {
                root,
                asset,
                bundled_executable,
                state: Mutex::new(RuntimeState::default()),
                #[cfg(test)]
                test_executable: Mutex::new(None),
            }),
        };
        if runtime.inner.bundled_executable.is_none() {
            if let Some(asset) =
                asset.filter(|asset| installation::runtime_present(&runtime.inner.root, *asset))
            {
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    runtime.start_validation(handle, asset);
                }
            }
        }
        Ok(runtime)
    }

    /// 当前状态是派生视图,不是独立缓存。
    pub fn status(&self) -> PluginRuntimeStatus {
        let mut state = self.inner.state.lock();
        if self.inner.bundled_executable.is_some() {
            return self.snapshot(PluginRuntimeState::Ready, &state);
        }
        let Some(asset) = self.inner.asset else {
            return PluginRuntimeStatus::unsupported();
        };
        if state.initialization.is_some() {
            return self.snapshot(PluginRuntimeState::Initializing, &state);
        }
        if state.error.is_some() {
            return self.snapshot(PluginRuntimeState::Failed, &state);
        }
        if self.validated_executable(&mut state, asset).is_some() {
            return self.snapshot(PluginRuntimeState::Ready, &state);
        }
        self.snapshot(PluginRuntimeState::Uninitialized, &state)
    }

    #[cfg(test)]
    pub(super) fn for_test(root: PathBuf, executable: PathBuf) -> Result<Self> {
        let mut runtime = Self::at(root)?;
        Arc::get_mut(&mut runtime.inner)
            .expect("new runtime")
            .test_executable = Mutex::new(Some(Some(executable)));
        Ok(runtime)
    }

    #[cfg(test)]
    pub(super) fn set_test_executable(&self, executable: Option<PathBuf>) {
        *self.inner.test_executable.lock() = Some(executable);
    }

    pub fn executable(&self) -> Option<PathBuf> {
        #[cfg(test)]
        match self.inner.test_executable.lock().clone() {
            Some(Some(path)) => return Some(path),
            Some(None) => return None,
            None => {}
        }
        if let Some(path) = &self.inner.bundled_executable {
            return Some(path.clone());
        }
        let asset = self.inner.asset?;
        let mut state = self.inner.state.lock();
        self.validated_executable(&mut state, asset)
    }

    pub fn initialize(&self, store: Store) -> PluginRuntimeStatus {
        if self.inner.bundled_executable.is_some() {
            return self.status();
        }
        let Some(asset) = self.inner.asset else {
            return self.status();
        };
        let cancellation = CancellationToken::new();
        let initializing = {
            let mut state = self.inner.state.lock();
            if state.initialization.is_some() {
                return self.snapshot(PluginRuntimeState::Initializing, &state);
            }
            // Already validated: POST /plugins/runtime is a status refresh,
            // not a reason to take the executable away and validate again.
            if self.validated_executable(&mut state, asset).is_some() {
                return self.snapshot(PluginRuntimeState::Ready, &state);
            }
            state.initialization = Some(Initialization {
                phase: PluginRuntimePhase::Checking,
                cancellation: cancellation.clone(),
            });
            state.downloaded_bytes = 0;
            state.total_bytes = None;
            state.error = None;
            state.validated = false;
            self.snapshot(PluginRuntimeState::Initializing, &state)
        };

        let runtime = self.clone();
        tokio::spawn(async move {
            let result = if installation::runtime_present(&runtime.inner.root, asset)
                && installation::validate_runtime(
                    &installation::runtime_executable(&runtime.inner.root, asset),
                    &cancellation,
                )
                .await
                .is_ok()
            {
                Ok(())
            } else if cancellation.is_cancelled() {
                Err(Error::Cancelled)
            } else {
                installation::install(
                    &runtime.inner.root,
                    &store,
                    asset,
                    cancellation,
                    |phase, downloaded, total| {
                        runtime.update_progress(phase, downloaded, total);
                    },
                )
                .await
            };
            runtime.finish(result, "plugin runtime initialization failed", Some(asset));
        });

        initializing
    }

    pub fn cancel_initialization(&self) -> PluginRuntimeStatus {
        if let Some(initialization) = self.inner.state.lock().initialization.as_ref() {
            initialization.cancellation.cancel();
        }
        self.status()
    }

    fn start_validation(&self, handle: tokio::runtime::Handle, asset: RuntimeAsset) {
        let cancellation = CancellationToken::new();
        {
            let mut state = self.inner.state.lock();
            if state.initialization.is_some() {
                return;
            }
            state.initialization = Some(Initialization {
                phase: PluginRuntimePhase::Checking,
                cancellation: cancellation.clone(),
            });
            state.downloaded_bytes = 0;
            state.total_bytes = None;
            state.error = None;
            state.validated = false;
        }
        let runtime = self.clone();
        handle.spawn(async move {
            let result = installation::validate_runtime(
                &installation::runtime_executable(&runtime.inner.root, asset),
                &cancellation,
            )
            .await;
            runtime.finish(
                result,
                "installed runtime is invalid; initialize to reinstall",
                None,
            );
        });
    }

    fn finish(&self, result: Result<()>, failure: &'static str, asset: Option<RuntimeAsset>) {
        let mut state = self.inner.state.lock();
        state.initialization = None;
        state.downloaded_bytes = 0;
        state.total_bytes = None;
        match result {
            Ok(()) => {
                state.validated = true;
                state.error = None;
            }
            Err(Error::Cancelled) => {
                state.validated = false;
                state.error = None;
            }
            Err(error) => {
                match asset {
                    Some(asset) => {
                        tracing::error!(%error, target = asset.target, "plugin runtime initialization failed")
                    }
                    None => tracing::warn!(%error, "installed plugin runtime validation failed"),
                }
                state.validated = false;
                state.error = Some(failure.into());
            }
        }
    }

    /// The single readiness predicate: a successful validation plus the
    /// executable that was validated still being present.
    fn validated_executable(
        &self,
        state: &mut RuntimeState,
        asset: RuntimeAsset,
    ) -> Option<PathBuf> {
        if !state.validated {
            return None;
        }
        if !installation::runtime_present(&self.inner.root, asset) {
            state.validated = false;
            return None;
        }
        Some(installation::runtime_executable(&self.inner.root, asset))
    }

    fn snapshot(&self, runtime: PluginRuntimeState, state: &RuntimeState) -> PluginRuntimeStatus {
        let phase = if runtime == PluginRuntimeState::Initializing {
            state
                .initialization
                .as_ref()
                .map(|initialization| initialization.phase.clone())
        } else {
            None
        };
        let error = if runtime == PluginRuntimeState::Failed {
            state.error.clone()
        } else {
            None
        };
        PluginRuntimeStatus {
            state: runtime,
            version: deno::version().into(),
            target: self.inner.asset.map(|asset| asset.target.into()),
            phase,
            downloaded_bytes: state.downloaded_bytes,
            total_bytes: state.total_bytes,
            error,
        }
    }

    fn update_progress(
        &self,
        phase: PluginRuntimePhase,
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
    ) {
        let mut state = self.inner.state.lock();
        let Some(initialization) = state.initialization.as_mut() else {
            return;
        };
        initialization.phase = phase;
        state.downloaded_bytes = downloaded_bytes;
        state.total_bytes = total_bytes;
        state.error = None;
    }
}

#[cfg(test)]
#[path = "../tests/unit/plugin/runtime.rs"]
mod tests;
