//! The environment a new terminal would give the user (`src/exec/login-env.ts`):
//! the service's environment run through the user's login shell, so PATH,
//! locale, tool managers and keys exported by the profile reach executors the
//! way they reach a terminal. Values live in memory only.
//!
//! The shell runs in its own session (`posix_spawn` + setsid, A3): with no
//! controlling terminal an interactive shell never starts job control, so a
//! service started from a terminal cannot stall on SIGTTOU.
//!
//! Fixes over B12: the shell comes from the passwd entry of the effective uid
//! (not `$USER`); `OLDPWD` is never passed to the shell; a stale cache entry
//! is re-captured on its TTL. direnv and mise are not run (and never
//! `allow`/`trust` anything); that part of the TypeScript is not ported here.

use crate::procs::kill_tree;
use crate::spawn::{Isolation, Spawn, dev_null, high, spawn};
use nix::sys::signal::Signal;
use nix::sys::wait::{WaitPidFlag, WaitStatus, waitpid};
use nix::unistd::Pid;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub type Env = BTreeMap<String, String>;

const MARKER: &str = "__PACER_LOGIN_ENV__";
const UMASK_MARKER: &str = "__PACER_LOGIN_UMASK__";
/// A fixed command: no user or API text reaches the shell (SEC-5). `exec`
/// skips logout scripts.
const COMMAND: &str =
    "echo __PACER_LOGIN_UMASK__; umask; echo __PACER_LOGIN_ENV__; exec /usr/bin/env -0";
/// Variables whose origin matters: pacer removes the service's values but keeps
/// what the user's profile sets, so they are withheld from the login shell.
pub const PROFILE_KEYS: [&str; 4] = ["NO_COLOR", "FORCE_COLOR", "CLAUDE_CONFIG_DIR", "CODEX_HOME"];
const SHELL_STATE: [&str; 4] = ["_", "PWD", "OLDPWD", "SHLVL"];
pub const TIMEOUT: Duration = Duration::from_secs(5);
const TTL: Duration = Duration::from_secs(60);
const MAX_STDOUT: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub enum TerminalEnv {
    Login {
        env: Env,
        shell: PathBuf,
        /// The login shell's umask (validated octal), or why the service's stays.
        umask: Result<String, String>,
        /// Which of `PROFILE_KEYS` the profile set, as opposed to the service.
        profile_keys: Vec<String>,
    },
    Service {
        reason: String,
    },
}

fn pacer_owned(key: &str) -> bool {
    key == "HOME" || key.starts_with("PACER_")
}

fn disabled(service: &Env) -> bool {
    service
        .get("PACER_LOGIN_ENV")
        .cloned()
        .or_else(|| std::env::var("PACER_LOGIN_ENV").ok())
        .as_deref()
        == Some("off")
}

/// `$SHELL` when it is an absolute existing path, else the shell of the
/// effective uid's passwd entry.
pub fn login_shell(service: &Env) -> Option<PathBuf> {
    let passwd = nix::unistd::User::from_uid(nix::unistd::geteuid())
        .ok()
        .flatten()
        .map(|u| u.shell);
    [service.get("SHELL").map(PathBuf::from), passwd]
        .into_iter()
        .flatten()
        .find(|p| p.is_absolute() && p.exists())
}

