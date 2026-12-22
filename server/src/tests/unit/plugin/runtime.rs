use super::*;
#[path = "runtime_recovery.rs"]
mod r1;

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn runtime_presence_is_decided_by_the_executable_alone() {
    let asset = RuntimeAsset::current().expect("test requires a supported Deno target");
    let directory = tempfile::tempdir().unwrap();
    let executable = installation::runtime_executable(directory.path(), asset);
    std::fs::create_dir_all(executable.parent().unwrap()).unwrap();

    std::fs::write(&executable, "").unwrap();
    assert!(!installation::runtime_present(directory.path(), asset));

    std::fs::write(&executable, "corrupt").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(!installation::runtime_present(directory.path(), asset));
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    assert!(installation::runtime_present(directory.path(), asset));
}

#[test]
fn explicit_root_preserves_runtime_initialization() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("selected-runtime");
    let runtime = PluginRuntime::at(root.clone()).unwrap();

    assert_eq!(runtime.inner.root, root);
    assert!(root.is_dir());
    assert_eq!(runtime.status().version, deno::version());
    assert_eq!(
        runtime.status().state,
        if RuntimeAsset::current().is_some() {
            PluginRuntimeState::Uninitialized
        } else {
            PluginRuntimeState::Unsupported
        }
    );
    assert!(runtime.status().phase.is_none());
    assert!(runtime.executable().is_none());
    assert!(runtime.inner.state.lock().initialization.is_none());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(root).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
}

#[test]
fn test_unready_toggle_suppresses_bundled_runtime_without_affecting_others() {
    let directory = tempfile::tempdir().unwrap();
    let bundled_a = directory.path().join("deno-a");
    let bundled_b = directory.path().join("deno-b");
    let runtime_a =
        PluginRuntime::with_bundled(directory.path().join("managed-a"), Some(bundled_a.clone()))
            .unwrap();
    let runtime_b =
        PluginRuntime::with_bundled(directory.path().join("managed-b"), Some(bundled_b.clone()))
            .unwrap();
    assert_eq!(runtime_a.executable(), Some(bundled_a.clone()));
    assert_eq!(runtime_b.executable(), Some(bundled_b.clone()));
    runtime_a.set_test_executable(None);
    assert_eq!(runtime_a.executable(), None);
    assert_eq!(runtime_b.executable(), Some(bundled_b));
    runtime_a.set_test_executable(Some(bundled_a.clone()));
    assert_eq!(runtime_a.executable(), Some(bundled_a));
}

#[tokio::test]
async fn bundled_runtime_is_ready_without_downloading() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("managed-runtime");
    let bundled = directory.path().join("deno");
    std::fs::write(&bundled, b"pinned runtime").unwrap();
    let runtime = PluginRuntime::with_bundled(root.clone(), Some(bundled.clone())).unwrap();

    assert_eq!(runtime.status().state, PluginRuntimeState::Ready);
    assert_eq!(runtime.executable(), Some(bundled));
    assert!(!root.join("deno").exists());

    let store = Store::connect("sqlite::memory:").await.unwrap();
    assert_eq!(runtime.initialize(store).state, PluginRuntimeState::Ready);
    assert!(!root.join("deno").exists());
}

#[cfg(unix)]
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test]
async fn initialize_returns_initializing_then_ready_after_validation() {
    use std::os::unix::fs::PermissionsExt;

    let asset = RuntimeAsset::current().expect("test requires a supported Deno target");
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("runtime");
    let runtime = PluginRuntime::with_bundled(root.clone(), None).unwrap();
    assert_eq!(runtime.status().state, PluginRuntimeState::Uninitialized);

    let executable = installation::runtime_executable(&root, asset);
    std::fs::create_dir_all(executable.parent().unwrap()).unwrap();
    std::fs::write(
        &executable,
        format!("#!/bin/sh\nprintf 'deno {}\\n'\n", deno::version()),
    )
    .unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();

    let store = Store::connect("sqlite::memory:").await.unwrap();
    assert_eq!(
        runtime.initialize(store).state,
        PluginRuntimeState::Initializing
    );
    let status = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let status = runtime.status();
            if status.state != PluginRuntimeState::Initializing {
                break status;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("runtime validation must finish");
    assert_eq!(status.state, PluginRuntimeState::Ready);
    assert_eq!(runtime.executable(), Some(executable.clone()));
    assert!(!executable.parent().unwrap().join(".ready").exists());
}

#[cfg(unix)]
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test]
async fn ready_runtime_initialize_is_idempotent() {
    use std::os::unix::fs::PermissionsExt;

    let asset = RuntimeAsset::current().expect("test requires a supported Deno target");
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("runtime");
    let runtime = PluginRuntime::with_bundled(root.clone(), None).unwrap();
    let executable = installation::runtime_executable(&root, asset);
    std::fs::create_dir_all(executable.parent().unwrap()).unwrap();
    std::fs::write(
        &executable,
        format!("#!/bin/sh\nprintf 'deno {}\\n'\n", deno::version()),
    )
    .unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();

    let store = Store::connect("sqlite::memory:").await.unwrap();
    assert_eq!(
        runtime.initialize(store.clone()).state,
        PluginRuntimeState::Initializing
    );
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            if runtime.status().state == PluginRuntimeState::Ready {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("runtime validation must finish");
    assert_eq!(runtime.executable(), Some(executable.clone()));

    for _ in 0..3 {
        let status = runtime.initialize(store.clone());
        assert_eq!(status.state, PluginRuntimeState::Ready);
        assert!(status.phase.is_none());
        assert_eq!(runtime.status().state, PluginRuntimeState::Ready);
        assert_eq!(runtime.executable(), Some(executable.clone()));
        assert!(runtime.inner.state.lock().initialization.is_none());
    }

    assert_eq!(
        runtime.cancel_initialization().state,
        PluginRuntimeState::Ready
    );
    assert_eq!(runtime.executable(), Some(executable));
}

#[cfg(unix)]
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test]
async fn one_initialization_owner_can_be_cancelled_back_to_uninitialized() {
    use std::os::unix::fs::PermissionsExt;

    let asset = RuntimeAsset::current().expect("test requires a supported Deno target");
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("runtime");
    let executable = installation::runtime_executable(&root, asset);
    std::fs::create_dir_all(executable.parent().unwrap()).unwrap();
    std::fs::write(
        &executable,
        format!(
            "#!/bin/sh\nsleep 30\nprintf 'deno {}\\n'\n",
            deno::version()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();

    // Construction starts the only validation task; a manual initialize must
    // observe that owner instead of starting a second task with a new token.
    let runtime = PluginRuntime::with_bundled(root, None).unwrap();
    assert_eq!(runtime.status().state, PluginRuntimeState::Initializing);
    assert!(runtime.executable().is_none());
    let store = Store::connect("sqlite::memory:").await.unwrap();
    assert_eq!(
        runtime.initialize(store).state,
        PluginRuntimeState::Initializing
    );

    assert_eq!(
        runtime.cancel_initialization().state,
        PluginRuntimeState::Initializing
    );
    let status = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let status = runtime.status();
            if status.state != PluginRuntimeState::Initializing {
                break status;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the cancelled initialization must finish");
    assert_eq!(status.state, PluginRuntimeState::Uninitialized);
    assert!(status.phase.is_none());
    assert!(runtime.executable().is_none());
    assert!(runtime.inner.state.lock().initialization.is_none());
}
