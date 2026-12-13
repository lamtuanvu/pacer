//! Bounded Git probes and registered writers with fixed operations and environment.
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
    let ctx = Ctx::from_env();
    let Some(id) = args.get(1).filter(|id| valid_id(id)) else {
        return 2;
    };
    let name = format!("run-merge-{id}");
    if !pacer_foundation::lock::is_registered_child(&ctx, &name, parent as u32).unwrap_or(false) {
        return 1;
    }
    let Ok(mut cmd) = operation_command(&ctx, id, &args[2..]) else {
        return 2;
    };
    // Exec keeps the registered PID and start identity. Git never reads the gate.
    let error = cmd.stdin(Stdio::null()).exec();
    eprintln!("pacer: git exec failed: {error}");
    1
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}
fn valid_ref(value: &str) -> bool {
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
fn git_command(ctx: &Ctx) -> Command {
    let mut cmd = Command::new("git");
    cmd.env_clear()
        .envs(ctx.env.iter().filter(|(key, _)| allowed(key)))
        .env("HOME", &ctx.home)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "/usr/bin/false")
        .args(["-c", "core.hooksPath=/dev/null"]);
    cmd
}

// The helper accepts operation codes, never argv, paths, config or aliases.
fn operation_command(ctx: &Ctx, id: &str, request: &[String]) -> Result<Command, CoreError> {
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
    let run = crate::db::require_run(&db, id)?;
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
                "-m",
                &format!("Integrate {source} into {branch}"),
                source,
            ]);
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
        ["rev-parse", "--verify", value]
            if *value == "MERGE_HEAD" || value.strip_suffix("^{commit}").is_some_and(valid_ref) =>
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
// Unlike TS's gitQuietEnv, strip all repository/config/exec/namespace redirections
// (including indexed config injection), remove SSH_ASKPASS and force prompts off.
fn allowed(k: &str) -> bool {
    k != "SSH_ASKPASS"
        && k != "GIT_ASKPASS"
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
        helper
            .arg("_workflow-git")
            .arg(std::process::id().to_string())
            .arg(id)
            .args(request.as_deref().unwrap_or_default())
            .env_clear()
            .envs(ctx.env.iter().filter(|(key, _)| allowed(key)))
            .env("HOME", &ctx.home)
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
mod tests {
    use super::*;

    #[test]
    fn refs_cannot_be_options_revisions_or_paths() {
        for value in [
            "-c",
            "--upload-pack=evil",
            "a..b",
            "a^{commit}",
            "a@{1}",
            "a b",
            "a\nb",
            "a\\b",
            "a.lock",
            "/tmp/x",
            ".hidden",
            "a/",
            "a//b",
            "a:",
        ] {
            assert!(!valid_ref(value), "{value:?}");
        }
        for value in [
            "main",
            "origin/main",
            "refs/heads/pacer/task",
            "a-b_c",
            "feature/café",
        ] {
            assert!(valid_ref(value), "{value}");
        }
        assert!(!valid_id("../run"));
    }

    #[test]
    fn only_fixed_operations_and_environment_are_forwarded() {
        for args in [
            vec!["-c", "alias.run=!echo bad", "run"],
            vec!["-C", "/tmp", "status"],
            vec!["config", "x", "y"],
            vec!["merge", "--evil"],
            vec!["status", "--porcelain", "extra"],
        ] {
            assert!(writer_request(&args).is_err());
        }
        assert_eq!(
            writer_request(&["worktree", "add", "-q", "/ignored", "main"])
                .ok()
                .flatten(),
            Some(vec!["integration-create".into()])
        );
        assert_eq!(
            writer_request(&["merge", "--abort"]).ok().flatten(),
            Some(vec!["merge-abort".into()])
        );
        assert!(matches!(
            writer_request(&["status", "--porcelain"]),
            Ok(None)
        ));
        let ctx = Ctx::with(
            "/fixture".into(),
            "/fixture/pacer".into(),
            [
                "GIT_CONFIG_COUNT",
                "GIT_CONFIG_PARAMETERS",
                "GIT_DIR",
                "GIT_CONFIG_SYSTEM",
                "GIT_CONFIG_KEY_0",
                "GIT_CONFIG_VALUE_0",
                "GIT_WORK_TREE",
                "GIT_COMMON_DIR",
                "GIT_INDEX_FILE",
                "GIT_OBJECT_DIRECTORY",
                "GIT_ALTERNATE_OBJECT_DIRECTORIES",
                "GIT_EXEC_PATH",
                "GIT_NAMESPACE",
                "GIT_CEILING_DIRECTORIES",
                "SSH_ASKPASS",
            ]
            .into_iter()
            .map(|key| (key.into(), "poison".into()))
            .collect(),
            0.0,
        );
        let cmd = git_command(&ctx);
        let env = cmd
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect::<std::collections::HashMap<_, _>>();
        assert!(!env.contains_key("GIT_CONFIG_NOSYSTEM"));
        assert_eq!(env.get("GIT_OPTIONAL_LOCKS"), Some(&Some("0".into())));
        assert!(!env.contains_key("GIT_CONFIG_GLOBAL"));
        assert_eq!(env.get("GIT_TERMINAL_PROMPT"), Some(&Some("0".into())));
        for key in [
            "HOME",
            "USER",
            "PATH",
            "SSH_AUTH_SOCK",
            "GIT_SSH_COMMAND",
            "GH_TOKEN",
            "GCM_INTERACTIVE",
            "HTTPS_PROXY",
        ] {
            assert!(allowed(key), "{key}");
        }
        assert!(!env.values().any(|value| value.as_deref() == Some("poison")));
        for request in [
            vec!["-c", "alias.run=!echo bad", "run"],
            vec!["merge", "-c"],
            vec!["integration-create", "/tmp"],
        ] {
            assert!(
                operation_command(
                    &ctx,
                    "run_fixture",
                    &request.into_iter().map(str::to_owned).collect::<Vec<_>>()
                )
                .is_err()
            );
        }
    }
}