fn spawn_env_of(service: &Env) -> Env {
    service
        .iter()
        .filter(|(k, _)| {
            !k.starts_with("PACER_") && !PROFILE_KEYS.contains(&k.as_str()) && *k != "OLDPWD"
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

fn cache_key(shell: &Path, cwd: &Path, spawn_env: &Env) -> String {
    let mut hasher = Sha256::new();
    hasher.update(serde_json::json!([shell, cwd, spawn_env]).to_string());
    hex::encode(hasher.finalize())
}

/// `env -0` output after the marker; profile output before it is ignored.
pub fn parse_login_env(stdout: &str) -> Option<Env> {
    let at = stdout.find(&format!("{MARKER}\n"))?;
    let rest = &stdout[at + MARKER.len() + 1..];
    let name = regex::Regex::new("^[A-Za-z_][A-Za-z0-9_]*$").ok()?;
    let env: Env = rest
        .split('\0')
        .filter_map(|entry| {
            let eq = entry.find('=').filter(|&i| i > 0)?;
            let key = &entry[..eq];
            (name.is_match(key) && !SHELL_STATE.contains(&key))
                .then(|| (key.to_string(), entry[eq + 1..].to_string()))
        })
        .collect();
    (!env.is_empty()).then_some(env)
}

/// The umask printed before the environment, only if a strict 3-4 digit octal.
pub fn parse_login_umask(stdout: &str) -> Option<String> {
    let start = stdout.find(&format!("{UMASK_MARKER}\n"))?;
    let end = stdout.find(&format!("{MARKER}\n"))?;
    let from = start + UMASK_MARKER.len() + 1;
    if end < from {
        return None;
    }
    let mask = stdout[from..end].trim();
    (matches!(mask.len(), 3 | 4) && mask.bytes().all(|b| (b'0'..=b'7').contains(&b)))
        .then(|| mask.to_string())
}

/// Login-shell variables over the service's, then pacer's own on top.
pub fn compose(service: &Env, login: &Env) -> Env {
    let mut env = service.clone();
    env.extend(
        login
            .iter()
            .filter(|(k, _)| !pacer_owned(k))
            .map(|(k, v)| (k.clone(), v.clone())),
    );
    env.extend(
        service
            .iter()
            .filter(|(k, _)| pacer_owned(k))
            .map(|(k, v)| (k.clone(), v.clone())),
    );
    env
}

/// An executable named `name` on `path_var`, as an absolute path.
pub fn on_path(path_var: &str, name: &str) -> Option<PathBuf> {
    path_var
        .split(':')
        .filter(|d| !d.is_empty() && Path::new(d).is_absolute())
        .map(|d| Path::new(d).join(name))
        .find(|file| {
            std::fs::metadata(file)
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

struct Group(Option<Pid>);

impl Group {
    /// Non-blocking reap; true once the leader has ended.
    fn reaped(&mut self) -> bool {
        let Some(pid) = self.0 else { return true };
        match waitpid(pid, Some(WaitPidFlag::WNOHANG)) {
            Ok(WaitStatus::StillAlive) | Err(nix::errno::Errno::EINTR) => false,
            _ => {
                self.0 = None;
                true
            }
        }
    }

    fn kill(&mut self) {
        if let Some(pid) = self.0.take() {
            kill_tree(pid.as_raw(), Signal::SIGKILL);
            std::thread::spawn(move || {
                let _ = waitpid(pid, None);
            });
        }
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.kill();
    }
}

enum Captured {
    Found { env: Env, umask: Option<String> },
    Failed(String),
}

fn capture(shell: &Path, spawn_env: &Env, cwd: &Path) -> Captured {
    let fail = |text: &str| Captured::Failed(text.to_string());
    let Ok(null) = dev_null().map(OwnedFd::from).and_then(high) else {
        return fail("the login shell could not be started");
    };
    let Ok((reader, writer)) = std::io::pipe() else {
        return fail("the login shell could not be started");
    };
    let Ok(writer) = high(OwnedFd::from(writer)) else {
        return fail("the login shell could not be started");
    };
    let mut env: Vec<(String, String)> = vec![("PWD".into(), cwd.display().to_string())];
    env.extend(spawn_env.iter().map(|(k, v)| (k.clone(), v.clone())));
    // posix_spawn has no chdir: `cd` in the fixed /bin/sh wrapper.
    let argv = [
        "sh".to_string(),
        "-c".into(),
        r#"cd -- "$1" || exit 126; shift; exec "$@""#.into(),
        "sh".into(),
        cwd.display().to_string(),
        shell.display().to_string(),
        "-l".into(),
        "-i".into(),
        "-c".into(),
        COMMAND.into(),
    ];
    let pid = match spawn(&Spawn {
        exe: Path::new("/bin/sh"),
        argv: &argv,
        env: &env,
        fds: &[(null.as_fd(), 0), (writer.as_fd(), 1), (null.as_fd(), 2)],
        isolation: Isolation::Session,
    }) {
        Ok(pid) => pid,
        Err(e) => return Captured::Failed(format!("the login shell could not be started: {e}")),
    };
    drop(writer);
    let mut group = Group(Some(pid));
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let mut limited = reader.take(MAX_STDOUT as u64 + 1);
        let _ = limited.read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    let deadline = Instant::now() + TIMEOUT;
    let out = match rx.recv_timeout(TIMEOUT) {
        Ok(out) => out,
        Err(_) => {
            group.kill();
            return fail(&format!(
                "the login shell did not finish within {}s",
                TIMEOUT.as_secs()
            ));
        }
    };
    if out.len() > MAX_STDOUT {
        group.kill();
        return fail("the login shell printed too much output");
    }
    while !group.reaped() {
        if Instant::now() >= deadline {
            group.kill();
            return fail(&format!(
                "the login shell did not finish within {}s",
                TIMEOUT.as_secs()
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let text = String::from_utf8_lossy(&out);
    match parse_login_env(&text) {
        Some(env) => Captured::Found {
            env,
            umask: parse_login_umask(&text),
        },
        None => fail("the login shell printed no environment"),
    }
}

struct Entry {
    at: Instant,
    found: Option<(Env, Option<String>)>,
    reason: String,
}

/// The cache. Failures are cached too, so a hanging profile costs one timeout
/// per TTL rather than one per launch.
#[derive(Default)]
pub struct LoginEnv {
    cache: Mutex<HashMap<String, Entry>>,
    known: Mutex<HashMap<String, String>>,
    capture_lock: Mutex<()>,
}

impl LoginEnv {
    pub fn new() -> Self {
        Self::default()
    }

    /// The base environment for an executor started in `cwd`. May run a login
    /// shell (single-flight); falls back to the service's environment, with a
    /// reason, when that is not possible.
    pub fn terminal_env(&self, service: &Env, cwd: &Path) -> TerminalEnv {
        if disabled(service) {
            return TerminalEnv::Service {
                reason: "disabled by PACER_LOGIN_ENV=off".into(),
            };
        }
        let Some(shell) = login_shell(service) else {
            return TerminalEnv::Service {
                reason: "no login shell is configured".into(),
            };
        };
        let spawn_env = spawn_env_of(service);
        let key = cache_key(&shell, cwd, &spawn_env);
        let fresh = |cache: &HashMap<String, Entry>| {
            cache
                .get(&key)
                .filter(|e| e.at.elapsed() < TTL)
                .map(|e| (e.found.clone(), e.reason.clone()))
        };
        let hit = fresh(&self.cache.lock().unwrap_or_else(|e| e.into_inner()));
        let (found, reason) = match hit {
            Some(hit) => hit,
            None => {
                let _one = self.capture_lock.lock().unwrap_or_else(|e| e.into_inner());
                // Another caller may have captured while we waited.
                let again = fresh(&self.cache.lock().unwrap_or_else(|e| e.into_inner()));
                again.unwrap_or_else(|| {
                    let (found, reason) = match capture(&shell, &spawn_env, cwd) {
                        Captured::Found { env, umask } => (Some((env, umask)), String::new()),
                        Captured::Failed(reason) => (None, reason),
                    };
                    let mut known = self.known.lock().unwrap_or_else(|e| e.into_inner());
                    match &found {
                        Some((env, _)) => {
                            let path = compose(service, env)
                                .get("PATH")
                                .cloned()
                                .unwrap_or_default();
                            known.insert(key.clone(), path);
                        }
                        None => {
                            known.remove(&key);
                        }
                    }
                    self.cache.lock().unwrap_or_else(|e| e.into_inner()).insert(
                        key.clone(),
                        Entry {
                            at: Instant::now(),
                            found: found.clone(),
                            reason: reason.clone(),
                        },
                    );
                    (found, reason)
                })
            }
        };
        let Some((login, mask)) = found else {
            return TerminalEnv::Service { reason };
        };
        let profile_keys = PROFILE_KEYS
            .iter()
            .filter(|k| login.contains_key(**k))
            .map(|k| k.to_string())
            .collect();
        TerminalEnv::Login {
            env: compose(service, &login),
            shell,
            umask: mask.ok_or_else(|| "the login shell printed no valid umask".to_string()),
            profile_keys,
        }
    }

    /// The last login PATH read for this environment, kept past the TTL. Never
    /// spawns anything.
    pub fn cached_path(&self, service: &Env, cwd: &Path) -> Option<String> {
        if disabled(service) {
            return None;
        }
        let shell = login_shell(service)?;
        let key = cache_key(&shell, cwd, &spawn_env_of(service));
        self.known
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .cloned()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn parses_env_after_the_marker_and_drops_shell_state() {
        let out = format!(
            "profile noise\n{UMASK_MARKER}\n0022\n{MARKER}\nPATH=/a:/b\0PWD=/x\0OLDPWD=/y\0FOO=bar=baz\0bad name=1\0"
        );
        let env = parse_login_env(&out).unwrap();
        assert_eq!(env.get("PATH").unwrap(), "/a:/b");
        assert_eq!(env.get("FOO").unwrap(), "bar=baz");
        assert!(!env.contains_key("PWD") && !env.contains_key("OLDPWD"));
        assert_eq!(parse_login_umask(&out).as_deref(), Some("0022"));
        assert_eq!(parse_login_umask(&out.replace("0022", "99")), None);
        assert_eq!(parse_login_env("no marker"), None);
    }

    #[test]
    fn compose_keeps_pacer_owned_values_from_the_service() {
        let service: Env = [("HOME", "/h"), ("PACER_X", "1"), ("A", "svc")]
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let login: Env = [
            ("HOME", "/other"),
            ("PACER_X", "2"),
            ("A", "login"),
            ("B", "b"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let out = compose(&service, &login);
        assert_eq!(out["HOME"], "/h");
        assert_eq!(out["PACER_X"], "1");
        assert_eq!(out["A"], "login");
        assert_eq!(out["B"], "b");
    }
}
