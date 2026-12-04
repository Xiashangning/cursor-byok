//! Node runtime pin, target mapping, and version-gate tests.

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

use super::{
    bundled_cached, major_version, resolve_cached, resolve_with, verify_version_with_timeout,
    version, RuntimeAsset, PACKAGED_EXECUTABLE,
};

#[test]
fn pinned_version_and_four_targets_are_exact() {
    assert_eq!(version(), "26.14.0");
    assert_eq!(major_version(), "26");
    assert_eq!(PACKAGED_EXECUTABLE, "cursor-byok-node");

    let darwin_arm = RuntimeAsset::for_platform("macos", "aarch64").unwrap();
    assert_eq!(
        darwin_arm,
        RuntimeAsset {
            target: "aarch64-apple-darwin".into(),
            archive: "node-v26.14.0-darwin-arm64.tar.gz".into(),
            sha256: "1c65aaa7d4f1a86e3448f09c536ea45f6e23e2ef472390eee080e9a8deb9a1fe".into(),
        }
    );
    assert_eq!(
        darwin_arm.download_url(),
        "https://nodejs.org/dist/v26.14.0/node-v26.14.0-darwin-arm64.tar.gz"
    );
    assert_eq!(darwin_arm.executable_name(), "node");

    let darwin_x64 = RuntimeAsset::for_platform("macos", "x86_64").unwrap();
    assert_eq!(darwin_x64.archive, "node-v26.14.0-darwin-x64.tar.gz");
    assert_eq!(
        darwin_x64.sha256,
        "beb83702da2b17cef03a9b714ece776ccdc4cc424c21d6403e4f5d12d9a74ce8"
    );
    let linux_arm = RuntimeAsset::for_platform("linux", "aarch64").unwrap();
    assert_eq!(linux_arm.archive, "node-v26.14.0-linux-arm64.tar.gz");
    assert_eq!(
        linux_arm.sha256,
        "206121672327663b8b41d73a3a72bd412f4e5d336aad55cbdb3abe4af06787c7"
    );
    let linux_x64 = RuntimeAsset::for_platform("linux", "x86_64").unwrap();
    assert_eq!(linux_x64.archive, "node-v26.14.0-linux-x64.tar.gz");
    assert_eq!(
        linux_x64.sha256,
        "a7fa9204c3f21869de0e3e6658ad8fbd119ade99de373d5791c3b72a7f34341c"
    );
    assert!(RuntimeAsset::for_platform("windows", "x86_64").is_none());
    assert!(RuntimeAsset::for_platform("freebsd", "x86_64").is_none());
}

