use std::cell::Cell;

use super::*;

struct Invocation {
    code: ExitCode,
    stdout: String,
    stderr: String,
    started: bool,
}

async fn invoke(args: &[&str], serve_result: Result<()>) -> Invocation {
    let args = args.iter().map(|arg| OsString::from(*arg));
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let started = Cell::new(false);
    let code = run(args, &mut stdout, &mut stderr, || {
        started.set(true);
        async move { serve_result }
    })
    .await;
    Invocation {
        code,
        stdout: String::from_utf8(stdout).unwrap(),
        stderr: String::from_utf8(stderr).unwrap(),
        started: started.get(),
    }
}

#[tokio::test]
async fn help_writes_stdout_and_exits_successfully_without_starting() {
    for flag in ["-h", "--help"] {
        let invocation = invoke(&[flag], Ok(())).await;

        assert_eq!(invocation.code, ExitCode::SUCCESS);
        assert_eq!(invocation.stdout, HELP);
        assert!(invocation.stderr.is_empty());
        assert!(!invocation.started);
    }
}

#[tokio::test]
async fn unknown_argument_writes_stderr_and_exits_unsuccessfully_without_starting() {
    let invocation = invoke(&["--unknown"], Ok(())).await;

    assert_eq!(invocation.code, ExitCode::FAILURE);
    assert!(invocation.stdout.is_empty());
    assert!(invocation.stderr.contains("unknown argument '--unknown'"));
    assert!(invocation.stderr.contains(USAGE));
    assert!(!invocation.started);
}

#[tokio::test]
async fn empty_arguments_preserve_server_exit_semantics() {
    let success = invoke(&[], Ok(())).await;
    assert_eq!(success.code, ExitCode::SUCCESS);
    assert!(success.started);
    assert!(success.stdout.is_empty());
    assert!(success.stderr.is_empty());

    let failure = invoke(
        &[],
        Err(cursor_server::Error::Config(
            "invalid listen address".into(),
        )),
    )
    .await;
    assert_eq!(failure.code, ExitCode::FAILURE);
    assert!(failure.started);
    assert!(failure.stdout.is_empty());
    assert!(failure.stderr.contains("invalid listen address"));
}

#[tokio::test]
async fn help_has_no_filesystem_startup_side_effects() {
    let directory = tempfile::tempdir().unwrap();
    let data_dir = directory.path().join("data");
    let startup_data_dir = data_dir.clone();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();

    let code = run(
        [OsString::from("--help")],
        &mut stdout,
        &mut stderr,
        || async move {
            std::fs::create_dir_all(startup_data_dir).unwrap();
            Ok(())
        },
    )
    .await;

    assert_eq!(code, ExitCode::SUCCESS);
    assert!(!data_dir.exists());
    assert_eq!(fs_entries(directory.path()), 0);
}

fn fs_entries(path: &std::path::Path) -> usize {
    std::fs::read_dir(path).unwrap().count()
}
