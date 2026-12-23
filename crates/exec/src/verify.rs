//! Verification of a worktree (R42, A4), from `src/exec/verify.ts`: `git status`, the diff
//! stat, and the acceptance run.
//!
//! A4 (scoped exception to SEC-5): the acceptance command is shell text authored by the
//! delegating caller. It runs as `bash -c <acceptance>` (optionally `-o pipefail`), or
//! `sh -c <acceptance>` only when bash is missing, as one argv element and never joined with
//! other input, in the worktree, with the environment the caller passes less pacer's own
//! credentials and every `PACER_KEY_*` (it runs what the agent wrote), and a timeout of 600 s by
//! default.
use nix::{
    sys::signal::{Signal, killpg},
    unistd::Pid,
};
use pacer_js_json::js_semantics::trim;
use serde_json::{Map, Value, json};
use std::{
    collections::HashMap,
    io::Read,
    os::unix::{fs::PermissionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

const TAIL_LINES: usize = 20;
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(600);

/// One process to run: `ExecSpec` of `src/exec/process.ts`, without the streaming options.
#[derive(Debug, Clone)]
pub struct ExecSpec {
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    pub env: HashMap<String, String>,
    pub timeout: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecResult {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Acceptance {
    pub cmd: String,
    pub passed: bool,
    pub tail: String,
    pub duration_s: f64,
    pub summary: Option<String>,
    pub exit_code: i32,
    pub shell: String,
    pub timed_out: bool,
    pub hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Verification {
    pub files: String,
    pub acceptance: Option<Acceptance>,
}

impl Verification {
    /// The `Verification` wire shape: absent fields are omitted; `machine` is always null.
    pub fn to_json(&self) -> Value {
        let mut out = Map::new();
        out.insert("files".into(), json!(self.files));
        if let Some(a) = &self.acceptance {
            let mut m = Map::new();
            m.insert("cmd".into(), json!(a.cmd));
            m.insert("passed".into(), json!(a.passed));
            m.insert("tail".into(), json!(a.tail));
            m.insert("durationS".into(), number(a.duration_s));
            if let Some(summary) = &a.summary {
                m.insert("summary".into(), json!(summary));
            }
            m.insert("machine".into(), Value::Null);
            m.insert("exitCode".into(), json!(a.exit_code));
            m.insert("shell".into(), json!(a.shell));
            if a.timed_out {
                m.insert("timedOut".into(), json!(true));
            }
            if let Some(hint) = &a.hint {
                m.insert("hint".into(), json!(hint));
            }
            out.insert("acceptance".into(), Value::Object(m));
        }
        Value::Object(out)
    }
}

fn number(n: f64) -> Value {
    if n.fract() == 0.0 {
        json!(n as i64)
    } else {
        json!(n)
    }
}

/// A JavaScript number in template text: 600 not 600.0.
fn js_num(n: f64) -> String {
    if n.fract() == 0.0 {
        format!("{}", n as i64)
    } else {
        format!("{n}")
    }
}

const GRACE: Duration = Duration::from_secs(2);

fn drain(mut stream: impl Read + Send + 'static) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stream.read_to_end(&mut bytes);
        let _ = tx.send(bytes);
    });
    rx
}

/// `execProcess`: run to completion in its own process group with `env` as the whole
/// environment (and `PWD` set to `cwd`); on timeout SIGKILL the group this call started. A
/// spawn failure is exit 127.
pub fn exec_process(spec: &ExecSpec) -> ExecResult {
    let fail = |stderr: String| ExecResult {
        code: 127,
        stdout: String::new(),
        stderr,
        timed_out: false,
    };
    let Some((program, args)) = spec.argv.split_first() else {
        return fail("empty argv".to_owned());
    };
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(&spec.cwd)
        .env_clear()
        .envs(&spec.env)
        .env("PWD", &spec.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => return fail(error.to_string()),
    };
    let out = child.stdout.take().map(drain);
    let err = child.stderr.take().map(drain);
    let deadline = Instant::now() + spec.timeout;
    let mut timed_out = false;
    let code = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.code().unwrap_or(137),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(2)),
            Ok(None) | Err(_) => {
                timed_out = true;
                if let Ok(pid) = i32::try_from(child.id()) {
                    let _ = killpg(Pid::from_raw(pid), Signal::SIGKILL);
                }
                let _ = child.kill();
                let _ = child.wait();
                break 137;
            }
        }
    };
    let grace = Instant::now() + GRACE;
    let take = |rx: Option<mpsc::Receiver<Vec<u8>>>| {
        let left = grace.saturating_duration_since(Instant::now());
        rx.and_then(|rx| rx.recv_timeout(left).ok())
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .unwrap_or_default()
    };
    ExecResult {
        code,
        stdout: take(out),
        stderr: take(err),
        timed_out,
    }
}

