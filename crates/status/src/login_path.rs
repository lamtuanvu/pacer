//! The service's login PATH cache (`src/exec/login-env.ts`): run the user's
//! login shell to learn the PATH a terminal would give, and cache it briefly so
//! status can read it without waiting on a shell. Only the composed PATH is
//! kept (the plan's slice); values live in memory only, never logged.

use pacer_js_json::stringify as js_stringify;
use serde_json::json;
use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

// Marker strings copied from src/exec/login-env.ts at HEAD.
const MARKER: &str = "__PACER_LOGIN_ENV__";
// A fixed command: no user or API text reaches the shell (SEC-5). `exec`
// skips logout scripts.
const COMMAND: &str =
    "echo __PACER_LOGIN_UMASK__; umask; echo __PACER_LOGIN_ENV__; exec /usr/bin/env -0";
/// `PROFILE_KEYS` (login-env.ts:33): variables withheld from the login shell
/// so their presence in its output means the profile set them.
const PROFILE_KEYS: [&str; 4] = ["NO_COLOR", "FORCE_COLOR", "CLAUDE_CONFIG_DIR", "CODEX_HOME"];
const LOGIN_ENV_TIMEOUT: Duration = Duration::from_millis(5000);
const TTL: Duration = Duration::from_millis(60_000);
const MAX_STDOUT: usize = 4 * 1024 * 1024;
const NAME_RE: &str = "^[A-Za-z_][A-Za-z0-9_]*$";
/// `SHELL_STATE` (login-env.ts:44): state of the shell, not the profile.
const SHELL_STATE: [&str; 4] = ["_", "PWD", "OLDPWD", "SHLVL"];

fn regex() -> Option<regex::Regex> {
    regex::Regex::new(NAME_RE).ok()
}

/// `pacerOwned` (login-env.ts:46): pacer's own coordinates and capabilities.
fn pacer_owned(key: &str) -> bool {
    key == "HOME" || key.starts_with("PACER_")
}

/// `loginDisabled` (login-env.ts:188).
fn login_disabled(env: &HashMap<String, String>) -> bool {
    let from_ctx = env.get("PACER_LOGIN_ENV").map(String::as_str);
    let from_os = std::env::var("PACER_LOGIN_ENV").ok();
    let value = from_ctx.or(from_os.as_deref());
    value == Some("off")
}

/// `loginShell` (login-env.ts:54-59): `$SHELL` if absolute and existing,
/// else the account's shell from the passwd database.
pub fn login_shell(env: &HashMap<String, String>) -> Option<PathBuf> {
    for candidate in [
        env.get("SHELL").map(String::as_str),
        passwd_shell().as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        let p = PathBuf::from(candidate);
        if p.is_absolute() && p.exists() {
            return Some(p);
        }
    }
    None
}

fn passwd_shell() -> Option<String> {
    // Safe port of `os.userInfo().shell` (no unsafe): match the current
    // user's login name ($USER / $LOGNAME) in /etc/passwd and take the
    // account shell. This is the fallback only when $SHELL is unset or
    // not an existing absolute path.
    let name = std::env::var("USER")
        .ok()
        .or_else(|| std::env::var("LOGNAME").ok())?;
    let content = std::fs::read_to_string("/etc/passwd").ok()?;
    let prefix = format!("{name}:");
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix(&prefix) {
            let mut fields = rest.split(':');
            fields.next();
            fields.next();
            fields.next();
            fields.next();
            fields.next();
            return fields.next().map(str::to_string);
        }
    }
    None
}

