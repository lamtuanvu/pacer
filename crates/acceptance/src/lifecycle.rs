//! Stopping a service the way launchd does, and the runtime seams.
use crate::sandbox::{Service, release_group};
use nix::{
    sys::signal::{Signal, kill},
    unistd::Pid,
};
use std::{
    process::ExitStatus,
    time::{Duration, Instant},
};

impl Service {
    /// Sends SIGTERM to the service process alone (not its group: agents it started must
    /// outlive it) and waits up to `within` for it to exit. `None` when it is still running;
    /// the sandbox kills it on drop.
    pub fn terminate(&mut self, within: Duration) -> Option<ExitStatus> {
        let pid = i32::try_from(self.pid).ok()?;
        kill(Pid::from_raw(pid), Signal::SIGTERM).ok()?;
        let end = Instant::now() + within;
        loop {
            if let Ok(Some(status)) = self.child_mut().try_wait() {
                // Reaped: its pid, and so its group id, may be reused from now on.
                release_group(self.pid);
                return Some(status);
            }
            if Instant::now() >= end {
                return None;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Sends SIGKILL to the service process alone: a crash, with no shutdown code running.
    /// `None` when it did not die within `within`.
    pub fn kill_hard(&mut self, within: Duration) -> Option<ExitStatus> {
        let pid = i32::try_from(self.pid).ok()?;
        kill(Pid::from_raw(pid), Signal::SIGKILL).ok()?;
        let end = Instant::now() + within;
        loop {
            if let Ok(Some(status)) = self.child_mut().try_wait() {
                release_group(self.pid);
                return Some(status);
            }
            if Instant::now() >= end {
                return None;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[cfg(feature = "test-seams")]
impl crate::Sandbox {
    /// Registers the runtime's `probe` loop in every service started afterwards, configured by
    /// `spec` (see `pacer_runtime::seams`: `panic=N`, `hang=S`, `every_ms=N`, `deadline_ms=N`).
    pub fn seam_probe(&mut self, spec: &str) {
        self.set_env("PACER_TEST_SEAM_PROBE", spec);
    }
}
