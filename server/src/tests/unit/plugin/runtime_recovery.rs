use super::*;

#[cfg(unix)]
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test]
async fn a_failing_executable_never_becomes_ready() {
    use std::os::unix::fs::PermissionsExt;
    let asset = RuntimeAsset::current().expect("test requires a supported Deno target");
    for print_version in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let executable = installation::runtime_executable(root.path(), asset);
        std::fs::create_dir_all(executable.parent().unwrap()).unwrap();
        let body = if print_version {
            format!("#!/bin/sh\nprintf 'deno {}\\n'\nexit 1\n", deno::version())
        } else {
            "#!/bin/sh\nexit 1\n".into()
        };
        std::fs::write(&executable, body).unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        let runtime = PluginRuntime::with_bundled(root.path().to_path_buf(), None).unwrap();
        assert_eq!(runtime.status().state, PluginRuntimeState::Initializing);
        assert!(runtime.executable().is_none());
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
        .unwrap();
        assert_eq!(status.state, PluginRuntimeState::Failed);
        assert!(runtime.executable().is_none());
        assert!(status.error.unwrap().contains("initialize"));
    }
}
