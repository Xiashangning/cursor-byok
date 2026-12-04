use super::*;
use std::ffi::OsString;

fn runtime_file(directory: &Path, name: &str) -> PathBuf {
    let path = directory.join(name);
    std::fs::write(&path, b"pinned runtime").unwrap();
    path
}

fn search_path(directory: &Path) -> Option<OsString> {
    Some(env::join_paths([directory]).unwrap())
}

#[test]
fn maps_every_supported_desktop_target() {
    let cases = [
        ("macos", "aarch64", "aarch64-apple-darwin"),
        ("macos", "x86_64", "x86_64-apple-darwin"),
        ("linux", "aarch64", "aarch64-unknown-linux-gnu"),
        ("linux", "x86_64", "x86_64-unknown-linux-gnu"),
    ];
    for (os, arch, expected) in cases {
        let asset = RuntimeAsset::for_platform(os, arch).unwrap();
        assert_eq!(asset.target, expected);
        assert_eq!(asset.sha256.len(), 64, "{expected}");
    }
    assert!(RuntimeAsset::for_platform("linux", "x86").is_none());
    assert!(RuntimeAsset::for_platform("windows", "aarch64").is_none());
    assert!(RuntimeAsset::for_platform("windows", "x86_64").is_none());
}

#[test]
fn manifest_pins_one_version_for_every_target() {
    assert_eq!(version(), "2.9.8");
    assert_eq!(major_version(), "2");
    let asset = RuntimeAsset::for_platform("linux", "x86_64").unwrap();
    assert_eq!(asset.archive_name(), "deno-x86_64-unknown-linux-gnu.zip");
    assert_eq!(
        asset.download_url(),
        "https://github.com/denoland/deno/releases/download/v2.9.8/deno-x86_64-unknown-linux-gnu.zip"
    );
    assert_eq!(asset.executable_name(), "deno");
    for target in [("macos", "aarch64"), ("linux", "aarch64")] {
        assert_eq!(
            RuntimeAsset::for_platform(target.0, target.1)
                .unwrap()
                .executable_name(),
            "deno",
            "{:?}",
            target
        );
    }
}

#[test]
fn packaged_runtime_wins_over_explicit_and_path() {
    let directory = tempfile::tempdir().unwrap();
    let packaged = runtime_file(directory.path(), "packaged-deno");
    let explicit = runtime_file(directory.path(), "explicit-deno");
    let on_path = runtime_file(directory.path(), PATH_EXECUTABLE);

    let resolved = resolve_with(
        Ok(Some(packaged.clone())),
        Some(explicit.into_os_string()),
        search_path(directory.path()),
    )
    .unwrap();

    assert_eq!(resolved, packaged);
    assert_ne!(resolved, on_path);
}

#[test]
fn invalid_packaged_runtime_does_not_fall_back() {
    let directory = tempfile::tempdir().unwrap();
    let explicit = runtime_file(directory.path(), "explicit-deno");

    let error = resolve_with(
        Err("packaged Deno version mismatch".into()),
        Some(explicit.into_os_string()),
        search_path(directory.path()),
    )
    .unwrap_err();

    assert!(error.contains("version mismatch"), "{error}");
}

#[test]
fn explicit_runtime_wins_over_path() {
    let directory = tempfile::tempdir().unwrap();
    let explicit = runtime_file(directory.path(), "explicit-deno");
    let on_path = runtime_file(directory.path(), PATH_EXECUTABLE);

    let resolved = resolve_with(
        Ok(None),
        Some(explicit.clone().into_os_string()),
        search_path(directory.path()),
    )
    .unwrap();

    assert_eq!(resolved, explicit);
    assert_ne!(resolved, on_path);
}

#[test]
fn explicit_bare_name_is_looked_up_on_path() {
    // POSIX PATH semantics: a bare name is joined to each entry as-is.
    let directory = tempfile::tempdir().unwrap();
    let on_path = runtime_file(directory.path(), "custom-deno");

    let resolved = resolve_with(
        Ok(None),
        Some(OsString::from("custom-deno")),
        search_path(directory.path()),
    )
    .unwrap();

    assert_eq!(resolved, on_path);
}

