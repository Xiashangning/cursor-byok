//! The desktop process owner's exit intent and completion state.
use std::process::ExitCode;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Running,
    Stopping,
    Ready,
}

#[derive(Default)]
pub(super) struct DesktopExit {
    phase: Phase,
    code: u8,
}

impl DesktopExit {
    pub(super) fn running(&self) -> bool {
        self.phase == Phase::Running
    }

    pub(super) fn ready(&self) -> bool {
        self.phase == Phase::Ready
    }

    /// Merges requests while cleanup runs; a later success cannot erase a failure
    /// code. Returns true only for the request that acquires cleanup ownership.
    pub(super) fn request(&mut self, code: i32) -> bool {
        if self.ready() {
            return false;
        }
        if code != 0 {
            self.code = u8::try_from(code).unwrap_or(1);
        }
        let start = self.running();
        self.phase = Phase::Stopping;
        start
    }

    pub(super) fn complete(&mut self, failed: bool) {
        if failed {
            self.code = 1;
        }
        self.phase = Phase::Ready;
    }

    pub(super) fn exit_code(&self) -> ExitCode {
        // An event-loop return without completed resource cleanup is failure,
        // regardless of the runtime's (currently always zero) exit code.
        ExitCode::from(if self.ready() { self.code } else { 1 })
    }
}

#[cfg(test)]
#[path = "tests/desktop_exit.rs"]
mod tests;
