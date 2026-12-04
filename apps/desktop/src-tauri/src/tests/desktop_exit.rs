use super::*;

#[test]
fn normal_and_repeated_quit_acquire_cleanup_once() {
    let mut exit = DesktopExit::default();
    assert!(exit.running());
    assert!(exit.request(0));
    assert!(!exit.ready());
    assert!(!exit.request(0));
    exit.complete(false);
    assert!(exit.ready());
    assert!(!exit.request(0));
    assert_eq!(exit.exit_code(), ExitCode::SUCCESS);
}

#[test]
fn explicit_error_is_not_erased_by_later_normal_quit() {
    let mut exit = DesktopExit::default();
    assert!(exit.request(7));
    assert!(!exit.request(0));
    exit.complete(false);
    assert_eq!(exit.exit_code(), ExitCode::from(7));
}

#[test]
fn incomplete_cleanup_cannot_report_success() {
    let mut exit = DesktopExit::default();
    assert!(exit.request(0));
    assert_eq!(exit.exit_code(), ExitCode::FAILURE);
    assert!(!exit.ready());
}

/// Bounded replacement for `Command::output()`. A compiler or fixture that
/// hangs must fail this test instead of blocking the whole test process.
fn output_within(
    mut command: std::process::Command,
    directory: &std::path::Path,
    label: &str,
    timeout: std::time::Duration,
) -> std::process::Output {
    let program = command.get_program().to_string_lossy().into_owned();
    let stdout_path = directory.join(format!("{label}.stdout"));
    let stderr_path = directory.join(format!("{label}.stderr"));
    let mut child = command
        .stdout(std::fs::File::create(&stdout_path).unwrap())
        .stderr(std::fs::File::create(&stderr_path).unwrap())
        .spawn()
        .unwrap_or_else(|error| {
            panic!("cannot run {program:?} for the exit-code fixture: {error}")
        });
    let deadline = std::time::Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{program:?} did not finish within {timeout:?}");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    std::process::Output {
        status,
        stdout: std::fs::read(stdout_path).unwrap(),
        stderr: std::fs::read(stderr_path).unwrap(),
    }
}

#[test]
fn production_exit_code_reaches_an_isolated_os_process() {
    // Compile only the real std-only exit state into a disposable executable:
    // its main returns the same ExitCode as desktop::run without launching UI.
    let directory = std::env::temp_dir().join(format!(
        "b51-exit-code-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&directory).unwrap();
    let source = directory.join("fixture.rs");
    let binary = directory.join("fixture");
    let module = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/desktop_exit.rs");
    std::fs::write(
        &source,
        format!(
            r#"
#[path = {module:?}]
mod desktop_exit;
fn main() -> std::process::ExitCode {{
    let mut exit = desktop_exit::DesktopExit::default();
    let failed = std::env::args().nth(1).as_deref() == Some("failed");
    exit.request(0);
    exit.complete(failed);
    exit.exit_code()
}}
"#
        ),
    )
    .unwrap();
    // Resolve the compiler the build used instead of assuming `rustc` is on
    // PATH; a missing compiler must name itself in the failure.
    let compiler = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let mut compile = std::process::Command::new(compiler);
    compile
        .args(["--edition=2021", "-Awarnings"])
        .arg(&source)
        .arg("-o")
        .arg(&binary);
    let compiled = output_within(
        compile,
        &directory,
        "compile",
        std::time::Duration::from_secs(120),
    );
    assert!(
        compiled.status.success(),
        "{}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    for (argument, expected) in [("success", 0), ("failed", 1)] {
        let mut run = std::process::Command::new(&binary);
        run.arg(argument);
        let status = output_within(
            run,
            &directory,
            argument,
            std::time::Duration::from_secs(30),
        )
        .status;
        assert_eq!(status.code(), Some(expected), "{argument}");
    }
    std::fs::remove_dir_all(directory).unwrap();
}