#[test]
fn path_is_the_last_fallback() {
    let directory = tempfile::tempdir().unwrap();
    let on_path = runtime_file(directory.path(), PATH_EXECUTABLE);

    assert_eq!(
        resolve_with(Ok(None), None, search_path(directory.path())).unwrap(),
        on_path
    );
}

#[test]
fn missing_explicit_path_is_an_error_not_a_path_lookup() {
    let directory = tempfile::tempdir().unwrap();
    runtime_file(directory.path(), PATH_EXECUTABLE);
    let missing = directory.path().join("missing-deno");

    let error = resolve_with(
        Ok(None),
        Some(missing.clone().into_os_string()),
        search_path(directory.path()),
    )
    .unwrap_err();

    assert!(error.contains("does not point to a file"), "{error}");
    assert!(error.contains("missing-deno"), "{error}");
}

#[test]
fn missing_runtime_names_every_source() {
    let directory = tempfile::tempdir().unwrap();

    let error = resolve_with(Ok(None), None, search_path(directory.path())).unwrap_err();

    assert!(error.contains("no packaged runtime"), "{error}");
    assert!(error.contains(EXECUTABLE_ENV), "{error}");
    assert!(error.contains("PATH"), "{error}");
}

#[test]
fn require_flag_turns_a_missing_runtime_into_a_startup_error() {
    let missing = Err("Deno 2.9.8 is not available".to_string());

    let error = preflight_with(true, missing).unwrap_err();
    assert!(error.starts_with(REQUIRE_ENV), "{error}");
    assert!(error.contains("not available"), "{error}");

    assert!(preflight_with(false, Err("missing".into())).is_ok());
    assert!(preflight_with(true, Ok(PathBuf::from("/deno"))).is_ok());
}

/// POSIX-only probe contract: `verify_version` accepts any patch of the pinned
/// major and rejects another major.
#[cfg(unix)]
#[test]
fn packaged_runtime_must_report_the_pinned_major() {
    use std::os::unix::fs::PermissionsExt;

    let directory = tempfile::tempdir().unwrap();
    let deno = directory.path().join("deno");
    std::fs::write(
        &deno,
        format!("#!/bin/sh\necho 'deno {} (stable, release)'\n", version()),
    )
    .unwrap();
    std::fs::set_permissions(&deno, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(verify_version(&deno), Ok(()));
    assert_eq!(bundled_with(Some(deno.clone())), Ok(Some(deno.clone())));

    std::fs::write(&deno, "#!/bin/sh\necho 'deno 2.1.0 (stable, release)'\n").unwrap();
    assert_eq!(verify_version(&deno), Ok(()));
    std::fs::write(&deno, "#!/bin/sh\necho 'deno 3.0.0 (stable, release)'\n").unwrap();
    let error = verify_version(&deno).unwrap_err();
    assert!(error.contains("version mismatch"), "{error}");
    assert!(bundled_with(Some(deno)).is_err());
}

#[test]
fn unconfigured_packaged_runtime_is_none() {
    assert_eq!(bundled_with(None), Ok(None));
}

/// The packaged name the desktop build produces for every supported target.
fn packaged_executable() -> &'static str {
    "deno"
}

/// Runs `fetch-deno.mjs --print-name` with `arguments` and returns the staged
/// file name it prints. The script resolves the pin from
/// `server/deno-runtime.json`, so an unlisted target fails here instead of
/// printing a guessed name.
fn printed_name(script: &Path, arguments: &[&str]) -> String {
    let output = Command::new("node")
        .arg(script)
        .arg("--print-name")
        .args(arguments)
        .output()
        .unwrap_or_else(|error| panic!("cannot run node {}: {error}", script.display()));
    assert!(
        output.status.success(),
        "{} {} failed ({}): {}",
        script.display(),
        arguments.join(" "),
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    );
    String::from_utf8(output.stdout)
        .expect("fetch-deno.mjs --print-name printed invalid UTF-8")
        .trim()
        .to_string()
}

/// The `PATH` fallback for every supported target.
fn path_executable() -> &'static str {
    "deno"
}

fn host_target() -> &'static str {
    RuntimeAsset::current()
        .expect("the test host is a supported desktop target")
        .target
}

