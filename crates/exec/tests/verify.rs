#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `verify_repo` against temp repositories. Acceptance commands are harmless shell text run
//! inside a temp directory.
use pacer_exec::verify::{ExecResult, ExecSpec, Verification, verify_repo, verify_repo_with};
use serde_json::json;
use std::{
    collections::HashMap, fs, os::unix::fs::symlink, path::Path, process::Command, time::Duration,
};
use tempfile::TempDir;

fn env() -> HashMap<String, String> {
    let mut env = HashMap::new();
    env.insert("PATH".to_owned(), std::env::var("PATH").unwrap_or_default());
    env.insert("GIT_CONFIG_GLOBAL".to_owned(), "/dev/null".to_owned());
    env.insert("GIT_CONFIG_SYSTEM".to_owned(), "/dev/null".to_owned());
    env
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env_clear()
        .envs(env())
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
        .output()
        .unwrap();
    assert!(
        status.status.success(),
        "{}",
        String::from_utf8_lossy(&status.stderr)
    );
}

fn repo() -> (TempDir, String) {
    let dir = TempDir::new().unwrap();
    git(dir.path(), &["init", "-q", "-b", "main"]);
    fs::write(dir.path().join("a.txt"), "one\n").unwrap();
    git(dir.path(), &["add", "-A"]);
    git(
        dir.path(),
        &["-c", "commit.gpgsign=false", "commit", "-q", "-m", "one"],
    );
    let path = dir
        .path()
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    (dir, path)
}

const T: Duration = Duration::from_secs(60);

fn run(repo: &str, cmd: &str, pipefail: bool) -> Verification {
    verify_repo(repo, Some(cmd), &env(), T, pipefail)
}

#[test]
fn status_and_diff_stat_report_files() {
    let dir = TempDir::new().unwrap();
    let plain = dir.path().to_string_lossy().into_owned();
    // Not a repository: the placeholder, and no acceptance without a command.
    let v = verify_repo(&plain, None, &env(), T, false);
    assert_eq!(
        v,
        Verification {
            files: "(not a git repository)".into(),
            acceptance: None
        }
    );
    assert_eq!(v.to_json(), json!({"files": "(not a git repository)"}));
    let missing = verify_repo("/no/such/dir", Some("   "), &env(), T, false);
    assert_eq!(missing.files, "(not a git repository)");
    assert!(
        missing.acceptance.is_none(),
        "a blank acceptance is no acceptance"
    );

    let (_guard, repo) = repo();
    assert_eq!(
        verify_repo(&repo, None, &env(), T, false).files,
        "(no changes)"
    );
    fs::write(Path::new(&repo).join("a.txt"), "one\ntwo\n").unwrap();
    fs::write(Path::new(&repo).join("new.txt"), "x").unwrap();
    fs::write(Path::new(&repo).join("other.txt"), "x").unwrap();
    let files = verify_repo(&repo, None, &env(), T, false).files;
    let (stat, untracked) = files.split_once("\nuntracked: ").expect(&files);
    assert!(
        stat.contains("a.txt | 1 +") && stat.contains("1 file changed"),
        "{stat}"
    );
    assert_eq!(untracked, "new.txt, other.txt");
    // Untracked only: no stat line, no leading newline.
    let (_g2, clean) = self::repo();
    fs::write(Path::new(&clean).join("only.txt"), "x").unwrap();
    assert_eq!(
        verify_repo(&clean, None, &env(), T, false).files,
        "untracked: only.txt"
    );
}

#[test]
fn a_passing_run_reports_counts_shell_and_wire_shape() {
    let (_g, repo) = repo();
    let v = run(&repo, "echo '3 passed'; echo '2 FAILED' >&2; exit 0", false);
    let a = v.acceptance.clone().unwrap();
    assert!(a.passed);
    assert_eq!(
        (a.exit_code, a.shell.as_str(), a.timed_out),
        (0, "bash -c", false)
    );
    assert_eq!(a.summary.as_deref(), Some("3 passed \u{b7} 2 failed"));
    assert_eq!(a.hint, None);
    assert_eq!(a.tail, "3 passed\n\n2 FAILED");
    let j = v.to_json();
    let keys: Vec<&str> = j["acceptance"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        [
            "cmd",
            "passed",
            "tail",
            "durationS",
            "summary",
            "machine",
            "exitCode",
            "shell"
        ]
    );
    assert!(j["acceptance"]["machine"].is_null());
}

