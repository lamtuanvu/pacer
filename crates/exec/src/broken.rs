//! "Broken" executors (`src/exec/broken.ts`, R40): a CLI that fails to start.
//!
//! The handshake fails, or the process exits within 10 s with 126/127 or a
//! usage error and an unchanged tree. Holds for 30 minutes. Task failures and
//! timeouts never qualify.

use pacer_foundation::fsutil::{read_json, write_json_atomic};
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::OnceLock;

pub const HOLD_SECONDS: i64 = 1800;
const PROVIDER_RETRYING: &str = "provider retrying: ";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BrokenMark {
    pub until: i64,
    pub reason: String,
}

/// Marks still in force at `now` (seconds).
pub fn read_broken(home: &Path, now: i64) -> BTreeMap<String, BrokenMark> {
    read_json::<BTreeMap<String, BrokenMark>>(&home.join("broken.json"))
        .unwrap_or_default()
        .into_iter()
        .filter(|(_, m)| m.until > now)
        .collect()
}

pub fn mark_broken(home: &Path, id: &str, reason: &str, now: i64) -> std::io::Result<()> {
    let mut all = read_broken(home, now);
    all.insert(
        id.to_string(),
        BrokenMark {
            until: now + HOLD_SECONDS,
            reason: reason.to_string(),
        },
    );
    write_json_atomic(&home.join("broken.json"), &all)
}

fn usage_errors() -> &'static [Regex] {
    static RE: OnceLock<Vec<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        [
            r"(?i)(?:unknown|unrecognized|unexpected|invalid) (?:option|argument|flag)\b",
            r"(?i)(?:option|argument|flag) .*?(?:requires|expected|missing|not recognized|not supported)",
            r"(?i)error: -p took .*? as its prompt",
            r"(?i)(?:error:.*\n)?usage:\s*(?:agy|codex|cursor-agent|agent|claude|opencode)\b",
            r"(?i)\bENOENT\b|command not found|executable not found",
            r"(?i)ConnectionRefused|ECONNREFUSED|connection refused",
        ]
        .iter()
        .filter_map(|p| Regex::new(p).ok())
        .collect()
    })
}

/// The broken reason of an attempt stopped because its agent kept retrying a
/// provider error.
pub fn provider_retrying_reason(reason: &str) -> String {
    format!("{PROVIDER_RETRYING}{reason}")
}

pub fn is_provider_retrying(reason: &str) -> bool {
    reason.starts_with(PROVIDER_RETRYING)
}

/// CLI startup errors only. `unchanged` is whether the tree is as it was
/// (`None`: unknown, which permits classification from strong launch-error
/// evidence alone).
pub fn broken_reason(
    exit_code: i32,
    timed_out: bool,
    stderr: &str,
    duration_s: f64,
    unchanged: Option<bool>,
) -> Option<String> {
    if unchanged == Some(false)
        || !(0.0..=10.0).contains(&duration_s)
        || exit_code == 0
        || timed_out
    {
        return None;
    }
    let mut start = stderr.len().saturating_sub(8000);
    while !stderr.is_char_boundary(start) {
        start += 1;
    }
    let text = &stderr[start..];
    if ![126, 127].contains(&exit_code) && !usage_errors().iter().any(|re| re.is_match(text)) {
        return None;
    }
    let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let reason = if one_line.is_empty() {
        format!("CLI exited with code {exit_code}")
    } else {
        one_line
    };
    Some(reason.chars().take(500).collect())
}

/// Each git call is bounded in time and output (N5).
const GIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
const GIT_OUTPUT_CAP: u64 = 64 << 20;
/// An untracked file over this size is hashed by name and size, not content.
const FILE_CAP: u64 = 16 << 20;

/// git with no user or system configuration and no external programs: the
/// repository's own `core.fsmonitor` or `diff.external` must not run here.
fn git(repo: &Path, args: &[&str]) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut cmd = Command::new("git");
    cmd.env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .arg("-C")
        .arg(repo)
        .args(["-c", "core.fsmonitor=", "-c", "diff.external="])
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped());
    let mut child = cmd.spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut stdout).take(GIT_OUTPUT_CAP + 1).read_to_end(&mut buf);
        // Keep draining so git is never blocked on a full pipe.
        let _ = std::io::copy(&mut stdout, &mut std::io::sink());
        buf
    });
    let end = std::time::Instant::now() + GIT_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if std::time::Instant::now() < end => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let out = reader.join().ok()?;
    (status?.success() && out.len() as u64 <= GIT_OUTPUT_CAP).then_some(out)
}