#[cfg(unix)]
mod unix {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};

    fn script(directory: &Path, name: &str, body: &str) -> PathBuf {
        let path = directory.join(name);
        fs::write(&path, body).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn node_script(directory: &Path, name: &str, version: &str) -> PathBuf {
        script(directory, name, &format!("#!/bin/sh\necho v{version}\n"))
    }

    fn path_env(directory: &Path) -> OsString {
        std::env::join_paths([directory]).unwrap()
    }

    #[test]
    fn packaged_runtime_wins_and_a_wrong_packaged_version_does_not_fall_back() {
        let root = tempfile::tempdir().unwrap();
        let good = node_script(root.path(), "good-node", "26.14.0");
        let bad = node_script(root.path(), "bad-node", "27.0.0");

        let good_cache = std::sync::OnceLock::new();
        assert_eq!(
            bundled_cached(&good_cache, Some(good.clone())).unwrap(),
            Some(good.clone())
        );
        let bad_cache = std::sync::OnceLock::new();
        let error = bundled_cached(&bad_cache, Some(bad.clone())).unwrap_err();
        assert!(error.contains("expected v26.x, got v27.0.0"), "{error}");

        assert_eq!(
            resolve_with(
                Ok(Some(good.clone())),
                Some(bad.clone().into_os_string()),
                Some(path_env(root.path())),
            )
            .unwrap(),
            good
        );
        assert!(resolve_with(Err("broken package".into()), None, None).is_err());
    }

    #[test]
    fn explicit_path_accepts_any_patch_of_the_pinned_major() {
        let root = tempfile::tempdir().unwrap();
        let patched = node_script(root.path(), "node-patched", "26.1.0");
        let bad = node_script(root.path(), "node-bad", "27.0.0");
        let missing = root.path().join("missing-node");

        assert_eq!(
            resolve_with(Ok(None), Some(patched.clone().into_os_string()), None).unwrap(),
            patched
        );
        let error = resolve_with(Ok(None), Some(bad.into_os_string()), None).unwrap_err();
        assert!(error.contains("version mismatch"), "{error}");
        let error = resolve_with(Ok(None), Some(missing.into_os_string()), None).unwrap_err();
        assert!(error.contains("does not point to a file"), "{error}");
    }

    #[test]
    fn explicit_bare_name_is_looked_up_on_path_and_verified() {
        let root = tempfile::tempdir().unwrap();
        node_script(root.path(), "node", "26.14.0");
        let resolved = resolve_with(
            Ok(None),
            Some(OsString::from("node")),
            Some(path_env(root.path())),
        )
        .unwrap();
        assert_eq!(resolved, root.path().join("node"));

        let wrong = tempfile::tempdir().unwrap();
        node_script(wrong.path(), "node", "27.0.0");
        let error = resolve_with(
            Ok(None),
            Some(OsString::from("node")),
            Some(path_env(wrong.path())),
        )
        .unwrap_err();
        assert!(error.contains("version mismatch"), "{error}");

        let error = resolve_with(
            Ok(None),
            Some(OsString::from("node")),
            Some(path_env(&root.path().join("absent"))),
        )
        .unwrap_err();
        assert!(error.contains("is not on PATH"), "{error}");
    }

    #[test]
    fn path_fallback_must_share_the_major_and_names_the_pin_on_failure() {
        let root = tempfile::tempdir().unwrap();
        node_script(root.path(), "node", "26.14.0");
        let resolved = resolve_with(Ok(None), None, Some(path_env(root.path()))).unwrap();
        assert_eq!(resolved, root.path().join("node"));

        let wrong = tempfile::tempdir().unwrap();
        node_script(wrong.path(), "node", "27.0.0");
        let error = resolve_with(Ok(None), None, Some(path_env(wrong.path()))).unwrap_err();
        assert!(error.contains("expected v26.x, got v27.0.0"), "{error}");

        let empty = tempfile::tempdir().unwrap();
        let error = resolve_with(Ok(None), None, Some(path_env(empty.path()))).unwrap_err();
        assert!(error.contains("Node 26.14.0 is not available"), "{error}");
    }

    #[test]
    fn a_hung_version_probe_is_killed_and_reported() {
        let root = tempfile::tempdir().unwrap();
        let slow = script(root.path(), "slow-node", "#!/bin/sh\nsleep 10\n");
        let error =
            verify_version_with_timeout(&slow, std::time::Duration::from_millis(100)).unwrap_err();
        assert!(error.contains("did not respond"), "{error}");
    }
    #[test]
    fn packaged_failure_never_falls_back_to_explicit_or_path() {
        let root = tempfile::tempdir().unwrap();
        let good = node_script(root.path(), "good-node", "26.14.0");
        let error = resolve_with(
            Err("broken packaged runtime".into()),
            Some(good.clone().into_os_string()),
            Some(path_env(root.path())),
        )
        .unwrap_err();
        assert!(error.contains("broken packaged runtime"), "{error}");
    }

    #[test]
    fn transient_version_failures_are_retried_and_only_success_is_cached() {
        let root = tempfile::tempdir().unwrap();
        let path = node_script(root.path(), "mutable-node", "27.0.0");
        let bundled_cache = std::sync::OnceLock::new();
        assert!(bundled_cached(&bundled_cache, Some(path.clone())).is_err());
        fs::write(&path, "#!/bin/sh\necho v26.14.0\n").unwrap();
        assert_eq!(
            bundled_cached(&bundled_cache, Some(path.clone())).unwrap(),
            Some(path.clone())
        );

        let resolve_cache = std::sync::OnceLock::new();
        fs::write(&path, "#!/bin/sh\necho v27.0.0\n").unwrap();
        assert!(resolve_cached(
            &resolve_cache,
            Ok(None),
            Some(path.clone().into_os_string()),
            None
        )
        .is_err());
        fs::write(&path, "#!/bin/sh\necho v26.14.0\n").unwrap();
        assert_eq!(
            resolve_cached(
                &resolve_cache,
                Ok(None),
                Some(path.clone().into_os_string()),
                None
            )
            .unwrap(),
            path
        );
    }
}