#[test]
fn counts_use_the_first_matching_digit_run_ignoring_case() {
    let (_g, repo) = repo();
    let a = run(&repo, "echo 'a1 b 12 PASS c 7 passed 9 failing'", false)
        .acceptance
        .unwrap();
    assert_eq!(a.summary.as_deref(), Some("12 passed \u{b7} 9 failed"));
    let b = run(&repo, "echo 'x 4 fail'", false).acceptance.unwrap();
    assert_eq!(b.summary.as_deref(), Some("4 failed"));
    let c = run(&repo, "echo 'all fine'", false).acceptance.unwrap();
    assert_eq!(c.summary, None);
}

#[test]
fn a_failing_run_keeps_the_last_twenty_lines() {
    let (_g, repo) = repo();
    let a = run(&repo, "seq 1 30; echo bye >&2; exit 3", false)
        .acceptance
        .unwrap();
    assert!(!a.passed);
    assert_eq!(a.exit_code, 3);
    let lines: Vec<&str> = a.tail.split('\n').collect();
    assert_eq!(lines.len(), 20);
    assert_eq!((lines[0], lines[19]), ("13", "bye"));
    assert_eq!(a.hint, None);
}

#[test]
fn silent_fast_failures_and_sigpipe_get_the_runner_hints() {
    let (_g, repo) = repo();
    let a = run(&repo, "exit 4", false).acceptance.unwrap();
    let hint = a.hint.unwrap();
    assert!(
        hint.starts_with("acceptance exited 4 after ") && hint.ends_with("s with no output"),
        "{hint}"
    );
    let a = run(&repo, "exit 141", false).acceptance.unwrap();
    let hint = a.hint.unwrap();
    assert!(
        hint.starts_with("acceptance exited 141 (SIGPIPE) after "),
        "{hint}"
    );
    assert!(hint.contains("s with no output: an earlier stage of a pipeline (e.g. \"cmd | grep -q\") can be killed"), "{hint}");
    assert!(
        hint.ends_with("\u{2014} only surfaces with pipefail on"),
        "{hint}"
    );
    let a = run(&repo, "echo text; exit 141", false).acceptance.unwrap();
    assert!(a.hint.unwrap().contains("s: an earlier stage"));
    // Output, or a slow run, gets no empty-output hint.
    assert_eq!(
        run(&repo, "echo why; exit 2", false)
            .acceptance
            .unwrap()
            .hint,
        None
    );
    assert_eq!(run(&repo, "exit 0", false).acceptance.unwrap().hint, None);
}

#[test]
fn pipefail_changes_the_verdict_and_the_shell_label() {
    let (_g, repo) = repo();
    let off = run(&repo, "false | cat", false).acceptance.unwrap();
    assert!(off.passed);
    let on = run(&repo, "false | cat", true).acceptance.unwrap();
    assert!(!on.passed);
    assert_eq!(on.shell, "bash -o pipefail -c");
}

fn path_with_only(dir: &Path, names: &[&str]) -> HashMap<String, String> {
    let mut e = env();
    for name in names {
        let found = std::env::var("PATH")
            .unwrap()
            .split(':')
            .map(|d| Path::new(d).join(name))
            .find(|p| p.is_file())
            .unwrap();
        symlink(found, dir.join(name)).unwrap();
    }
    e.insert("PATH".to_owned(), dir.to_string_lossy().into_owned());
    e
}