/// A digest of the repository's content: HEAD, the binary diff against HEAD
/// and every untracked file. `None` when git cannot say.
pub fn repo_fingerprint(repo: &Path) -> Option<String> {
    use std::io::Read;
    use std::os::unix::ffi::OsStrExt;
    let head = git(repo, &["rev-parse", "HEAD"])?;
    let diff = git(
        repo,
        &["diff", "--binary", "--no-ext-diff", "--no-textconv", "HEAD"],
    )?;
    let others = git(repo, &["ls-files", "--others", "--exclude-standard", "-z"])?;
    let mut hash = Sha256::new();
    for part in [&head, &diff, &others] {
        hash.update(part);
        hash.update([0u8]);
    }
    for path in others.split(|&b| b == 0).filter(|p| !p.is_empty()) {
        let file = repo.join(std::ffi::OsStr::from_bytes(path));
        let meta = std::fs::symlink_metadata(&file).ok()?;
        hash.update(path);
        hash.update([0u8]);
        if meta.file_type().is_symlink() {
            hash.update(std::fs::read_link(&file).ok()?.as_os_str().as_bytes());
        } else if meta.is_file() && meta.len() <= FILE_CAP {
            // Opened without blocking and re-checked on the descriptor: a file
            // swapped for a FIFO after the lstat cannot hang this thread (R4).
            use std::os::unix::fs::OpenOptionsExt;
            let opened = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(nix::libc::O_NONBLOCK)
                .open(&file)
                .ok()?;
            let fmeta = opened.metadata().ok()?;
            if fmeta.is_file() && fmeta.len() <= FILE_CAP {
                let mut content = Vec::new();
                opened.take(FILE_CAP).read_to_end(&mut content).ok()?;
                hash.update(&content);
            } else {
                hash.update(format!("skipped:{}:false", fmeta.len()).as_bytes());
            }
        } else {
            // A FIFO, device, socket or huge file is never opened: its name,
            // kind and size stand for it.
            hash.update(format!("skipped:{}:{}", meta.len(), meta.is_file()).as_bytes());
        }
        hash.update([0u8]);
    }
    Some(hex::encode(hash.finalize()))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn startup_errors_are_broken_and_task_failures_are_not() {
        assert!(
            broken_reason(127, false, "", 0.5, Some(true))
                .unwrap()
                .contains("127")
        );
        assert!(broken_reason(2, false, "error: unknown option --foo", 1.0, None).is_some());
        assert!(broken_reason(1, false, "tests failed", 1.0, Some(true)).is_none());
        assert!(broken_reason(127, false, "", 11.0, Some(true)).is_none());
        assert!(broken_reason(127, false, "", 1.0, Some(false)).is_none());
        assert!(broken_reason(127, true, "", 1.0, None).is_none());
        assert!(broken_reason(0, false, "usage: claude", 1.0, None).is_none());
    }

    #[test]
    fn the_reason_is_one_line_capped_at_500() {
        let long = format!("unknown option\n{}", "x ".repeat(600));
        let r = broken_reason(2, false, &long, 1.0, None).unwrap();
        assert!(!r.contains('\n') && r.chars().count() == 500);
    }

    #[test]
    fn marks_expire_after_30_minutes() {
        let dir = tempfile::tempdir().unwrap();
        mark_broken(dir.path(), "claude-code", "boom", 1000).unwrap();
        assert!(read_broken(dir.path(), 2000).contains_key("claude-code"));
        assert!(read_broken(dir.path(), 1000 + HOLD_SECONDS).is_empty());
    }

    #[test]
    fn fingerprint_changes_with_content() {
        let dir = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| {
            assert!(
                Command::new("git")
                    .arg("-C")
                    .arg(dir.path())
                    .args(args)
                    .output()
                    .unwrap()
                    .status
                    .success()
            );
        };
        run(&["init", "-q"]);
        run(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "i",
        ]);
        let a = repo_fingerprint(dir.path()).unwrap();
        assert_eq!(a, repo_fingerprint(dir.path()).unwrap());
        std::fs::write(dir.path().join("new.txt"), "x").unwrap();
        assert_ne!(a, repo_fingerprint(dir.path()).unwrap());
    }

    #[test]
    fn a_fifo_and_a_hostile_config_do_not_hang_or_run() {
        let dir = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| {
            assert!(
                Command::new("git")
                    .arg("-C")
                    .arg(dir.path())
                    .args(args)
                    .output()
                    .unwrap()
                    .status
                    .success()
            );
        };
        run(&["init", "-q"]);
        run(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "i",
        ]);
        // An untracked FIFO would block a plain read forever.
        let fifo = dir.path().join("pipe");
        assert!(
            Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        // A repository config that would run a program during `git diff`.
        let marker = dir.path().join("ran");
        run(&[
            "config",
            "core.fsmonitor",
            &format!("touch {}", marker.display()),
        ]);
        assert!(repo_fingerprint(dir.path()).is_some());
        assert!(!marker.exists(), "the repository's fsmonitor hook ran");
    }
}
