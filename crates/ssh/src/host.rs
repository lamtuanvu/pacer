//! The host runner: `check`, `run`, `fetch`, `upload` and `stream` over `ssh`, plus the remote
//! caller calls (reachability, identity, question, Codex usage) that fold into it.

use crate::{
    control,
    error::{Result, SshError, invalid},
    ops::{Op, control_stop_argv},
    proc::{self, Spec, StdinSource},
    stream::SessionStream,
    target::{HostTarget, new_nonce},
};
use base64::Engine;
use pacer_foundation::Ctx;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs,
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

pub const BEGIN: &str = "__PACER_BEGIN__\n";
const DONE: &str = "__PACER_DONE__=";
pub const MAX_RUN_MS: u64 = 120_000;
pub const MAX_UPLOAD_MS: u64 = 300_000;
pub const MAX_FETCH_MS: u64 = 60_000;
pub const MAX_OUTPUT: usize = 65_536;
/// A fetched bundle is refused above this size (SEC-6).
pub const MAX_BUNDLE_BYTES: u64 = 50 * 1024 * 1024;
/// The runtime upload is refused above this size.
pub const MAX_UPLOAD_BYTES: usize = 256 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunResult {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    /// For operations with a completion marker: the marker was the last line.
    pub completed: bool,
}

impl RunResult {
    pub fn ok(&self) -> bool {
        self.code == 0 && !self.timed_out && self.completed
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostCheckItem {
    pub name: String,
    pub ok: bool,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckReport {
    pub ok: bool,
    pub checks: Vec<HostCheckItem>,
    pub facts: BTreeMap<String, String>,
}

impl CheckReport {
    fn failed(name: &str, detail: &str) -> Self {
        Self {
            ok: false,
            checks: vec![HostCheckItem {
                name: name.into(),
                ok: false,
                detail: detail.into(),
            }],
            facts: BTreeMap::new(),
        }
    }
}

/// What to fetch: `base..branch` of the checkout at `repo`, within a deadline and a size bound.
#[derive(Clone, Copy, Debug)]
pub struct BundleRequest<'a> {
    pub repo: &'a str,
    pub base: &'a str,
    pub branch: &'a str,
    pub timeout_ms: u64,
    pub max_bytes: u64,
}

/// A fetched bundle in a private file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StagedBundle {
    pub path: PathBuf,
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Clone, Debug)]
pub struct SshHost {
    ctx: Ctx,
    pacer_home: PathBuf,
    env: Vec<(OsString, OsString)>,
}

