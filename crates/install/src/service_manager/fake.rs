//! A file-backed stand-in for launchd and systemd, for tests. Compiled only under the cargo
//! feature `test-seams`.
//!
//! State lives under a root directory so a second process (an `_update-apply` child) sees the
//! same jobs: `jobs/<label>.json` holds the registered file and the state, `events.log` is an
//! append-only list of `<op> <label>` lines, and a file `fail/<op>` makes the next `<op>` fail
//! once (and is consumed). An opt-in `record-calls` marker enables `calls.log` for attempted
//! mutations and state queries. Bootstrapping a job "starts" it with this process's id.
use super::{JobState, ServiceError, ServiceManager};
use crate::guard::Guard;
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

pub struct Fake {
    guard: Guard,
    root: PathBuf,
    kind: &'static str,
}

impl Fake {
    pub fn new(guard: Guard, root: PathBuf) -> Self {
        Self {
            guard,
            root,
            kind: "fake",
        }
    }

    /// Behave as `launchd` (plist registrations) or `systemd` (unit registrations) for the
    /// code that tells them apart.
    pub fn with_kind(mut self, kind: &'static str) -> Self {
        self.kind = kind;
        self
    }

    /// The pid a started job reports: the one in `<root>/pid` when a test names the process
    /// that stands for the running service, else this process's own.
    fn job_pid(&self) -> u32 {
        fs::read_to_string(self.root.join("pid"))
            .ok()
            .and_then(|t| t.trim().parse().ok())
            .unwrap_or_else(std::process::id)
    }

    fn job(&self, label: &str) -> PathBuf {
        self.root
            .join("jobs")
            .join(format!("{}.json", sanitize(label)))
    }

    fn call(&self, op: &str, label: &str) -> Result<(), ServiceError> {
        if !self.root.join("record-calls").is_file() {
            return Ok(());
        }
        self.guard
            .check_path(&self.root.join("calls.log"), "record a manager call")?;
        self.log("calls.log", op, label)
    }

    fn event(&self, op: &str, label: &str) -> Result<(), ServiceError> {
        self.log("events.log", op, label)
    }

    fn log(&self, file: &str, op: &str, label: &str) -> Result<(), ServiceError> {
        fs::create_dir_all(&self.root)?;
        let mut log = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.root.join(file))?;
        writeln!(log, "{op} {label}")?;
        Ok(())
    }

    fn injected_failure(&self, op: &str, label: &str) -> Result<(), ServiceError> {
        let marker = self.root.join("fail").join(op);
        if marker.exists() {
            let _ = fs::remove_file(&marker);
            self.event(&format!("{op}-failed"), label)?;
            return Err(ServiceError::Failed(format!("fake {op} failed (injected)")));
        }
        Ok(())
    }

    fn write(&self, label: &str, state: &JobState, file: &str) -> Result<(), ServiceError> {
        fs::create_dir_all(self.root.join("jobs"))?;
        let body = serde_json::json!({
            "loaded": state.loaded, "running": state.running, "pid": state.pid, "file": file,
        });
        fs::write(self.job(label), body.to_string())?;
        Ok(())
    }

    fn read(&self, label: &str) -> Option<(JobState, String)> {
        let value: serde_json::Value =
            serde_json::from_slice(&fs::read(self.job(label)).ok()?).ok()?;
        Some((
            JobState {
                loaded: value["loaded"].as_bool()?,
                running: value["running"].as_bool()?,
                pid: value["pid"].as_u64().map(|p| p as u32),
            },
            value["file"].as_str()?.to_owned(),
        ))
    }

    /// The `<op> <label>` lines recorded so far.
    pub fn events(root: &Path) -> Vec<String> {
        fs::read_to_string(root.join("events.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// Make the next `op` (`bootstrap`, `bootout`, `restart`) fail once.
    pub fn fail_next(root: &Path, op: &str) -> std::io::Result<()> {
        fs::create_dir_all(root.join("fail"))?;
        fs::write(root.join("fail").join(op), "")
    }

    /// Mark a loaded job as not running (a crash or an unhealthy start).
    pub fn stop(&self, label: &str) -> Result<(), ServiceError> {
        if let Some((mut state, file)) = self.read(label) {
            state.running = false;
            state.pid = None;
            self.write(label, &state, &file)?;
        }
        Ok(())
    }
}

fn sanitize(label: &str) -> String {
    label
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "._-".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect()
}

impl ServiceManager for Fake {
    fn kind(&self) -> &'static str {
        self.kind
    }

    fn bootstrap(&self, label: &str, definition: &Path) -> Result<(), ServiceError> {
        self.call("bootstrap", label)?;
        self.guard.check_label(label, "bootstrap a fake job")?;
        super::check_definition(&self.guard, label, definition)?;
        self.injected_failure("bootstrap", label)?;
        if self.read(label).is_some_and(|(state, _)| state.loaded) {
            return Err(ServiceError::Failed(format!("{label} is already loaded")));
        }
        if !definition.is_file() {
            return Err(ServiceError::Failed(format!(
                "no such file: {}",
                definition.display()
            )));
        }
        let state = JobState {
            loaded: true,
            running: true,
            pid: Some(self.job_pid()),
        };
        self.write(label, &state, &definition.display().to_string())?;
        self.event("bootstrap", label)
    }

    fn bootout(&self, label: &str) -> Result<(), ServiceError> {
        self.call("bootout", label)?;
        self.guard.check_label(label, "boot out a fake job")?;
        self.injected_failure("bootout", label)?;
        match fs::remove_file(self.job(label)) {
            Ok(()) => self.event("bootout", label),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Err(ServiceError::Failed(format!("{label} is not loaded")))
            }
            Err(error) => Err(error.into()),
        }
    }

    fn daemon_reload(&self, label: &str) -> Result<(), ServiceError> {
        self.guard.check_label(label, "reload a fake job")?;
        self.injected_failure("daemon-reload", label)?;
        self.event("daemon-reload", label)
    }

    fn restart(&self, label: &str) -> Result<(), ServiceError> {
        self.call("restart", label)?;
        self.guard.check_label(label, "restart a fake job")?;
        self.injected_failure("restart", label)?;
        let (mut state, file) = self
            .read(label)
            .ok_or_else(|| ServiceError::Failed(format!("{label} is not loaded")))?;
        state.running = true;
        state.pid = Some(self.job_pid());
        self.write(label, &state, &file)?;
        self.event("restart", label)
    }

    fn state(&self, label: &str) -> Result<JobState, ServiceError> {
        self.call("state", label)?;
        Ok(self.read(label).map(|(state, _)| state).unwrap_or_default())
    }
}
