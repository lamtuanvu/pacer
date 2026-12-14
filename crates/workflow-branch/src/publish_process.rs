//! Publication has its own TS environment policy; branch Git's quiet policy is unchanged.
use crate::{branch, branch_git, ports::Store, publish::Input};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_workflow::defs::internal;
use std::{
    io::{Read, Write},
    os::{fd::AsFd, unix::process::CommandExt},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

pub(crate) fn environment(ctx: &Ctx, cmd: &mut Command) {
    cmd.env_clear().env("HOME", &ctx.home);
    for (key, value) in &ctx.env {
        if key.starts_with("PACER_")
            || matches!(key.as_str(), "GIT_DIR" | "GIT_WORK_TREE" | "GIT_INDEX_FILE")
        {
            continue;
        }
        if matches!(
            key.as_str(),
            "HOME"
                | "PATH"
                | "USER"
                | "LOGNAME"
                | "LANG"
                | "TMPDIR"
                | "TZ"
                | "GH_TOKEN"
                | "GITHUB_TOKEN"
                | "GH_CONFIG_DIR"
                | "HTTPS_PROXY"
                | "HTTP_PROXY"
                | "NO_PROXY"
                | "https_proxy"
                | "http_proxy"
                | "no_proxy"
                | "SSL_CERT_FILE"
                | "SSL_CERT_DIR"
                | "USERPROFILE"
                | "APPDATA"
                | "LOCALAPPDATA"
                | "SYSTEMROOT"
                | "SystemRoot"
                | "GH_ENTERPRISE_TOKEN"
                | "GH_HOST"
                | "SSH_AUTH_SOCK"
                | "ALL_PROXY"
                | "NODE_EXTRA_CA_CERTS"
                | "LC_ALL"
        ) || ["LC_", "XDG_", "GIT_", "GCM_", "SSH_"]
            .iter()
            .any(|p| key.starts_with(p))
            || key.ends_with("_CA_BUNDLE")
        {
            cmd.env(key, value);
        }
    }
    cmd.env(
        "PATH",
        ctx.env
            .get("PATH")
            .cloned()
            .or_else(|| std::env::var("PATH").ok())
            .unwrap_or_default(),
    )
    .env("GIT_TERMINAL_PROMPT", "0")
    .env("GH_PROMPT_DISABLED", "1")
    .env("GH_NO_UPDATE_NOTIFIER", "1")
    .env("GH_SPINNER_DISABLED", "1")
    .env("NO_COLOR", "1")
    .env("CLICOLOR", "0");
}

/// Helper-side fixed operations. Stored run paths and refs remain the authority.
pub(crate) fn command<S: Store>(
    ctx: &Ctx,
    id: &str,
    request: &[String],
) -> Result<Command, CoreError> {
    let db = S::open(ctx)?;
    let run = S::require_run(&db, id)?;
    let expected = branch::run_branch_name(id);
    let req = request.iter().map(String::as_str).collect::<Vec<_>>();
    let stored_view = req.as_slice() == ["publish-pr-view"] && run.pr_url.is_some();
    if run.branch.as_deref() != Some(&expected) && !(run.branch.is_none() && stored_view) {
        return Err(internal("invalid publication branch"));
    }
    let top = branch::git(ctx, &run.repo, &["rev-parse", "--show-toplevel"], 10)?;
    if top.code != 0 {
        return Err(internal("cannot resolve publication repository"));
    }
    let integration = branch::integration_path(ctx, top.stdout.trim(), id);
    let mut cmd = Command::new("git");
    environment(ctx, &mut cmd);
    cmd.arg("-C").arg(&run.repo);
    match req.as_slice() {
        ["publish-adopt-remove", child_id] => {
            let child = S::require_run(&db, child_id)?;
            let parent = S::require_run(
                &db,
                child
                    .parent_run_id
                    .as_deref()
                    .ok_or_else(|| internal("missing generated parent"))?,
            )?;
            if branch::owner::<S>(&db, &parent)?.id != id
                || !child.is_terminal()
                || !S::load_def(&db, &parent)?.is_some_and(|d| {
                    child.parent_step.as_ref().is_some_and(|s| {
                        matches!(
                            d.steps.get(s),
                            Some(pacer_workflow::schema::StepDef::Generate(_))
                        )
                    })
                })
            {
                return Err(internal("invalid generated child"));
            }
            cmd.args(["worktree", "remove", "--force"])
                .arg(branch::integration_path(ctx, &run.repo, child_id));
        }
        ["publish-push"] => {
            cmd.arg("-C").arg(&integration).args([
                "push",
                "origin",
                &format!("refs/heads/{expected}:refs/heads/{expected}"),
            ]);
        }
        ["publish-remote"] => {
            cmd.args(["ls-remote", "origin", &format!("refs/heads/{expected}")]);
        }
        ["publish-slug"] => {
            cmd.arg("-C")
                .arg(&integration)
                .args(["remote", "get-url", "origin"]);
        }
        [op, rest @ ..] if op.starts_with("publish-pr-") => {
            cmd = Command::new("gh");
            environment(ctx, &mut cmd);
            cmd.current_dir(if *op == "publish-pr-view" {
                std::path::Path::new(&run.repo)
            } else {
                &integration
            })
            .arg("pr");
            match (*op, rest) {
                ("publish-pr-view" | "publish-pr-pushable", []) => {
                    cmd.args([
                        "view",
                        run.pr_url
                            .as_deref()
                            .ok_or_else(|| internal("missing stored PR"))?,
                        "--json",
                        "url,state,isDraft,headRefOid",
                    ]);
                }
                ("publish-pr-list", [slug]) | ("publish-pr-drafts", [slug]) => {
                    cmd.args(["list", "--head", &expected]);
                    if *op == "publish-pr-drafts" {
                        cmd.args([
                            "--state",
                            "open",
                            "--json",
                            "url,state,isDraft",
                            "--limit",
                            "30",
                        ]);
                    } else {
                        cmd.args(["--json", "url", "--limit", "1"]);
                    }
                    if !slug.is_empty() {
                        cmd.args(["--repo", slug]);
                    }
                }
                ("publish-pr-create", [draft, title, slug])
                    if matches!(*draft, "true" | "false") =>
                {
                    Input::validate_text(title, "")?;
                    let base = run
                        .base_ref
                        .as_deref()
                        .ok_or_else(|| internal("missing publication base"))?;
                    cmd.args([
                        "create",
                        "--head",
                        &expected,
                        "--base",
                        base.strip_prefix("origin/").unwrap_or(base),
                    ])
                    .arg(format!("--title={title}"))
                    .args(["--body-file", "-"]);
                    if *draft == "true" {
                        cmd.arg("--draft");
                    }
                    if !slug.is_empty() {
                        cmd.args(["--repo", slug]);
                    }
                }
                _ => return Err(internal("invalid publication operation")),
            }
        }
        _ => return Err(internal("invalid publication operation")),
    }
    Ok(cmd)
}

fn nonblocking(fd: &impl AsFd) -> Result<(), CoreError> {
    use nix::fcntl::{FcntlArg, OFlag, fcntl};
    let flags = fcntl(fd, FcntlArg::F_GETFL).map_err(internal)?;
    fcntl(
        fd,
        FcntlArg::F_SETFL(OFlag::from_bits_truncate(flags) | OFlag::O_NONBLOCK),
    )
    .map_err(internal)?;
    Ok(())
}
fn drain(
    mut stream: impl Read + AsFd + Send + 'static,
    done: Arc<AtomicBool>,
    deadline: Instant,
) -> std::thread::JoinHandle<Result<String, CoreError>> {
    std::thread::spawn(move || {
        nonblocking(&stream)?;
        let mut captured = Vec::new();
        let mut block = [0u8; 8192];
        loop {
            if Instant::now() >= deadline {
                break;
            }
            match stream.read(&mut block) {
                Ok(0) => break,
                Ok(n) => {
                    let keep = n.min((1024 * 1024usize).saturating_sub(captured.len()));
                    captured.extend_from_slice(&block[..keep]);
                    if done.load(Ordering::Acquire) && captured.len() == 1024 * 1024 {
                        break;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if done.load(Ordering::Acquire) || Instant::now() >= deadline {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(e) => return Err(internal(e)),
            }
        }
        Ok(String::from_utf8_lossy(&captured).into_owned())
    })
}

/// Register before releasing the inherited stdin gate. Timeout kills only this group.
pub(crate) fn run(
    ctx: &Ctx,
    id: &str,
    args: &[&str],
    input: &str,
    seconds: u64,
) -> Result<branch_git::Output, CoreError> {
    let lock = branch_git::lock_name()
        .filter(|n| n == &format!("run-merge-{id}"))
        .ok_or_else(|| internal("publication requires owner merge lock"))?;
    let mut cmd = Command::new(branch_git::helper_executable().map_err(internal)?);
    if args.first().is_some_and(|s| s.starts_with("cleanup-")) {
        branch_git::quiet_env(ctx, &mut cmd);
    } else {
        environment(ctx, &mut cmd);
    }
    cmd.arg("_workflow-git")
        .arg(std::process::id().to_string())
        .arg(id)
        .args(args)
        .env("PACER_HOME", &ctx.pacer_home)
        .env("PACER_LOGIN_ENV", "off")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let mut child = cmd
        .spawn()
        .map_err(|e| CoreError::new(Code::Unavailable, e.to_string()))?;
    if let Err(error) = pacer_foundation::lock::record_child(ctx, &lock, child.id()) {
        drop(child.stdin.take());
        let _ = child.kill();
        let _ = child.wait();
        return Err(internal(error));
    }
    let stdin = child.stdin.take();
    let mut body = vec![1];
    body.extend_from_slice(input.as_bytes());
    let start = Instant::now();
    let deadline = start + Duration::from_secs(seconds);
    let done = Arc::new(AtomicBool::new(false));
    let writer_done = done.clone();
    let writer = std::thread::spawn(move || -> Result<(), CoreError> {
        let mut pipe = stdin.ok_or_else(|| internal("missing publication stdin"))?;
        nonblocking(&pipe)?;
        let mut offset = 0;
        while offset < body.len() {
            match pipe.write(&body[offset..]) {
                Ok(0) => return Err(internal("publication stdin closed")),
                Ok(n) => offset += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        && !writer_done.load(Ordering::Acquire)
                        && Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(5))
                }
                Err(e) => return Err(internal(e)),
            }
        }
        Ok(())
    });
    let out = child
        .stdout
        .take()
        .map(|pipe| drain(pipe, done.clone(), deadline));
    let err = child
        .stderr
        .take()
        .map(|pipe| drain(pipe, done.clone(), deadline));
    let code = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.code().unwrap_or(137),
            Ok(None) if start.elapsed() < Duration::from_secs(seconds) => {
                std::thread::sleep(Duration::from_millis(5))
            }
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
    done.store(true, Ordering::Release);
    let written = writer
        .join()
        .map_err(|_| internal("publication stdin writer failed"))?;
    if code == 0 {
        written?;
    }
    let join = |thread: Option<std::thread::JoinHandle<Result<String, CoreError>>>| {
        thread
            .map(|t| {
                t.join()
                    .map_err(|_| internal("publication output reader failed"))?
            })
            .transpose()
            .map(|s| s.unwrap_or_default())
    };
    Ok(branch_git::Output {
        code,
        stdout: join(out)?,
        stderr: join(err)?,
    })
}

pub(crate) fn require_gh(ctx: &Ctx) -> Result<(), CoreError> {
    use std::os::unix::fs::PermissionsExt;
    let path = ctx
        .env
        .get("PATH")
        .cloned()
        .or_else(|| std::env::var("PATH").ok())
        .unwrap_or_default();
    if std::env::split_paths(&path).any(|dir| {
        dir.join("gh")
            .metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }) {
        Ok(())
    } else {
        Err(CoreError::new(Code::Unavailable, "gh is not installed"))
    }
}

#[cfg(test)]
mod tests;