/// `Bun.which(name, {PATH})`: the first executable regular file named `name` on `path`.
fn which(name: &str, path: Option<&str>) -> Option<PathBuf> {
    path?
        .split(':')
        .filter(|d| !d.is_empty())
        .map(|d| Path::new(d).join(name))
        .find(|p| {
            std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

fn acceptance_hint(code: i32, duration_s: f64, tail: &str) -> Option<String> {
    if code == 141 {
        let none = if tail.is_empty() {
            " with no output"
        } else {
            ""
        };
        return Some(format!(
            "acceptance exited 141 (SIGPIPE) after {}s{none}: an earlier stage of a pipeline (e.g. \"cmd | grep -q\") can be killed once a later stage exits first \u{2014} only surfaces with pipefail on",
            js_num(duration_s)
        ));
    }
    (code != 0 && tail.is_empty() && duration_s <= 0.1).then(|| {
        format!(
            "acceptance exited {code} after {}s with no output",
            js_num(duration_s)
        )
    })
}

/// `/(\d+) <word>(ed)?/i`: the first digit run followed by a space and `word` (ASCII case
/// folding; "(ed)?" adds no constraint).
fn count_before(text: &str, word: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if !bytes[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        let next = bytes.get(i + 1..i + 1 + word.len());
        if bytes.get(i) == Some(&b' ')
            && next.is_some_and(|n| n.eq_ignore_ascii_case(word.as_bytes()))
        {
            return Some(text[start..i].to_owned());
        }
    }
    None
}

fn git(repo: &str, args: &[&str], env: &HashMap<String, String>) -> ExecResult {
    let mut argv = vec!["git".to_owned(), "-C".to_owned(), repo.to_owned()];
    argv.extend(args.iter().map(|a| (*a).to_owned()));
    exec_process(&ExecSpec {
        argv,
        cwd: PathBuf::from(repo),
        env: env.clone(),
        timeout: Duration::from_secs(30),
    })
}

/// `files` of a verification: the diff stat against HEAD plus the untracked names.
fn changed_files(repo: &str, env: &HashMap<String, String>) -> String {
    let status = git(repo, &["status", "--porcelain"], env);
    if status.code != 0 {
        return "(not a git repository)".to_owned();
    }
    let stat = git(repo, &["diff", "--stat", "HEAD"], env);
    let untracked: Vec<&str> = status
        .stdout
        .split('\n')
        .filter_map(|l| l.strip_prefix("?? "))
        .collect();
    let stat = if stat.code == 0 {
        trim(&stat.stdout).to_owned()
    } else {
        String::new()
    };
    let untracked = if untracked.is_empty() {
        String::new()
    } else {
        format!("untracked: {}", untracked.join(", "))
    };
    let files = [stat, untracked]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    if files.is_empty() {
        "(no changes)".to_owned()
    } else {
        files
    }
}

/// `verifyRepo` with the default process runner.
pub fn verify_repo(
    repo: &str,
    acceptance: Option<&str>,
    env: &HashMap<String, String>,
    timeout: Duration,
    pipefail: bool,
) -> Verification {
    verify_repo_with(repo, acceptance, env, timeout, pipefail, &exec_process)
}

/// `verifyRepo`; `run_acceptance` replaces the acceptance process only (git runs for real).
pub fn verify_repo_with(
    repo: &str,
    acceptance: Option<&str>,
    env: &HashMap<String, String>,
    timeout: Duration,
    pipefail: bool,
    run_acceptance: &dyn Fn(&ExecSpec) -> ExecResult,
) -> Verification {
    let env = &crate::env::without_credentials(env);
    let files = changed_files(repo, env);
    let Some(cmd) = acceptance.filter(|a| !trim(a).is_empty()) else {
        return Verification {
            files,
            acceptance: None,
        };
    };
    let process_path = std::env::var("PATH").ok();
    let path = env.get("PATH").cloned().or(process_path);
    let (argv, shell): (Vec<String>, String) = if let Some(bash) = which("bash", path.as_deref()) {
        let bash = bash.to_string_lossy().into_owned();
        if pipefail {
            (
                vec![
                    bash,
                    "-o".into(),
                    "pipefail".into(),
                    "-c".into(),
                    cmd.into(),
                ],
                "bash -o pipefail -c".into(),
            )
        } else {
            (vec![bash, "-c".into(), cmd.into()], "bash -c".into())
        }
    } else if pipefail {
        let probe = exec_process(&ExecSpec {
            argv: vec!["sh".into(), "-c".into(), "set -o pipefail".into()],
            cwd: PathBuf::from(repo),
            env: env.clone(),
            timeout: Duration::from_secs(30),
        });
        let supported = probe.code == 0;
        let script = format!("{}{cmd}", if supported { "set -o pipefail; " } else { "" });
        let shell = if supported {
            "sh -c (set -o pipefail; ...)"
        } else {
            "sh -c (pipefail unsupported)"
        };
        (vec!["sh".into(), "-c".into(), script], shell.into())
    } else {
        (vec!["sh".into(), "-c".into(), cmd.into()], "sh -c".into())
    };
    let started = Instant::now();
    let r = run_acceptance(&ExecSpec {
        argv,
        cwd: PathBuf::from(repo),
        env: env.clone(),
        timeout,
    });
    let ms = started.elapsed().as_secs_f64() * 1000.0;
    let duration_s = (ms / 100.0 + 0.5).floor() / 10.0;
    let combined = format!("{}\n{}", r.stdout, r.stderr);
    let lines: Vec<&str> = trim(&combined).split('\n').collect();
    let output_tail = lines[lines.len().saturating_sub(TAIL_LINES)..].join("\n");
    let secs = timeout.as_secs_f64();
    let timeout_message = format!(
        "acceptance timed out after {} s (acceptance_timeout_min={})",
        js_num(secs),
        js_num(secs / 60.0)
    );
    let tail = if r.timed_out {
        [output_tail.as_str(), timeout_message.as_str()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        output_tail
    };
    let summary = if r.timed_out {
        Some(timeout_message)
    } else {
        let parts: Vec<String> = [
            (count_before(&tail, "pass"), "passed"),
            (count_before(&tail, "fail"), "failed"),
        ]
        .into_iter()
        .filter_map(|(n, word)| n.map(|n| format!("{n} {word}")))
        .collect();
        (!parts.is_empty()).then(|| parts.join(" \u{b7} "))
    };
    let hint = if r.timed_out {
        Some("Raise acceptance_timeout_min (or --acceptance-timeout-min) to allow more time, up to 120 minutes.".to_owned())
    } else {
        acceptance_hint(r.code, duration_s, &tail)
    };
    Verification {
        files,
        acceptance: Some(Acceptance {
            cmd: cmd.to_owned(),
            passed: r.code == 0 && !r.timed_out,
            tail,
            duration_s,
            summary,
            exit_code: r.code,
            shell,
            timed_out: r.timed_out,
            hint,
        }),
    }
}
