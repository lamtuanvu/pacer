//! A seeded run branch (`createSeededBranch` of `src/workflow/branch.ts`): the run branch is
//! the base plus one commit of the seed's files, made with git plumbing and an index of its
//! own, so the person's checkout, index, HEAD and branch are never touched. The branch is new
//! (`update-ref` with an empty old value), so no merge lock is held for it. The branch is made
//! before the run's row exists, so the run is never runnable without its seed; a note in
//! pacer's home (`run-seeds/<run id>.json`) lets the next seeded start take back a branch
//! whose start died before its row was written.
use crate::branch::run_branch_name;
use crate::branch_git::{Output, clean, git_command};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use serde_json::{Value, json};
use std::os::unix::process::CommandExt as _;
use std::{
    collections::HashSet,
    io::Write,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{LazyLock, Mutex},
    time::Duration,
};

/// Files a run starts with, and the base the caller checked them against.
#[derive(Clone, Debug)]
pub struct RunSeed {
    pub message: String,
    pub files: Vec<(String, String)>,
    pub base_ref: String,
    pub base_sha: String,
}

/// Where a run branch starts: the repository's top folder, the base reference and its commit.
#[derive(Clone, Debug)]
pub struct Base {
    pub top: String,
    pub base_ref: String,
    pub base_sha: String,
}

fn unavailable(message: impl Into<String>) -> CoreError {
    CoreError::new(Code::Unavailable, message)
}

/// Runs `git -C <top> <args>` with the user's own Git configuration, as the gated helper does for
/// reads; the plumbing that seeds a branch never goes through the merge lock (the branch is new).
pub fn git(ctx: &Ctx, top: &str, args: &[&str], seconds: u64) -> Result<Output, CoreError> {
    let mut cmd = git_command(ctx);
    cmd.arg("-C")
        .arg(top)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let mut child = cmd
        .spawn()
        .map_err(|e| unavailable(format!("git failed: {e}")))?;
    let drain = |mut pipe: Box<dyn std::io::Read + Send>| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.read_to_end(&mut bytes);
            String::from_utf8_lossy(&bytes).into_owned()
        })
    };
    let stdout = child.stdout.take().map(|p| drain(Box::new(p)));
    let stderr = child.stderr.take().map(|p| drain(Box::new(p)));
    let start = std::time::Instant::now();
    let code = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.code().unwrap_or(137),
            Ok(None) if start.elapsed() < Duration::from_secs(seconds) => {
                std::thread::sleep(Duration::from_millis(5));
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
    let text = |h: Option<std::thread::JoinHandle<String>>| {
        h.and_then(|h| h.join().ok()).unwrap_or_default()
    };
    Ok(Output {
        code,
        stdout: text(stdout),
        stderr: text(stderr),
    })
}

fn checked(ctx: &Ctx, top: &str, args: &[&str]) -> Result<String, CoreError> {
    let out = git(ctx, top, args, 10)?;
    if out.code != 0 {
        return Err(unavailable(format!("git failed: {}", clean(&out.stderr))));
    }
    Ok(out.stdout.trim().to_owned())
}

/// `resolveRunBase`: the base a run branch starts from (`execution.base_branch` when set, else the
/// checkout's HEAD), never a detached HEAD.
pub fn resolve_base(ctx: &Ctx, repo: &str) -> Result<Base, CoreError> {
    let top = checked(ctx, repo, &["rev-parse", "--show-toplevel"])?;
    let head = checked(ctx, &top, &["rev-parse", "--abbrev-ref", "HEAD"])?;
    if head.is_empty() || head == "HEAD" {
        return Err(CoreError::new(
            Code::InvalidInput,
            "run branch base cannot be a detached HEAD; set execution.baseBranch",
        ));
    }
    let configured = pacer_config::strategy::load_strategy(&ctx.pacer_home)
        .ok()
        .and_then(|s| {
            s.pointer("/execution/base_branch")
                .and_then(Value::as_str)
                .map(str::to_owned)
        });
    let base_ref = configured.filter(|b| b != "HEAD").unwrap_or(head);
    let base_sha = checked(
        ctx,
        &top,
        &["rev-parse", "--verify", &format!("{base_ref}^{{commit}}")],
    )?;
    if !crate::branch::is_sha(&base_sha) {
        return Err(unavailable("cannot resolve run branch base"));
    }
    Ok(Base {
        top,
        base_ref,
        base_sha,
    })
}