#[test]
fn without_bash_the_sh_fallback_runs_the_text_as_one_argument() {
    let (_g, repo) = repo();
    let bin = TempDir::new().unwrap();
    let e = path_with_only(bin.path(), &["sh", "git"]);
    let a = verify_repo(&repo, Some("echo 'hello; world'"), &e, T, false)
        .acceptance
        .unwrap();
    assert_eq!(
        (a.passed, a.shell.as_str(), a.tail.as_str()),
        (true, "sh -c", "hello; world")
    );
    let b = verify_repo(&repo, Some("true"), &e, T, true)
        .acceptance
        .unwrap();
    assert!(b.passed);
    assert!(
        [
            "sh -c (set -o pipefail; ...)",
            "sh -c (pipefail unsupported)"
        ]
        .contains(&b.shell.as_str()),
        "{}",
        b.shell
    );
    // git was reachable through the same PATH.
    assert_eq!(verify_repo(&repo, None, &e, T, false).files, "(no changes)");
}

#[test]
fn the_acceptance_runs_in_the_repo_with_exactly_the_given_environment() {
    let (_g, repo) = repo();
    let mut e = env();
    e.insert("ONLY_THIS".to_owned(), "yes".to_owned());
    let a = verify_repo(&repo, Some("pwd; echo \"$PWD\"; echo \"${ONLY_THIS}\"; echo \"[${PACER_KEY_X-unset}]\"; echo \"[${CARGO_HOME-unset}]\""), &e, T, false)
        .acceptance
        .unwrap();
    assert_eq!(a.tail, format!("{repo}\n{repo}\nyes\n[unset]\n[unset]"));
}

#[test]
fn a_timeout_kills_the_whole_process_group_it_started() {
    let (_g, repo) = repo();
    let pid_file = Path::new(&repo).join("pid");
    let cmd = format!(
        "echo 'start 5 passed'; sleep 60 & echo $! > {}; wait",
        pid_file.display()
    );
    let started = std::time::Instant::now();
    let v = verify_repo(
        &repo,
        Some(&cmd),
        &env(),
        Duration::from_millis(1500),
        false,
    );
    assert!(started.elapsed() < Duration::from_secs(15));
    let a = v.acceptance.clone().unwrap();
    assert!(a.timed_out && !a.passed);
    assert_eq!(
        a.summary.as_deref(),
        Some("acceptance timed out after 1.5 s (acceptance_timeout_min=0.025)")
    );
    assert_eq!(
        a.hint.as_deref(),
        Some(
            "Raise acceptance_timeout_min (or --acceptance-timeout-min) to allow more time, up to 120 minutes."
        )
    );
    assert!(
        a.tail.ends_with(
            "start 5 passed\nacceptance timed out after 1.5 s (acceptance_timeout_min=0.025)"
        ),
        "{}",
        a.tail
    );
    assert_eq!(v.to_json()["acceptance"]["timedOut"], json!(true));
    let pid: i32 = fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let gone = (0..50).any(|_| {
        std::thread::sleep(Duration::from_millis(100));
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_err()
    });
    assert!(
        gone,
        "the backgrounded child of the acceptance run survived the timeout"
    );
}

#[test]
fn an_injected_runner_replaces_only_the_acceptance_process() {
    let (_g, repo) = repo();
    let seen = std::cell::RefCell::new(Vec::<ExecSpec>::new());
    let fake = |spec: &ExecSpec| {
        seen.borrow_mut().push(spec.clone());
        ExecResult {
            code: 141,
            stdout: String::new(),
            stderr: String::new(),
            timed_out: false,
        }
    };
    let v = verify_repo_with(
        &repo,
        Some("anything | grep -q x"),
        &env(),
        Duration::from_secs(5),
        true,
        &fake,
    );
    let spec = seen.borrow()[0].clone();
    assert_eq!(
        &spec.argv[1..],
        ["-o", "pipefail", "-c", "anything | grep -q x"]
    );
    assert!(spec.argv[0].ends_with("/bash"));
    assert_eq!(spec.cwd, Path::new(&repo));
    assert_eq!(spec.timeout, Duration::from_secs(5));
    assert!(v.acceptance.unwrap().hint.unwrap().contains("(SIGPIPE)"));
    assert_eq!(v.files, "(no changes)");
}