#[test]
fn packaged_name_matches_the_archive_member() {
    assert_eq!(packaged_executable(), PACKAGED_EXECUTABLE);
    assert_eq!(path_executable(), PATH_EXECUTABLE);

    for (os, arch) in [
        ("macos", "aarch64"),
        ("macos", "x86_64"),
        ("linux", "aarch64"),
        ("linux", "x86_64"),
    ] {
        let asset = RuntimeAsset::for_platform(os, arch).unwrap();
        assert_eq!(packaged_executable(), asset.executable_name());
        assert_eq!(path_executable(), asset.executable_name());
    }
}

/// The packaged file name is produced by the desktop build: `fetch-deno.mjs`
/// stages the archive member under `src-tauri/resources/deno`, and the bundle
/// config maps that directory to the `deno` resource the desktop shell resolves
/// as `deno/<PACKAGED_EXECUTABLE>`. Every supported triple is checked by running
/// the script's read-only `--print-name` mode, so the JS name rule and the Rust
/// expectation are compared as output rather than as source text.
#[test]
fn packaging_script_and_bundle_agree_on_the_runtime_name() {
    let desktop = Path::new(env!("CARGO_MANIFEST_DIR")).join("../apps/desktop");
    let script = desktop.join("scripts/fetch-deno.mjs");
    let bundle: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(desktop.join("src-tauri/tauri.bundle.conf.json")).unwrap(),
    )
    .unwrap();

    for (os, arch) in [
        ("macos", "aarch64"),
        ("macos", "x86_64"),
        ("linux", "aarch64"),
        ("linux", "x86_64"),
    ] {
        let asset = RuntimeAsset::for_platform(os, arch).unwrap();
        assert_eq!(packaged_executable(), "deno", "{os}/{arch}");
        assert_eq!(
            printed_name(&script, &["--target", asset.target]),
            "deno",
            "fetch-deno.mjs stages a different name for {os}/{arch}"
        );
    }
    assert_eq!(packaged_executable(), PACKAGED_EXECUTABLE);
    let error = Command::new("node")
        .arg(&script)
        .arg("--print-name")
        .args(["--target", "aarch64-pc-windows-msvc"])
        .output()
        .unwrap();
    assert!(!error.status.success());
    assert!(
        String::from_utf8_lossy(&error.stderr).contains("unsupported Deno target"),
        "{}",
        String::from_utf8_lossy(&error.stderr)
    );

    // `--print-name` runs before any directory or archive is touched, so it
    // must not create the staging or cache directory it was pointed at. A
    // name printed after `mkdirSync` fails here.
    let scratch = tempfile::tempdir().unwrap();
    let output = scratch.path().join("deno");
    let cache = scratch.path().join("cache");
    assert_eq!(
        printed_name(
            &script,
            &[
                "--target",
                host_target(),
                "--output-dir",
                output.to_str().unwrap(),
                "--cache-dir",
                cache.to_str().unwrap(),
            ],
        ),
        PACKAGED_EXECUTABLE
    );
    assert!(
        !output.exists() && !cache.exists(),
        "fetch-deno.mjs --print-name wrote to --output-dir/--cache-dir"
    );

    assert_eq!(bundle["bundle"]["resources"]["resources/deno"], "deno");
    assert_eq!(bundle["bundle"]["resources"]["resources/node"], "node");
    assert_eq!(
        bundle["bundle"]["resources"]["resources/local-loop"],
        "local-loop"
    );
}

/// POSIX-only timeout contract: the probe kills and reaps a hanging runtime
/// within its budget.
#[cfg(unix)]
#[test]
fn probe_timeout_kills_a_hung_runtime() {
    use std::os::unix::fs::PermissionsExt;

    let directory = tempfile::tempdir().unwrap();
    let deno = directory.path().join("deno");
    std::fs::write(&deno, "#!/bin/sh\nexec sleep 10\n").unwrap();
    std::fs::set_permissions(&deno, std::fs::Permissions::from_mode(0o755)).unwrap();

    let started = Instant::now();
    let error = verify_version_with_timeout(&deno, Duration::from_millis(100)).unwrap_err();
    assert!(error.contains("did not respond"), "{error}");
    assert!(started.elapsed() < Duration::from_secs(2));
}