fn plumbing(
    ctx: &Ctx,
    top: &str,
    index: &Path,
    args: &[&str],
    stdin: Option<&str>,
) -> Result<String, CoreError> {
    let mut cmd = git_command(ctx);
    cmd.arg("-C")
        .arg(top)
        .args(args)
        .env("GIT_INDEX_FILE", index)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| unavailable(format!("cannot seed the run branch: {e}")))?;
    if let (Some(text), Some(mut pipe)) = (stdin, child.stdin.take()) {
        let _ = pipe.write_all(text.as_bytes());
    }
    let out = child
        .wait_with_output()
        .map_err(|e| unavailable(format!("cannot seed the run branch: {e}")))?;
    if !out.status.success() {
        return Err(unavailable(format!(
            "cannot seed the run branch: {}",
            clean(&String::from_utf8_lossy(&out.stderr))
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// Creates `branch` as `seed.base_sha` plus one commit of the seed's files. The branch must not
/// exist yet.
pub fn create_seeded_branch(
    ctx: &Ctx,
    repo: &str,
    branch: &str,
    seed: &RunSeed,
) -> Result<(), CoreError> {
    let top = checked(ctx, repo, &["rev-parse", "--show-toplevel"])?;
    let dir = tempfile::Builder::new()
        .prefix("pacer-seed-")
        .tempdir()
        .map_err(|e| unavailable(format!("cannot seed the run branch: {e}")))?;
    let index = dir.path().join("index");
    let tip = plumbing(
        ctx,
        &top,
        &index,
        &[
            "rev-parse",
            "--verify",
            &format!("{}^{{commit}}", seed.base_sha),
        ],
        None,
    )?;
    plumbing(ctx, &top, &index, &["read-tree", &tip], None)?;
    for (path, text) in &seed.files {
        let blob = plumbing(
            ctx,
            &top,
            &index,
            &["hash-object", "-w", "--stdin"],
            Some(text),
        )?;
        plumbing(
            ctx,
            &top,
            &index,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("100644,{blob},{path}"),
            ],
            None,
        )?;
    }
    let tree = plumbing(ctx, &top, &index, &["write-tree"], None)?;
    let signoff = if crate::merge_signoff::enabled(Path::new(&top)) {
        "\n\nSigned-off-by: pacer <pacer@localhost>"
    } else {
        ""
    };
    let message = format!("{}{signoff}", seed.message);
    let commit = plumbing(
        ctx,
        &top,
        &index,
        &[
            "-c",
            "user.email=pacer@localhost",
            "-c",
            "user.name=pacer",
            "commit-tree",
            &tree,
            "-p",
            &tip,
            "-m",
            &message,
        ],
        None,
    )?;
    plumbing(
        ctx,
        &top,
        &index,
        &[
            "update-ref",
            "-m",
            "pacer: seed run branch",
            &format!("refs/heads/{branch}"),
            &commit,
            "",
        ],
        None,
    )?;
    Ok(())
}

/// Removes a seeded branch whose run was never stored. True when the branch is gone afterwards.
pub fn drop_seeded_branch(ctx: &Ctx, repo: &str, branch: &str) -> bool {
    let Ok(top) = checked(ctx, repo, &["rev-parse", "--show-toplevel"]) else {
        return false;
    };
    let ref_name = format!("refs/heads/{branch}");
    let _ = git(ctx, &top, &["update-ref", "-d", &ref_name], 10);
    git(
        ctx,
        &top,
        &["show-ref", "--verify", "--quiet", &ref_name],
        10,
    )
    .is_ok_and(|out| out.code == 1)
}

static SEEDING: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);
const NOTE_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);

fn notes(ctx: &Ctx) -> PathBuf {
    ctx.pacer_home.join("run-seeds")
}

pub fn note_seeding(ctx: &Ctx, run_id: &str, repo: &str) -> Result<(), CoreError> {
    SEEDING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(run_id.to_owned());
    let dir = notes(ctx);
    std::fs::create_dir_all(&dir).map_err(|e| unavailable(e.to_string()))?;
    let note = json!({"repo": repo, "pid": std::process::id()}).to_string();
    let tmp = dir.join(format!("{run_id}.json.{}.tmp", std::process::id()));
    std::fs::write(&tmp, note)
        .and_then(|()| std::fs::rename(&tmp, dir.join(format!("{run_id}.json"))))
        .map_err(|e| unavailable(e.to_string()))
}

pub fn seeding_done(ctx: &Ctx, run_id: &str) {
    SEEDING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(run_id);
    let _ = std::fs::remove_file(notes(ctx).join(format!("{run_id}.json")));
}

fn alive(pid: u32) -> bool {
    i32::try_from(pid).is_ok_and(|pid| {
        pid > 0
            && !matches!(
                nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None),
                Err(nix::errno::Errno::ESRCH)
            )
    })
}

/// Takes back the seeded branches of starts that died before their run was stored.
pub fn drop_orphan_seeded_branches(ctx: &Ctx, stored: impl Fn(&str) -> bool) {
    let Ok(names) = std::fs::read_dir(notes(ctx)) else {
        return;
    };
    for entry in names.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(run_id) = name.strip_suffix(".json").filter(|id| {
            id.strip_prefix("run_").is_some_and(|rest| {
                rest.len() == 10 && rest.bytes().all(|b| matches!(b, b'a'..=b'z' | b'2'..=b'7'))
            })
        }) else {
            continue;
        };
        if SEEDING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(run_id)
        {
            continue;
        }
        let note: Option<Value> = std::fs::read(entry.path())
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok());
        let (Some(repo), Some(pid)) = (
            note.as_ref().and_then(|n| n["repo"].as_str()),
            note.as_ref().and_then(|n| n["pid"].as_u64()),
        ) else {
            seeding_done(ctx, run_id);
            continue;
        };
        if pid != u64::from(std::process::id()) && alive(pid as u32) {
            continue;
        }
        if !stored(run_id) && !drop_seeded_branch(ctx, repo, &run_branch_name(run_id)) {
            let age = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .unwrap_or_default();
            if age < NOTE_MAX_AGE {
                continue;
            }
        }
        seeding_done(ctx, run_id);
    }
}
