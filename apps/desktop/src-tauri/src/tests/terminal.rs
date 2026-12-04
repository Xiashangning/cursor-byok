#![cfg(target_os = "macos")]

use super::*;
use std::{io, os::unix::process::ExitStatusExt, process::ExitStatus};

fn exit_status(code: i32) -> ExitStatus {
    ExitStatus::from_raw(code << 8)
}

#[test]
fn macos_command_is_one_osascript_argument_not_applescript_source() {
    let command = "printf '%s' 'untrusted; \\\"text\\\"'\ndo script \"injected\"";
    let result = open_macos(command, |process| {
        assert_eq!(process.get_program(), "osascript");
        let arguments: Vec<_> = process.get_args().collect();
        assert_eq!(arguments.len(), 4);
        assert_eq!(arguments[0], "-e");
        assert_eq!(arguments[1], TERMINAL_SCRIPT);
        assert_eq!(arguments[2], "--");
        assert_eq!(arguments[3], command);
        assert!(!TERMINAL_SCRIPT.contains(command));
        Ok(exit_status(0))
    });

    assert!(result.is_ok());
}

#[test]
fn macos_nonzero_launcher_status_is_an_ipc_error() {
    let error = open_macos("unused", |_| Ok(exit_status(23))).unwrap_err();

    let message = error.to_string();
    assert!(
        message.contains("osascript exited with status"),
        "{message}"
    );
    assert!(message.contains("23"), "{message}");
}

#[test]
fn macos_launcher_start_failure_is_an_ipc_error() {
    let error = open_macos("unused", |_| {
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "fixture unavailable",
        ))
    })
    .unwrap_err();

    let message = error.to_string();
    assert!(message.contains("failed to launch osascript"), "{message}");
    assert!(message.contains("fixture unavailable"), "{message}");
}
