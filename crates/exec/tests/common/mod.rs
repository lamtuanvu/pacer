#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]
//! Shared fixtures: a temp world, a scripted stub agent and a started wrapper.

use nix::sys::signal::{Signal, kill, killpg};
use nix::unistd::Pid;
use pacer_exec::client::{AttemptClient, ConnectError};
use pacer_exec::driver::{ProfileRecord, SessionSpec};
use pacer_exec::frames::FromWrapper;
use pacer_exec::launch::{self, Launch};
use pacer_exec::procs::Reaper;
use pacer_exec::start::start_attempt;
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The `pacer` stand-in carrying the attempt plumbing. Override with
/// `PACER_EXEC_TEST_EXE` to run the same scenarios through a real `pacer`
/// binary built with `--features test-seams`.
pub fn exe() -> PathBuf {
    std::env::var_os("PACER_EXEC_TEST_EXE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_pacer-exec-testbin")))
}

pub struct Fx {
    pub root: tempfile::TempDir,
    pub dir: PathBuf,
    pub cwd: PathBuf,
    /// Where stub scripts write what they saw (outside the run dir).
    pub out: PathBuf,
    pub reaper: Reaper,
    pub wrapper: Option<i32>,
    scripts: usize,
}

pub fn env_base() -> BTreeMap<String, String> {
    [("PATH", "/usr/bin:/bin"), ("LANG", "C")]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

impl Fx {
    pub fn new() -> Self {
        Self::under(tempfile::tempdir().unwrap())
    }

    pub fn under(root: tempfile::TempDir) -> Self {
        let cwd = root.path().join("work");
        let out = root.path().join("out");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&out).unwrap();
        let dir = root.path().join("runs/t1/1");
        Self {
            root,
            dir,
            cwd,
            out,
            reaper: Reaper::default(),
            wrapper: None,
            scripts: 0,
        }
    }

    pub fn script(&mut self, body: &str) -> PathBuf {
        self.scripts += 1;
        let path = self.root.path().join(format!("stub{}.sh", self.scripts));
        std::fs::write(
            &path,
            format!("#!/bin/sh\nOUT={}\n{body}\n", self.out.display()),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    pub fn launch(&mut self, body: &str) -> Launch {
        let script = self.script(body);
        Launch {
            driver: "fake".into(),
            argv: vec!["/bin/sh".into(), script.display().to_string()],
            cwd: self.cwd.clone(),
            env_names: Default::default(),
            profile: ProfileRecord::Autonomous,
            session: SessionSpec::New { id: None },
            socket: PathBuf::new(),
            umask: None,
            secrets: false,
            journal_cap_bytes: None,
            stop_grace_ms: Some(300),
        }
    }

    pub fn start(&mut self, launch: Launch) -> i32 {
        self.start_with(launch, env_base(), None)
    }

    pub fn start_with(
        &mut self,
        launch: Launch,
        env: BTreeMap<String, String>,
        secrets: Option<BTreeMap<String, String>>,
    ) -> i32 {
        let mut launch = launch;
        launch.secrets = secrets.is_some();
        // Sockets live under the fixture's own temp dir, never `$TMPDIR/pacer-<uid>`.
        let runtime = self.root.path().join("rt");
        launch::prepare_in(&self.dir, launch, &|k| {
            (k == "PACER_RUNTIME_DIR").then(|| runtime.display().to_string())
        })
        .unwrap();
        let started = start_attempt(
            &exe(),
            &self.dir,
            &env,
            secrets.as_ref(),
            Some(&self.reaper),
        )
        .unwrap();
        self.wrapper = Some(started.pid);
        started.pid
    }

    pub fn socket(&self) -> PathBuf {
        Launch::read(&self.dir).unwrap().socket
    }

    pub fn wait_file(&self, name: &str) -> String {
        let path = self.dir.join(name);
        wait_until(&format!("{name} appears"), Duration::from_secs(20), || {
            path.exists()
        });
        std::fs::read_to_string(path).unwrap()
    }

    pub fn wait_exit(&self) -> i32 {
        self.wait_file("exit").trim().parse().unwrap()
    }

    pub fn connect(&self) -> AttemptClient {
        let path = self.socket();
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            match AttemptClient::connect(&path) {
                Ok(c) => return c,
                Err(ConnectError::Absent | ConnectError::Refused) if Instant::now() < end => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(e) => panic!("connect: {e:?}"),
            }
        }
    }

    /// Connect and say hello, retrying while the previous connection's close
    /// has not been noticed yet (`busy`). Returns the client and the frames up
    /// to and including `live`.
    pub fn attach(&self, from_seq: u64) -> (AttemptClient, Vec<FromWrapper>) {
        for _ in 0..100 {
            let mut client = self.connect();
            client.hello(from_seq).unwrap();
            let frames = Self::until(&mut client, |f| {
                matches!(f, FromWrapper::Live { .. } | FromWrapper::Error { .. })
            });
            match frames.last() {
                Some(FromWrapper::Live { .. }) => return (client, frames),
                // Only `busy` is the close race; anything else is a real refusal.
                Some(FromWrapper::Error { code, .. }) if code == "busy" => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                other => panic!("attach was refused: {other:?}"),
            }
        }
        panic!("could not attach");
    }

    /// Frames until `pred` matches one, or the connection ends.
    pub fn until(
        client: &mut AttemptClient,
        mut pred: impl FnMut(&FromWrapper) -> bool,
    ) -> Vec<FromWrapper> {
        let mut seen = Vec::new();
        let end = Instant::now() + Duration::from_secs(20);
        while Instant::now() < end {
            match client.next(Duration::from_millis(200)) {
                Ok(Some(f)) => {
                    let done = pred(&f);
                    seen.push(f);
                    if done {
                        return seen;
                    }
                }
                Ok(None) => {}
                Err(_) => return seen,
            }
        }
        panic!("timed out; frames so far: {seen:?}");
    }

    pub fn child(&self) -> Option<serde_json::Value> {
        serde_json::from_slice(&std::fs::read(self.dir.join("child")).ok()?).ok()
    }

    pub fn child_pgid(&self) -> Option<i32> {
        self.child()?["pgid"].as_i64().map(|p| p as i32)
    }

    pub fn out_file(&self, name: &str) -> String {
        std::fs::read_to_string(self.out.join(name)).unwrap_or_default()
    }
}

impl Drop for Fx {
    /// Signals only what this fixture spawned: the wrapper's session and the
    /// agent group recorded in `child`.
    fn drop(&mut self) {
        if let Some(pgid) = self.child_pgid() {
            let _ = killpg(Pid::from_raw(pgid), Signal::SIGKILL);
        }
        if let Some(pid) = self.wrapper {
            let _ = killpg(Pid::from_raw(pid), Signal::SIGKILL);
            let _ = kill(Pid::from_raw(pid), Signal::SIGKILL);
        }
        self.reaper.poll();
    }
}

pub fn wait_until(what: &str, timeout: Duration, mut pred: impl FnMut() -> bool) {
    let end = Instant::now() + timeout;
    while Instant::now() < end {
        if pred() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("timed out waiting for {what}");
}

pub fn group_alive(pgid: i32) -> bool {
    pacer_exec::procs::group_exists(pgid)
}

pub fn pid_alive(pid: i32) -> bool {
    pacer_exec::procs::lookup(pid).is_some_and(|p| !p.is_dead())
}

pub fn read_all(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(read_all(&path));
        } else if let Ok(bytes) = std::fs::read(&path) {
            out.push((path, bytes));
        }
    }
    out
}