/// `key=value` lines to a map, as the TypeScript `fields`.
fn facts(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

fn pick(all: &BTreeMap<String, String>, keys: &[&str]) -> BTreeMap<String, String> {
    all.iter()
        .filter(|(k, v)| keys.contains(&k.as_str()) && v.len() <= 256)
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// The output after the first line that is the payload marker: login-shell chatter is dropped.
pub fn payload(stdout: &[u8]) -> Option<&[u8]> {
    let marker = BEGIN.as_bytes();
    let mut at = 0;
    while at + marker.len() <= stdout.len() {
        if stdout[at..].starts_with(marker) && (at == 0 || stdout[at - 1] == b'\n') {
            return Some(&stdout[at + marker.len()..]);
        }
        match stdout[at..].iter().position(|b| *b == b'\n') {
            Some(n) => at += n + 1,
            None => break,
        }
    }
    None
}

/// The bundled plugins that serve `op` must be on, before any process starts. `registry.call` and
/// `findAll("hostRunner")` refuse a plugin that is off, with these texts. The remote caller's
/// operations open their session through the host runner, so they need both plugins. A strategy
/// file that cannot be read refuses with the read error.
pub(crate) fn served(ctx: &Ctx, op: &Op) -> Result<()> {
    use pacer_plugin_ops::bundled;
    let on = |id: &str, none: &str| {
        bundled::require(ctx, id, none).map_err(|e| SshError::Unavailable(e.message))
    };
    match op {
        // A reachability probe or host check needs both SSH plugins (`pluginAvailabilityReason`).
        Op::Probe => bundled::ssh_unavailable_reason(ctx)
            .map_or(Ok(()), |text| Err(SshError::Unavailable(text))),
        Op::SetIdentity { .. }
        | Op::Question { .. }
        | Op::CodexUsage { .. }
        | Op::BundleOut { .. } => {
            on(
                "pacer-remote-caller",
                "bundled remote caller plugin is unavailable",
            )?;
            on(
                "pacer-ssh",
                "one distinct SSH host runner provider is required",
            )
        }
        _ => on("pacer-ssh", "bundled SSH host runner provider is required"),
    }
}

impl SshHost {
    /// The child environment is the scrubbed part of `ctx.env`, so a test passes `PATH` with a
    /// stub `ssh` first and a temporary `HOME`.
    pub fn new(ctx: &Ctx) -> Self {
        let env = proc::filter_env(
            ctx.env
                .iter()
                .map(|(k, v)| (OsString::from(k), OsString::from(v))),
        );
        Self {
            ctx: ctx.clone(),
            pacer_home: ctx.pacer_home.clone(),
            env,
        }
    }

    pub fn env(&self) -> &[(OsString, OsString)] {
        &self.env
    }

    fn control_path(&self) -> Result<String> {
        control::control_path(&self.pacer_home)
    }

    fn spec(&self, argv: Vec<String>, timeout_ms: u64, max: u64) -> Spec {
        let mut spec = Spec::new(argv, Duration::from_millis(timeout_ms), max);
        spec.env = self.env.clone();
        spec
    }

    /// Run a fixed operation. `max_bytes` bounds stdout plus stderr after the frame.
    pub fn run(
        &self,
        target: &HostTarget,
        op: &Op,
        timeout_ms: u64,
        max_bytes: usize,
    ) -> Result<RunResult> {
        self.run_with_stdin(target, op, timeout_ms, max_bytes, StdinSource::None)
    }

    fn run_with_stdin(
        &self,
        target: &HostTarget,
        op: &Op,
        timeout_ms: u64,
        max_bytes: usize,
        stdin: StdinSource,
    ) -> Result<RunResult> {
        let limit = if matches!(op, Op::BinaryUpload { .. }) {
            MAX_UPLOAD_MS
        } else {
            MAX_RUN_MS
        };
        if timeout_ms == 0 || timeout_ms > limit || max_bytes == 0 || max_bytes > MAX_OUTPUT {
            return invalid("timeout or output bound");
        }
        served(&self.ctx, op)?;
        let nonce = op.needs_nonce().then(new_nonce);
        let argv = op.argv(target, &self.control_path()?, nonce.as_deref())?;
        let mut spec = self.spec(argv, timeout_ms, (max_bytes + 4096) as u64 + 65_536);
        spec.stdin = stdin;
        let out = proc::run(spec)?;
        if out.code == Some(255) {
            return Err(SshError::ConnectionFailed);
        }
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        let code = out.code.unwrap_or(-1);
        if out.timed_out {
            return Ok(RunResult {
                code,
                stdout: String::new(),
                stderr,
                timed_out: true,
                completed: false,
            });
        }
        if out.overflow {
            return Err(SshError::TooLarge("remote output".into()));
        }
        let body = payload(&out.stdout).ok_or(SshError::NoPayload)?;
        let (body, completed) = match nonce.as_deref() {
            None => (body, true),
            Some(nonce) => {
                let tail = format!("\n{DONE}{nonce}\n");
                match body.strip_suffix(tail.as_bytes()) {
                    Some(rest) => (rest, true),
                    None => (body, false),
                }
            }
        };
        if body.len() + out.stderr.len() > max_bytes {
            return Err(SshError::TooLarge("remote output".into()));
        }
        if nonce.is_some() && code == 0 && !completed {
            return Err(SshError::Incomplete);
        }
        Ok(RunResult {
            code,
            stdout: String::from_utf8_lossy(body).into_owned(),
            stderr,
            timed_out: false,
            completed,
        })
    }

    /// Probe a host (`repo` and `home` both `None`), a checkout, or an account home.
    pub fn check(
        &self,
        target: &HostTarget,
        repo: Option<&str>,
        home: Option<&str>,
    ) -> Result<CheckReport> {
        if repo.is_some() && home.is_some() {
            return invalid("check takes a repo or a home");
        }
        let (op, name, detail) = match (repo, home) {
            (_, Some(h)) => (
                Op::CheckHome { path: h.into() },
                "account home",
                "missing account home",
            ),
            (Some(r), None) => (
                Op::CheckRepo { path: r.into() },
                "checkout",
                "checkout unavailable",
            ),
            (None, None) => (Op::Probe, "ssh", "unreachable"),
        };
        let result = match self.run(target, &op, 50_000, MAX_OUTPUT) {
            Ok(r) => r,
            Err(SshError::ConnectionFailed) => {
                return Ok(CheckReport::failed(name, "connection failed"));
            }
            Err(e) => return Err(e),
        };
        let all = facts(&result.stdout);
        let completed = result.code == 0 && !result.timed_out;
        Ok(match op {
            Op::CheckHome { .. } => CheckReport {
                ok: completed,
                checks: vec![HostCheckItem {
                    name: name.into(),
                    ok: completed,
                    detail: if completed {
                        String::new()
                    } else {
                        detail.into()
                    },
                }],
                facts: BTreeMap::new(),
            },
            Op::Probe => CheckReport {
                ok: completed,
                checks: vec![HostCheckItem {
                    name: name.into(),
                    ok: completed,
                    detail: if completed {
                        String::new()
                    } else {
                        detail.into()
                    },
                }],
                facts: pick(
                    &all,
                    &[
                        "os", "arch", "glibc", "git", "setsid", "script", "tail", "codex", "claude",
                    ],
                ),
            },
            _ => {
                let ok = completed
                    && all.get("exists").is_some_and(|v| v == "1")
                    && all.get("git").is_some_and(|v| v == "1");
                CheckReport {
                    ok,
                    checks: vec![HostCheckItem {
                        name: name.into(),
                        ok,
                        detail: if ok { String::new() } else { detail.into() },
                    }],
                    facts: if completed {
                        pick(&all, &["exists", "git", "origin", "name", "email"])
                    } else {
                        BTreeMap::new()
                    },
                }
            }
        })
    }

    /// `remoteCaller.reachability`: can the host be reached and probed within 15 s.
    pub fn reachable(&self, target: &HostTarget) -> bool {
        self.run(target, &Op::Probe, 15_000, MAX_OUTPUT)
            .is_ok_and(|r| r.code == 0 && !r.timed_out)
    }

    /// `remoteCaller.identity`: set the repo-local git identity of a configured checkout.
    pub fn set_identity(
        &self,
        target: &HostTarget,
        path: &str,
        name: &str,
        email: &str,
    ) -> Result<()> {
        let op = Op::SetIdentity {
            path: path.into(),
            name: name.into(),
            email: email.into(),
        };
        self.expect_ok(target, &op, 50_000, "cannot set the remote identity")
    }

    /// Clone `url` to `path` on the host; the path must not exist.
    pub fn clone_repo(&self, target: &HostTarget, path: &str, url: &str) -> Result<()> {
        let op = Op::Clone {
            path: path.into(),
            url: url.into(),
        };
        self.expect_ok(target, &op, MAX_RUN_MS, "remote clone failed")
    }

    /// Remove a remote task's worktree, run folder and branch.
    pub fn clean(&self, target: &HostTarget, op: &Op) -> Result<()> {
        if !matches!(op, Op::Clean { .. }) {
            return invalid("clean operation");
        }
        self.expect_ok(target, op, MAX_RUN_MS, "remote cleanup failed")
    }

    fn expect_ok(&self, target: &HostTarget, op: &Op, timeout_ms: u64, what: &str) -> Result<()> {
        let result = self.run(target, op, timeout_ms, MAX_OUTPUT)?;
        if result.timed_out {
            return Err(SshError::Timeout);
        }
        if result.code != 0 {
            let first = result.stderr.lines().next().unwrap_or("").trim();
            return Err(SshError::Io(if first.is_empty() {
                what.into()
            } else {
                first.to_owned()
            }));
        }
        Ok(())
    }

    /// `remoteCaller.questionRead`: the task question file, empty when there is none.
    pub fn read_question(&self, target: &HostTarget, dir: &str) -> Result<String> {
        let op = Op::Question { dir: dir.into() };
        let result = self.run(target, &op, 20_000, 8192)?;
        if result.timed_out {
            return Err(SshError::Timeout);
        }
        if result.code != 0 {
            return Err(SshError::Io(
                result
                    .stderr
                    .lines()
                    .next()
                    .unwrap_or("cannot read remote question")
                    .to_owned(),
            ));
        }
        Ok(result.stdout)
    }

    /// `remoteCaller.usageRead`: Codex rate-limit lines from the host.
    pub fn codex_usage(&self, target: &HostTarget, home: Option<&str>) -> Result<String> {
        let op = Op::CodexUsage {
            home: home.map(str::to_owned),
        };
        let result = self.run(target, &op, 60_000, MAX_OUTPUT)?;
        if result.timed_out {
            return Err(SshError::Timeout);
        }
        if result.code != 0 {
            return Err(SshError::Io("cannot read remote usage".into()));
        }
        Ok(result.stdout)
    }

    /// The path of a stored runtime when its hash matches, `None` when it is absent.
    pub fn binary_check(&self, target: &HostTarget, hash: &str) -> Result<Option<String>> {
        let op = Op::BinaryCheck { hash: hash.into() };
        let result = self.run(target, &op, 30_000, 4096)?;
        if result.timed_out {
            return Err(SshError::Timeout);
        }
        if result.code != 0 {
            return Ok(None);
        }
        binary_path(result.stdout.trim(), hash).map(Some)
    }

    /// Store `bytes` as the runtime for its SHA-256. The remote script verifies the hash again;
    /// the bytes travel on stdin as base64, never in argv.
    pub fn binary_upload(&self, target: &HostTarget, bytes: &[u8]) -> Result<String> {
        if bytes.is_empty() || bytes.len() > MAX_UPLOAD_BYTES {
            return Err(SshError::TooLarge("runtime binary".into()));
        }
        let hash: String = Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
        let op = Op::BinaryUpload { hash: hash.clone() };
        let result = self.run_with_stdin(
            target,
            &op,
            MAX_UPLOAD_MS,
            4096,
            StdinSource::Bytes(encoded.into_bytes()),
        )?;
        if result.timed_out {
            return Err(SshError::Timeout);
        }
        if result.code != 0 {
            return Err(SshError::Io(
                "remote binary hash verification failed".into(),
            ));
        }
        binary_path(result.stdout.trim(), &hash)
    }

    /// Download `base..branch` of a remote checkout as a git bundle into a private file under
    /// `staging_dir`. Refused above `max_bytes` (at most 50 MiB). The bundle is not trusted
    /// until [`crate::bundle::verify`] passes.
    pub fn fetch_bundle(
        &self,
        target: &HostTarget,
        request: &BundleRequest<'_>,
        staging_dir: &Path,
    ) -> Result<StagedBundle> {
        let BundleRequest {
            repo,
            base,
            branch,
            timeout_ms,
            max_bytes,
        } = *request;
        if timeout_ms == 0
            || timeout_ms > MAX_FETCH_MS
            || max_bytes == 0
            || max_bytes > MAX_BUNDLE_BYTES
        {
            return invalid("timeout or size bound");
        }
        let op = Op::BundleOut {
            repo: repo.into(),
            base: base.into(),
            branch: branch.into(),
        };
        served(&self.ctx, &op)?;
        let argv = op.argv(target, &self.control_path()?, None)?;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(staging_dir)?;
        let path = staging_dir.join(format!("bundle-{}.part", new_nonce()));
        let file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        let mut spec = self.spec(argv, timeout_ms, max_bytes + 65_536);
        spec.stdout_file = Some(file);
        let outcome = proc::run(spec);
        let finish = |outcome: std::io::Result<proc::Output>| -> Result<StagedBundle> {
            let out = outcome?;
            if out.code == Some(255) {
                return Err(SshError::ConnectionFailed);
            }
            if out.timed_out {
                return Err(SshError::Timeout);
            }
            if out.overflow {
                return Err(SshError::TooLarge("bundle exceeds the size bound".into()));
            }
            if out.code != Some(0) {
                return Err(SshError::Bundle("the remote bundle command failed".into()));
            }
            let (bytes, sha256) = strip_frame(&path)?;
            if bytes == 0 {
                return Err(SshError::Bundle("the remote bundle is empty".into()));
            }
            if bytes > max_bytes {
                return Err(SshError::TooLarge("bundle exceeds the size bound".into()));
            }
            Ok(StagedBundle {
                path: path.clone(),
                bytes,
                sha256,
            })
        };
        let staged = finish(outcome);
        if staged.is_err() {
            let _ = fs::remove_file(&path);
        }
        staged
    }

    /// Open the socket bridge to a run's session. When the stream ends the multiplexing
    /// master behind its control path is stopped.
    pub fn open_stream(
        &self,
        target: &HostTarget,
        dir: &str,
        timeout_ms: u64,
    ) -> Result<SessionStream> {
        if !(2000..=60_000).contains(&timeout_ms) {
            return invalid("stream timeout");
        }
        let op = Op::SessionPipe { dir: dir.into() };
        served(&self.ctx, &op)?;
        let control = self.control_path()?;
        let argv = op.argv(target, &control, None)?;
        let cleanup = control_stop_argv(target, &control)?;
        SessionStream::open(
            argv,
            cleanup,
            self.env.clone(),
            Duration::from_millis(timeout_ms),
        )
    }
}

/// `<home>/.pacer-remote/bin/<hash>/pacer`, absolute and free of control characters.
fn binary_path(path: &str, hash: &str) -> Result<String> {
    let tail = format!("/.pacer-remote/bin/{hash}/pacer");
    if path.starts_with('/') && path.ends_with(&tail) && !crate::target::has_control(path) {
        Ok(path.to_owned())
    } else {
        Err(SshError::Io(
            "remote binary returned an invalid path".into(),
        ))
    }
}

/// Drop login-shell output before the payload marker, rewriting the file in place. Returns the
/// payload size and SHA-256.
fn strip_frame(path: &Path) -> Result<(u64, String)> {
    let mut head = vec![0u8; 65_536 + BEGIN.len()];
    let n = {
        let mut f = fs::File::open(path)?;
        let mut read = 0;
        while read < head.len() {
            let got = f.read(&mut head[read..])?;
            if got == 0 {
                break;
            }
            read += got;
        }
        read
    };
    let offset = {
        let all = &head[..n];
        let rest = payload(all).ok_or(SshError::NoPayload)?;
        n - rest.len()
    };
    let tmp = path.with_extension("bundle");
    let mut src = fs::File::open(path)?;
    std::io::Seek::seek(&mut src, std::io::SeekFrom::Start(offset as u64))?;
    let mut out = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    // Removed on every error path below; disarmed once renamed into place.
    struct Guard<'a>(&'a Path, bool);
    impl Drop for Guard<'_> {
        fn drop(&mut self) {
            if !self.1 {
                let _ = fs::remove_file(self.0);
            }
        }
    }
    let mut guard = Guard(&tmp, false);
    let mut hasher = Sha256::new();
    let mut total = 0u64;
    let mut chunk = [0u8; 64 * 1024];
    loop {
        let got = src.read(&mut chunk)?;
        if got == 0 {
            break;
        }
        hasher.update(&chunk[..got]);
        out.write_all(&chunk[..got])?;
        total += got as u64;
    }
    out.flush()?;
    drop(out);
    fs::rename(&tmp, path)?;
    guard.1 = true;
    Ok((
        total,
        hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
    ))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn the_payload_starts_after_the_marker_line() {
        assert_eq!(payload(b"motd\n__PACER_BEGIN__\nabc"), Some(&b"abc"[..]));
        assert_eq!(payload(b"__PACER_BEGIN__\nx"), Some(&b"x"[..]));
        assert_eq!(payload(b"x__PACER_BEGIN__\nabc"), None);
        assert_eq!(payload(b"nothing"), None);
    }

    #[test]
    fn facts_split_on_the_first_equals() {
        let f = facts("os=Linux\norigin=a=b\nnoise");
        assert_eq!(f["origin"], "a=b");
        assert_eq!(f.len(), 2);
    }

    #[test]
    fn runtime_paths_must_match_the_hash() {
        let hash = "a".repeat(64);
        assert!(binary_path(&format!("/home/u/.pacer-remote/bin/{hash}/pacer"), &hash).is_ok());
        assert!(binary_path("/etc/passwd", &hash).is_err());
        assert!(binary_path(&format!("rel/.pacer-remote/bin/{hash}/pacer"), &hash).is_err());
    }
}
