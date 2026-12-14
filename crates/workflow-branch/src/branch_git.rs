//! Bounded Git probes and registered writers with fixed operations and environment.
use crate::ports::Store;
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
pub fn under_lock<T>(name: &str, body: impl FnOnce() -> T) -> T {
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
pub(crate) fn helper_executable() -> std::io::Result<std::path::PathBuf> {
    #[cfg(feature = "test-seams")]
    if let Some(path) = HELPER.get() {
        return Ok(path.clone());
    }
    std::env::current_exe()
}

/// Internal argv-only helper. Nothing can execute until the owner releases stdin.
pub fn helper<S: Store>(args: &[String]) -> i32 {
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
    if !matches!(nix::unistd::read(std::io::stdin(), &mut gate), Ok(1))
        || gate != [1]
        || nix::unistd::getppid().as_raw() != parent
        || args.len() < 2
    {
        return 1;
    }
    let ctx = Ctx::from_env();
    let Some(id) = args.get(1).filter(|id| valid_id(id)) else {
        return 2;
    };
    let name = format!("run-merge-{id}");
    if !pacer_foundation::lock::is_registered_child(&ctx, &name, parent as u32).unwrap_or(false) {
        return 1;
    }
    let publishing = args.get(2).is_some_and(|s| s.starts_with("publish-"));
    let command = if publishing {
        crate::publish_process::command::<S>(&ctx, id, &args[2..])
    } else if args.get(2).is_some_and(|s| s.starts_with("cleanup-")) {
        crate::cleanup::command::<S>(&ctx, id, &args[2..])
    } else {
        operation_command(&ctx, id, &args[2..], S::require_run)
    };
    let Ok(mut cmd) = command else {
        return 2;
    };
    // Exec keeps the registered PID and start identity. Git never reads the gate.
    let error = cmd
        .stdin(if publishing {
            Stdio::inherit()
        } else {
            Stdio::null()
        })
        .exec();
    eprintln!("pacer: git exec failed: {error}");
    1
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}
pub(crate) fn valid_ref(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with(['-', '/'])
        && !value.ends_with(['.', '/'])
        && !value.contains("..")
        && !value.contains("@{")
        && value != "@"
        && value
            .split('/')
            .all(|part| !part.is_empty() && !part.starts_with('.') && !part.ends_with(".lock"))
        && value
            .bytes()
            .all(|b| b > b' ' && b != 127 && !b"~^:?*[\\".contains(&b))
}
pub(crate) fn git_command(ctx: &Ctx) -> Command {
    let mut cmd = Command::new("git");
    quiet_env(ctx, &mut cmd);
    cmd.env("GIT_OPTIONAL_LOCKS", "0")
        .args(["-c", "core.hooksPath=/dev/null"]);
    cmd
}

// The helper accepts operation codes, never argv, paths, config or aliases.
fn operation_command(
    ctx: &Ctx,
    id: &str,
    request: &[String],
    read_run: impl FnOnce(&rusqlite::Connection, &str) -> Result<crate::model::RunRow, CoreError>,
) -> Result<Command, CoreError> {
    let request = request.iter().map(String::as_str).collect::<Vec<_>>();
    match request.as_slice() {
        ["branch-create", sha] if crate::branch::is_sha(sha) => {}
        ["merge", source] if valid_ref(source) => {}
        ["integration-create"] | ["integration-prune"] | ["merge-abort"] | ["base-fetch"] => {}
        _ => return Err(internal("invalid workflow git operation")),
    }
    let db = rusqlite::Connection::open_with_flags(
        ctx.pacer_home.join("state/tasks.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .map_err(internal)?;
    let run = read_run(&db, id)?;
    let branch = crate::branch::run_branch_name(id);
    if !valid_ref(&branch) || run.branch.as_ref().is_some_and(|b| b != &branch) {
        return Err(internal("invalid run branch"));
    }
    // Resolve the repository top from the stored run, never a caller-supplied -C.
    let top = git_command(ctx)
        .arg("-C")
        .arg(&run.repo)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .map_err(internal)?;
    if !top.status.success() {
        return Err(internal("cannot resolve run repository"));
    }
    let top = String::from_utf8(top.stdout).map_err(internal)?;
    let top = top.trim();
    let integration = crate::branch::integration_path(ctx, top, id);
    let mut cmd = git_command(ctx);
    match request.as_slice() {
        ["branch-create", sha] if crate::branch::is_sha(sha) => {
            cmd.arg("-C").arg(top).args(["branch", &branch, sha]);
        }
        ["integration-create"] => {
            cmd.arg("-C")
                .arg(top)
                .args(["worktree", "add", "-q"])
                .arg(&integration)
                .arg(&branch);
        }
        ["integration-prune"] => {
            cmd.arg("-C").arg(top).args(["worktree", "prune"]);
        }
        ["merge", source] if valid_ref(source) => {
            cmd.arg("-C").arg(&integration).args([
                "-c",
                "user.email=pacer@localhost",
                "-c",
                "user.name=pacer",
                "merge",
                "--no-ff",
                "--no-edit",
            ]);
            // Read from the helper-derived repository, never from caller argv/env.
            if crate::merge_signoff::enabled(std::path::Path::new(top)) {
                cmd.arg("--signoff");
            }
            cmd.args(["-m", &format!("Integrate {source} into {branch}"), source]);
        }
        ["merge-abort"] => {
            cmd.arg("-C").arg(&integration).args(["merge", "--abort"]);
        }
        ["base-fetch"] => {
            cmd.arg("-C").arg(top).args(["fetch", "--quiet", "origin"]);
        }
        _ => return Err(internal("invalid workflow git operation")),
    }
    Ok(cmd)
}

// Only writers need the durable child lease. Read-only probes remain bounded in the owner.
fn writer_request(args: &[&str]) -> Result<Option<Vec<String>>, CoreError> {
    let request: Vec<&str> = match args {
        ["branch", branch, sha] if valid_ref(branch) && crate::branch::is_sha(sha) => {
            vec!["branch-create", sha]
        }
        ["worktree", "add", "-q", _, _] => vec!["integration-create"],
        ["worktree", "prune"] => vec!["integration-prune"],
        ["merge", "--abort"] => vec!["merge-abort"],
        ["fetch", "--quiet", "origin"] => vec!["base-fetch"],
        [
            "-c",
            "user.email=pacer@localhost",
            "-c",
            "user.name=pacer",
            "-c",
            "core.hooksPath=/dev/null",
            "merge",
            "--no-ff",
            "--no-edit",
            "-m",
            _,
            source,
        ] if valid_ref(source) => vec!["merge", source],
        ["rev-parse", "--show-toplevel"]
        | ["rev-parse", "--abbrev-ref", "HEAD"]
        | ["symbolic-ref", "--quiet", "--short", "HEAD"]
        | ["status", "--porcelain"]
        | ["diff", "--name-only", "--diff-filter=U"] => return Ok(None),
        ["log", "-1", "--format=%ct", value] if valid_ref(value) => return Ok(None),
        ["rev-parse", "--verify", value]
            if *value == "MERGE_HEAD"
                || valid_ref(value)
                || value.strip_suffix("^{commit}").is_some_and(valid_ref) =>
        {
            return Ok(None);
        }
        ["rev-parse", "--verify", "--quiet", value] if valid_ref(value) => return Ok(None),
        ["merge-base", "--is-ancestor", a, b] if valid_ref(a) && valid_ref(b) => return Ok(None),
        ["rev-list", "--count", range]
            if range
                .split_once("..")
                .is_some_and(|(a, b)| valid_ref(a) && valid_ref(b)) =>
        {
            return Ok(None);
        }
        _ => return Err(internal("unsupported workflow git operation")),
    };
    Ok(Some(request.into_iter().map(str::to_owned).collect()))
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
// RUST-7: like src/workflow/branch.ts, use the user's Git configuration and
// authentication environment. Repository-local merge drivers/transports can execute
// commands; the repository is the user's own, and TS invokes the same configured Git.
// Deliberate RUST-7 deviation for the gated helper: retain 1d's extra
// repository/config/exec/namespace redirection strips (including config injection).
// Otherwise match TS gitQuietEnv, including inherited askpass/prompt overrides.
pub(crate) fn quiet_env(ctx: &Ctx, cmd: &mut Command) {
    cmd.env_clear()
        .env(
            "PATH",
            ctx.env
                .get("PATH")
                .cloned()
                .or_else(|| std::env::var("PATH").ok())
                .unwrap_or_default(),
        )
        .env("HOME", &ctx.home)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "true")
        .envs(ctx.env.iter().filter(|(key, _)| allowed(key)));
}
fn allowed(k: &str) -> bool {
    (matches!(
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
    ) || ["GIT_", "GH_", "GCM_", "SSH_"]
        .iter()
        .any(|prefix| k.starts_with(prefix))
        || k.ends_with("_CA_BUNDLE"))
        && !k.starts_with("PACER_")
        && k != "GIT_CONFIG"
        && !k.starts_with("GIT_CONFIG_")
        && !matches!(
            k,
            "GIT_DIR"
                | "GIT_COMMON_DIR"
                | "GIT_WORK_TREE"
                | "GIT_INDEX_FILE"
                | "GIT_OBJECT_DIRECTORY"
                | "GIT_ALTERNATE_OBJECT_DIRECTORIES"
                | "GIT_QUARANTINE_PATH"
                | "GIT_SHALLOW_FILE"
                | "GIT_REPLACE_REF_BASE"
                | "GIT_EXEC_PATH"
                | "GIT_NAMESPACE"
                | "GIT_CEILING_DIRECTORIES"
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
    let request = writer_request(args)?;
    let lock = MERGE_LOCK
        .with(|slot| slot.borrow().clone())
        .filter(|_| request.is_some());
    if request.is_some() && lock.is_none() {
        return Err(internal("workflow git writer requires merge lock"));
    }
    let mut cmd = if let Some(name) = &lock {
        let id = name
            .strip_prefix("run-merge-")
            .filter(|id| valid_id(id))
            .ok_or_else(|| internal("invalid merge lock run id"))?;
        let mut helper = Command::new(helper_executable().map_err(internal)?);
        quiet_env(ctx, &mut helper);
        helper
            .arg("_workflow-git")
            .arg(std::process::id().to_string())
            .arg(id)
            .args(request.as_deref().unwrap_or_default())
            .env("PACER_HOME", &ctx.pacer_home)
            .env("PACER_LOGIN_ENV", "off");
        helper
    } else {
        let mut git = git_command(ctx);
        git.arg("-C").arg(top).args(args);
        git
    };
    cmd.stdin(if lock.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .process_group(0);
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

#[cfg(test)]
mod tests;

pub(crate) fn lock_name() -> Option<String> {
    MERGE_LOCK.with(|slot| slot.borrow().clone())
}