/// `spawnEnvOf` (login-env.ts:189): the service env the login shell sees.
fn spawn_env_of(service: &HashMap<String, String>) -> HashMap<String, String> {
    service
        .iter()
        .filter(|(k, _)| !k.starts_with("PACER_") && !PROFILE_KEYS.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// `cacheKey` (login-env.ts:191): sha256 of the fixed input, so the cache
/// never holds the service environment's values as keys.
fn cache_key(shell: &Path, cwd: &Path, spawn_env: &HashMap<String, String>) -> String {
    use sha2::{Digest, Sha256};
    let mut entries: Vec<(&String, &String)> = spawn_env.iter().collect();
    entries.sort_by(|a, b| a.0.cmp(b.0));
    let arr: serde_json::Value = json!([
        shell.display().to_string(),
        cwd.display().to_string(),
        entries
            .iter()
            .map(|(k, v)| json!([k, v]))
            .collect::<Vec<_>>(),
    ]);
    let text = js_stringify(&arr);
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    hex::encode(hasher.finalize())
}

/// `parseLoginEnv` (login-env.ts:62-72): `env -0` output after the marker;
/// profile output before it is ignored.
fn parse_login_env(stdout: &str) -> Option<HashMap<String, String>> {
    let marker = format!("{MARKER}\n");
    let at = stdout.find(&marker)?;
    let rest = &stdout[at + marker.len()..];
    let name = regex()?;
    let mut env = HashMap::new();
    for entry in rest.split('\0') {
        // Skip entries without `=` and empty keys, matching TS `eq > 0`.
        let Some(eq) = entry.find('=') else { continue };
        if eq == 0 {
            continue;
        }
        let key = &entry[..eq];
        let value = &entry[eq + 1..];
        if name.is_match(key) && !SHELL_STATE.contains(&key) {
            env.insert(key.to_string(), value.to_string());
        }
    }
    if env.is_empty() { None } else { Some(env) }
}

/// `composeTerminalEnv(service, login).PATH` (login-env.ts:92-97): login
/// variables over the service's, then pacer's own on top.
fn compose_path(service: &HashMap<String, String>, login: &HashMap<String, String>) -> String {
    let mut env = service.clone();
    for (k, v) in login {
        if !pacer_owned(k) {
            env.insert(k.clone(), v.clone());
        }
    }
    for (k, v) in service {
        if pacer_owned(k) {
            env.insert(k.clone(), v.clone());
        }
    }
    env.get("PATH").cloned().unwrap_or_default()
}

/// `POSIX_SPAWN_SETSID`: the child calls `setsid()` before exec. The `libc`
/// crate only defines it for Linux; Darwin's `<spawn.h>` value is 0x0400.
#[cfg(target_os = "linux")]
const SPAWN_SETSID: nix::libc::c_int = nix::libc::POSIX_SPAWN_SETSID as nix::libc::c_int;
#[cfg(target_vendor = "apple")]
const SPAWN_SETSID: nix::libc::c_int = 0x0400;

/// The shell's child pid, which is also its session id and process group id
/// (`setsid`), while it has not been reaped. Owned by one place so that a
/// signal is only ever sent to a group whose leader is still unreaped: a
/// zombie leader keeps the pid from being reused.
struct GroupKill {
    leader: Mutex<Option<nix::unistd::Pid>>,
}

impl GroupKill {
    fn new(pid: nix::unistd::Pid) -> Self {
        Self {
            leader: Mutex::new(Some(pid)),
        }
    }

    /// Non-blocking reap. True once the leader has exited and been reaped
    /// (the group is disarmed under the same lock `kill` takes).
    fn try_reap(&self) -> bool {
        use nix::sys::wait::{WaitPidFlag, waitpid};
        let mut leader = self.leader.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(pid) = *leader else {
            return true;
        };
        match waitpid(pid, Some(WaitPidFlag::WNOHANG)) {
            Ok(nix::sys::wait::WaitStatus::StillAlive) => false,
            Err(nix::errno::Errno::EINTR) => false,
            _ => {
                *leader = None;
                true
            }
        }
    }

    /// `killTree(-pid)`: SIGKILL the whole group, then reap the leader off
    /// the async threads. No-op once disarmed.
    fn kill(&self) {
        let pid = self
            .leader
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(pid) = pid {
            let _ = nix::sys::signal::killpg(pid, nix::sys::signal::Signal::SIGKILL);
            std::thread::spawn(move || {
                let _ = nix::sys::wait::waitpid(pid, None);
            });
        }
    }
}

impl Drop for GroupKill {
    fn drop(&mut self) {
        self.kill();
    }
}

fn cstring(s: impl Into<Vec<u8>>) -> Result<std::ffi::CString, String> {
    std::ffi::CString::new(s).map_err(|_| "the login shell environment contains a NUL".to_string())
}

/// Start `/bin/sh -c 'cd "$1" && exec "$@"' sh CWD SHELL -l -i -c COMMAND` in
/// a NEW SESSION through `posix_spawn(POSIX_SPAWN_SETSID)`: no controlling
/// terminal, so an interactive shell never starts job control (it would
/// `tcsetpgrp` on `/dev/tty` and stop on SIGTTOU when the service itself runs
/// in a terminal). TypeScript gets the same from `detached: true`. The
/// workspace forbids `unsafe`, so `pre_exec` + `setsid` is out; `posix_spawn`
/// has no chdir action, hence the `cd` in the wrapper. stdin and stderr are
/// `/dev/null`, stdout is the returned pipe, the environment is exactly
/// `env`. Returns the child pid and the read end.
fn spawn_in_new_session(
    shell: &Path,
    cwd: &Path,
    env: &HashMap<String, String>,
) -> Result<(nix::unistd::Pid, std::os::fd::OwnedFd), String> {
    use nix::spawn::{PosixSpawnAttr, PosixSpawnFileActions, PosixSpawnFlags, posix_spawn};
    use nix::sys::signal::{SigSet, Signal};
    use std::os::fd::{AsRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    let fail = |what: &str, e: &dyn std::fmt::Display| {
        format!("the login shell could not be started: {what}: {e}")
    };
    let devnull = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/null")
        .map_err(|e| fail("/dev/null", &e))?;
    let (reader, writer) = std::io::pipe().map_err(|e| fail("pipe", &e))?;
    let (reader, writer): (OwnedFd, OwnedFd) = (reader.into(), writer.into());
    let mut actions = PosixSpawnFileActions::init().map_err(|e| fail("file actions", &e))?;
    actions
        .add_dup2(devnull.as_raw_fd(), 0)
        .and_then(|()| actions.add_dup2(writer.as_raw_fd(), 1))
        .and_then(|()| actions.add_dup2(devnull.as_raw_fd(), 2))
        .map_err(|e| fail("file actions", &e))?;
    let mut attr = PosixSpawnAttr::init().map_err(|e| fail("attributes", &e))?;
    // Like std's Command: default signal dispositions and an empty mask.
    let mut default = SigSet::empty();
    for sig in [
        Signal::SIGPIPE,
        Signal::SIGHUP,
        Signal::SIGINT,
        Signal::SIGQUIT,
        Signal::SIGTERM,
    ] {
        default.add(sig);
    }
    attr.set_sigdefault(&default)
        .map_err(|e| fail("attributes", &e))?;
    attr.set_sigmask(&SigSet::empty())
        .map_err(|e| fail("attributes", &e))?;
    attr.set_flags(
        PosixSpawnFlags::POSIX_SPAWN_SETSIGDEF
            | PosixSpawnFlags::POSIX_SPAWN_SETSIGMASK
            | PosixSpawnFlags::from_bits_retain(SPAWN_SETSID),
    )
    .map_err(|e| fail("attributes", &e))?;
    let sh = c"/bin/sh";
    let args = [
        cstring("sh")?,
        cstring("-c")?,
        cstring(r#"cd -- "$1" || exit 126; shift; exec "$@""#)?,
        cstring("sh")?,
        cstring(cwd.as_os_str().as_bytes())?,
        cstring(shell.as_os_str().as_bytes())?,
        cstring("-l")?,
        cstring("-i")?,
        cstring("-c")?,
        cstring(COMMAND)?,
    ];
    let envp = env
        .iter()
        .map(|(k, v)| cstring(format!("{k}={v}")))
        .collect::<Result<Vec<_>, _>>()?;
    let pid =
        posix_spawn(sh, &actions, &attr, &args, &envp).map_err(|e| fail("posix_spawn", &e))?;
    drop(writer);
    Ok((pid, reader))
}

/// Run the login shell and learn the PATH it would set (the `capture`
/// reduced to the composed PATH). stdin `/dev/null`, stdout piped and capped
/// at 4 MiB, stderr discarded (profile output must not reach the service
/// log), its own session (and so process group), and one 5 s deadline that
/// covers the read and the exit.
async fn capture(
    shell: &Path,
    spawn_env: &HashMap<String, String>,
    cwd: &Path,
) -> Result<String, String> {
    use nix::fcntl::{FcntlArg, OFlag, fcntl};
    let mut env: HashMap<String, String> = HashMap::new();
    env.insert("PWD".to_string(), cwd.to_string_lossy().into_owned());
    env.extend(spawn_env.iter().map(|(k, v)| (k.clone(), v.clone())));
    let (pid, reader) = spawn_in_new_session(shell, cwd, &env)?;
    let group = GroupKill::new(pid);
    let stdout = fcntl(&reader, FcntlArg::F_SETFL(OFlag::O_NONBLOCK))
        .map_err(std::io::Error::from)
        .and_then(|_| tokio::net::unix::pipe::Receiver::from_owned_fd(reader))
        .map_err(|e| format!("the login shell could not be started: {e}"))?;
    let run = async {
        use tokio::io::AsyncReadExt;
        let mut buf: Vec<u8> = Vec::new();
        let mut stdout = stdout;
        let mut limited = (&mut stdout).take((MAX_STDOUT + 1) as u64);
        let _ = limited.read_to_end(&mut buf).await;
        let overflow = buf.len() > MAX_STDOUT;
        if !overflow {
            while !group.try_reap() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        (buf, overflow)
    };
    let (out, overflow) = match tokio::time::timeout(LOGIN_ENV_TIMEOUT, run).await {
        Err(_) => {
            group.kill();
            return Err(format!(
                "the login shell did not finish within {}s",
                LOGIN_ENV_TIMEOUT.as_secs()
            ));
        }
        Ok(done) => done,
    };
    if overflow {
        group.kill();
        return Err("the login shell printed too much output".to_string());
    }
    // A clean exit: the leader is reaped and the group disarmed.
    let text = String::from_utf8_lossy(&out);
    match parse_login_env(&text) {
        Some(login) => Ok(compose_path(spawn_env, &login)),
        None => Err("the login shell printed no environment".to_string()),
    }
}

fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

struct Entry {
    at: f64,
}

/// `terminalEnv` / `cachedLoginPath` port for the login PATH (login-env.ts:
/// 193-233). `warm` may spawn a login shell; `cached` never does.
pub struct LoginPaths {
    cache: Mutex<HashMap<String, Entry>>,
    known: Mutex<HashMap<String, String>>,
    spawn_serial: tokio::sync::Mutex<()>,
}

impl LoginPaths {
    pub fn new() -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            cache: Mutex::new(HashMap::new()),
            known: Mutex::new(HashMap::new()),
            spawn_serial: tokio::sync::Mutex::new(()),
        })
    }

    /// `terminalEnv(service, {cwd})` reduced to the PATH it records. Spawns
    /// nothing when `PACER_LOGIN_ENV=off`, when there is no login shell, or
    /// when a fresh entry for the key already exists (failures are cached,
    /// login-env.ts:211). Single-flight per key.
    pub async fn warm(&self, service_env: &HashMap<String, String>, cwd: &Path) {
        if login_disabled(service_env) {
            return;
        }
        let Some(shell) = login_shell(service_env) else {
            return;
        };
        let spawn_env = spawn_env_of(service_env);
        let key = cache_key(&shell, cwd, &spawn_env);
        let now = now_ms();
        {
            let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
            cache.retain(|_, e| now - e.at < TTL.as_millis() as f64);
            if let Some(entry) = cache.get(&key)
                && now - entry.at < TTL.as_millis() as f64
            {
                return;
            }
        }
        let _guard = self.spawn_serial.lock().await;
        {
            let cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(entry) = cache.get(&key)
                && now - entry.at < TTL.as_millis() as f64
            {
                return;
            }
        }
        let outcome = capture(&shell, &spawn_env, cwd).await;
        match outcome {
            Ok(path) => {
                self.known
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(key.clone(), path);
                self.cache
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(key, Entry { at: now });
            }
            Err(_) => {
                self.known
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&key);
                self.cache
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(key, Entry { at: now });
            }
        }
    }

    /// `cachedLoginPath` (login-env.ts:229-234): never spawns. Returns the
    /// last login PATH for this service environment, kept past the TTL.
    pub fn cached(&self, service_env: &HashMap<String, String>, cwd: &Path) -> Option<String> {
        if login_disabled(service_env) {
            return None;
        }
        let shell = login_shell(service_env)?;
        let key = cache_key(&shell, cwd, &spawn_env_of(service_env));
        self.known
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
            .cloned()
    }
}

/// `onPath` (login-env.ts:111-118): an executable named `name` on `PATH`
/// as an absolute path. Skips relative entries and non-executable files.
pub fn on_path(path_var: &str, name: &str) -> Option<PathBuf> {
    for dir in path_var.split(':') {
        if dir.is_empty() || !Path::new(dir).is_absolute() {
            continue;
        }
        let file = Path::new(dir).join(name);
        if let Ok(meta) = std::fs::metadata(&file)
            && meta.is_file()
            && meta.permissions().mode() & 0o111 != 0
        {
            return Some(file);
        }
    }
    None
}
