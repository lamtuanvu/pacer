//! Bounded argv-only git children with the TypeScript git environment allowlist.
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_workflow::defs::internal;
use std::{
    io::{Read, Write},
    os::unix::process::CommandExt,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

// Synchronous lock bodies keep registration bound to the lock on this thread.
thread_local! {
    static MERGE_LOCK: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}
pub(crate) fn under_lock<T>(name: &str, body: impl FnOnce() -> T) -> T {
    struct Restore(Option<String>);
    impl Drop for Restore {
        fn drop(&mut self) {
            MERGE_LOCK.with(|slot| slot.replace(self.0.take()));
        }
    }
    let _restore = Restore(MERGE_LOCK.with(|slot| slot.replace(Some(name.into()))));
    body()
}

#[cfg(feature = "test-seams")]
static HELPER: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// Pin direct library fixtures to the native helper rather than their libtest executable.
#[cfg(feature = "test-seams")]
pub fn set_helper_executable(path: std::path::PathBuf) {
    let _ = HELPER.set(path);
}
fn helper_executable() -> std::io::Result<std::path::PathBuf> {
    #[cfg(feature = "test-seams")]
    if let Some(path) = HELPER.get() {
        return Ok(path.clone());
    }
    std::env::current_exe()
}

/// Internal argv-only helper. Nothing can execute until the owner releases stdin.
pub fn helper(args: &[String]) -> i32 {
    let Some(parent) = args
        .first()
        .and_then(|p| p.parse::<i32>().ok())
        .filter(|p| *p > 1)
    else {
        return 2;
    };
    #[cfg(target_os = "linux")]
    if nix::sys::prctl::set_pdeathsig(nix::sys::signal::Signal::SIGKILL).is_err() {
        return 1;
    }
    if nix::unistd::getppid().as_raw() != parent {
        return 1;
    }
    let mut gate = [0];
    if std::io::stdin().read_exact(&mut gate).is_err()
        || gate != [1]
        || nix::unistd::getppid().as_raw() != parent
        || args.len() < 2
    {
        return 1;
    }
    // Exec keeps the registered PID and start identity. Git must never read the gate.
    let error = Command::new("git")
        .args(&args[1..])
        .env_remove("PACER_HOME")
        .env_remove("PACER_LOGIN_ENV")
        .stdin(Stdio::null())
        .exec();
    eprintln!("pacer: git exec failed: {error}");
    1
}

pub struct Output {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}
pub fn clean(raw: &str) -> String {
    let line = raw.trim().lines().next().unwrap_or("");
    match regex::Regex::new(r"/(?:Users|Volumes|home|tmp)/[^\s:]+") {
        Ok(re) => re.replace_all(line, "<path>").into_owned(),
        Err(_) => "git failed".into(),
    }
}
fn allowed(k: &str) -> bool {
    if k.starts_with("PACER_") || matches!(k, "GIT_DIR" | "GIT_WORK_TREE" | "GIT_INDEX_FILE") {
        return false;
    }
    k.starts_with("GIT_")
        || k.starts_with("GH_")
        || k.starts_with("GCM_")
        || k.starts_with("SSH_")
        || k.ends_with("_CA_BUNDLE")
        || matches!(
            k,
            "PATH"
                | "HOME"
                | "ALL_PROXY"
                | "NODE_EXTRA_CA_CERTS"
                | "http_proxy"
                | "https_proxy"
                | "HTTP_PROXY"
                | "HTTPS_PROXY"
                | "no_proxy"
                | "NO_PROXY"
                | "LANG"
                | "LC_ALL"
        )
}
fn drain(mut stream: impl Read + Send + 'static) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stream.read_to_end(&mut bytes);
        String::from_utf8_lossy(&bytes).into_owned()
    })
}
pub fn run(ctx: &Ctx, top: &str, args: &[&str], timeout: Duration) -> Result<Output, CoreError> {
    let lock = MERGE_LOCK.with(|slot| slot.borrow().clone());
    let mut cmd = if lock.is_some() {
        let mut helper = Command::new(helper_executable().map_err(internal)?);
        helper
            .arg("_workflow-git")
            .arg(std::process::id().to_string());
        helper
    } else {
        Command::new("git")
    };
    cmd.arg("-C")
        .arg(top)
        .args(args)
        .env_clear()
        .envs(ctx.env.iter().filter(|(k, _)| allowed(k)))
        .env("HOME", &ctx.home)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "true")
        .stdin(if lock.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    if lock.is_some() {
        cmd.env("PACER_HOME", &ctx.pacer_home)
            .env("PACER_LOGIN_ENV", "off");
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| CoreError::new(Code::Unavailable, e.to_string()))?;
    if let Some(name) = lock {
        let release = pacer_foundation::lock::record_child(ctx, &name, child.id())
            .map_err(internal)
            .and_then(|()| {
                child
                    .stdin
                    .take()
                    .ok_or_else(|| internal("missing git gate"))?
                    .write_all(&[1])
                    .map_err(internal)
            });
        if let Err(error) = release {
            // Closing the pipe prevents execution even if registration failed.
            drop(child.stdin.take());
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
    }
    let stdout = child.stdout.take().map(drain);
    let stderr = child.stderr.take().map(drain);
    let start = Instant::now();
    let code = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.code().unwrap_or(137),
            Ok(None) if start.elapsed() < timeout => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                if let Ok(pid) = i32::try_from(child.id()) {
                    let _ = nix::sys::signal::killpg(
                        nix::unistd::Pid::from_raw(pid),
                        nix::sys::signal::Signal::SIGKILL,
                    );
                }
                let _ = child.kill();
                let _ = child.wait();
                break 137;
            }
        }
    };
    let text = |handle: Option<std::thread::JoinHandle<String>>| -> Result<String, CoreError> {
        handle
            .map(|h| h.join().map_err(|_| internal("git output reader failed")))
            .transpose()
            .map(|s| s.unwrap_or_default())
    };
    Ok(Output {
        code,
        stdout: text(stdout)?,
        stderr: text(stderr)?,
    })
}
