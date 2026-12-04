//! Shared policy for child processes that outlive a graceful stop deadline.

use std::{io, process::ExitStatus, time::Duration};

#[cfg(unix)]
unsafe extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
}
#[cfg(unix)]
const SIGKILL: i32 = 9;

/// Signal a process group created by this server, while its leader is still
/// unreaped. Callers must not pass a group after `try_wait` observed the exit.
pub(crate) fn kill_process_group(group: Option<u32>) {
    #[cfg(unix)]
    if let Some(group) = group {
        // SAFETY: `kill` is async-signal-safe, and the negative target is the
        // pgid this process created with `process_group(0)` and has not reaped.
        unsafe {
            kill(-(group as i32), SIGKILL);
        }
    }
    #[cfg(not(unix))]
    let _ = group;
}

/// Poll a killed child until it exits. On a wait error the caller keeps
/// ownership of the child and must retain it instead of dropping it.
pub(crate) fn reap_until_exit<C, W>(child: &mut C, poll: Duration, mut wait: W) -> io::Result<()>
where
    W: FnMut(&mut C) -> io::Result<Option<ExitStatus>>,
{
    loop {
        match wait(child) {
            Ok(Some(_)) => return Ok(()),
            Ok(None) => std::thread::sleep(poll),
            Err(error) => return Err(error),
        }
    }
}

/// Text of a panic payload without requiring a concrete panic type.
pub(crate) fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_string()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "non-string panic payload".to_string()
    }
}
