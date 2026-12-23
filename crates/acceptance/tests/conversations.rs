#![allow(clippy::unwrap_used)]
//! S5.8: real native service and PTY host, with only a local Claude stub.
use pacer_acceptance::{Opts, Sandbox, Service};
use pacer_store::TaskStore;
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    os::unix::{
        fs::{PermissionsExt, symlink},
        net::UnixStream,
    },
    path::{Path, PathBuf},
    time::Duration,
};

fn sandbox() -> Sandbox {
    let mut sb=Sandbox::new(Opts {mode:pacer_acceptance::Mode::CoreOff,strategy_yaml:Some("planner: codex\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n".into())});
    let root = sb.home().parent().unwrap().to_path_buf();
    let tmp = root.join("t");
    fs::create_dir_all(&tmp).unwrap();
    sb.set_env("TMPDIR", &tmp.display().to_string());
    sb.set_env("PACER_LOGIN_ENV", "off");
    // Another account's key: `authority leak` below covers it for a chat's agent.
    sb.set_env("PACER_KEY_OTHER", "sk-another-accounts-key-000");
    for name in [
        "osascript",
        "notify-send",
        "open",
        "claude",
        "codex",
        "opencode",
        "grok",
        "cursor",
    ] {
        let path = root.join("stubs").join(name);
        fs::write(&path, "#!/bin/sh\nexit 97\n").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let cli = root.join("stubs/claude");
    fs::write(
        &cli,
        r#"#!/bin/sh
case "$1" in
 --version) echo 'Claude Code 2.0.0'; exit 0 ;;
 --help) echo '--session-id --resume --add-dir --model --settings'; exit 0 ;;
esac
/usr/bin/env > "$PACER_RUN_DIR/stub.env"
/bin/pwd > "$PACER_RUN_DIR/stub.cwd"
printf '%s\n' "$@" > "$PACER_RUN_DIR/stub.argv"
printf 'first-conversation-output\n'
while [ ! -f "$PACER_RUN_DIR/go" ]; do /bin/sleep 0.05; done
exit 0
"#,
    )
    .unwrap();
    sb
}
fn result(sb: &Sandbox, s: &Service, op: &str, p: Value) -> Value {
    let reply = sb.http(s, op, p);
    assert_eq!(reply.status, 200, "{op}: {}", reply.body);
    reply.json()["result"].clone()
}
fn task(sb: &Sandbox, id: &str) -> Value {
    TaskStore::open(sb.pacer_home())
        .unwrap()
        .read(id)
        .unwrap()
        .unwrap()
}
fn socket(dir: &Path) -> PathBuf {
    fs::read_to_string(dir.join("session.sock.path"))
        .map(|p| PathBuf::from(p.trim()))
        .unwrap_or_else(|_| dir.join("session.sock"))
}
struct HostGuard(PathBuf);
impl Drop for HostGuard {
    fn drop(&mut self) {
        use nix::{
            sys::signal::{Signal, kill},
            unistd::Pid,
        };
        let Some(pid) = fs::read_to_string(self.0.join("pid"))
            .or_else(|_| fs::read_to_string(self.0.join("test.spawned.host")))
            .ok()
            .and_then(|p| p.trim().parse::<i32>().ok())
        else {
            return;
        };
        let command = std::process::Command::new("/bin/ps")
            .args(["-ww", "-p", &pid.to_string(), "-o", "command="])
            .output()
            .unwrap();
        if !String::from_utf8_lossy(&command.stdout)
            .contains(&format!("_session {}", self.0.display()))
        {
            return;
        }
        let _ = kill(Pid::from_raw(pid), Signal::SIGTERM);
        for _ in 0..350 {
            if self.0.join("exit").exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        // Kill only this recorded host, after verifying its command again.
        let command = std::process::Command::new("/bin/ps")
            .args(["-ww", "-p", &pid.to_string(), "-o", "command="])
            .output()
            .unwrap();
        if String::from_utf8_lossy(&command.stdout)
            .contains(&format!("_session {}", self.0.display()))
        {
            let _ = kill(Pid::from_raw(pid), Signal::SIGKILL);
        }
    }
}
fn create(sb: &Sandbox, s: &Service, request: &str) -> Value {
    let draft = result(sb, s, "session.draft.create", json!({}));
    result(
        sb,
        s,
        "session.create",
        json!({"request_id":"conversation-one","draftId":draft["id"],"request":request,"repo":sb.repo(),"executor":"claude-code","workspace":{"mode":"current","path":sb.repo()},"attachments":[]}),
    )
}
fn view_first_output(dir: &Path) {
    let mut viewer = UnixStream::connect(socket(dir)).unwrap();
    viewer
        .set_read_timeout(Some(Duration::from_millis(300)))
        .unwrap();
    let hello=json!({"v":1,"versions":[2,2],"client":"cli","label":"S5.8 acceptance","cols":120,"rows":40,"readOnly":true}).to_string();
    let mut wire = vec![1];
    wire.extend_from_slice(&(hello.len() as u32).to_be_bytes());
    wire.extend_from_slice(hello.as_bytes());
    viewer.write_all(&wire).unwrap();
    let end = std::time::Instant::now() + Duration::from_secs(5);
    let mut all = Vec::new();
    while std::time::Instant::now() < end {
        let mut buf = [0; 8192];
        if let Ok(n) = viewer.read(&mut buf) {
            all.extend_from_slice(&buf[..n]);
        }
        if String::from_utf8_lossy(&all).contains("first-conversation-output") {
            return;
        }
    }
    panic!("Viewer did not receive first output");
}
#[test]
fn s1_s3_s4_s6_native_pty_stale_end_large_prompt_and_restart_resume() {
    let sb = sandbox();
    let mut service = sb.serve();
    let created = create(&sb, &service, &"x".repeat(33 * 1024));
    let id = created["task_id"].as_str().unwrap();
    assert_eq!(created["state"], "running");
    let initial = task(&sb, id);
    let dir = PathBuf::from(initial["run"]["dir"].as_str().unwrap());
    let _guard = HostGuard(dir.clone());
    assert!(
        sb.wait_until(Duration::from_secs(10), || socket(&dir).exists()
            && dir.join("stub.env").exists())
    );
    let info = result(&sb, &service, "task.session", json!({"id":id}));
    assert_eq!(info["live"], true);
    view_first_output(&dir);
    assert_eq!(
        fs::read_to_string(dir.join("stub.cwd")).unwrap().trim(),
        sb.repo().canonicalize().unwrap().display().to_string()
    );
    let prompt = dir.join("prompt.md");
    assert_eq!(fs::metadata(&prompt).unwrap().len(), 33 * 1024);
    assert_eq!(
        fs::metadata(prompt).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(
        fs::read_to_string(dir.join("stub.argv"))
            .unwrap()
            .contains("Read the request in")
    );
    let env = fs::read_to_string(dir.join("stub.env")).unwrap();
    for line in env.lines().filter(|l| l.starts_with("PACER_")) {
        assert!(
            ["PACER_HOME=", "PACER_ROLE=executor", "PACER_RUN_DIR="]
                .iter()
                .any(|prefix| line.starts_with(prefix)),
            "authority leak: {line}"
        );
    }
    let metadata: Value =
        serde_json::from_slice(&fs::read(dir.join("interactive.json")).unwrap()).unwrap();
    assert!(metadata.get("reportToken").is_none());
    let stale = sb.http(&service, "session.end", json!({"id":id,"expect_rev":1}));
    assert_eq!(stale.json()["error"]["code"], "conflict");
    assert_eq!(
        result(&sb, &service, "task.session", json!({"id":id}))["live"],
        true
    );
    let identity = initial["conversation"]["agentSessionId"].clone();
    assert!(service.kill_hard(Duration::from_secs(5)).is_some());
    drop(service);
    let service = sb.serve();
    assert_eq!(
        result(&sb, &service, "task.session", json!({"id":id}))["live"],
        true
    );
    view_first_output(&dir);
    fs::write(dir.join("go"), "").unwrap();
    assert!(sb.wait_until(Duration::from_secs(10), || task(&sb, id)["state"] == "done"));
    let ended = task(&sb, id);
    assert_eq!(ended["conversation"]["endReason"], "agent_exit");
    // TypeScript conversation rows have no accountKey.
    let ended = TaskStore::open(sb.pacer_home())
        .unwrap()
        .update(id, ended["rev"].as_i64().unwrap(), 1_000_000_000.0, |row| {
            row["conversation"]
                .as_object_mut()
                .unwrap()
                .remove("accountKey");
        })
        .unwrap();
    let resumed = result(
        &sb,
        &service,
        "session.resume",
        json!({"id":id,"expect_rev":ended["rev"]}),
    );
    assert_eq!(resumed["task_id"], id);
    let record = task(&sb, id);
    let dir2 = PathBuf::from(record["run"]["dir"].as_str().unwrap());
    let _guard2 = HostGuard(dir2.clone());
    assert_ne!(dir, dir2);
    // The shell makes the file before the stub writes into it.
    let argv = || fs::read_to_string(dir2.join("stub.argv")).unwrap_or_default();
    assert!(sb.wait_until(Duration::from_secs(10), || argv().contains("--resume")));
    let argv = argv();
    assert!(argv.contains(identity.as_str().unwrap()));
    fs::write(dir2.join("go"), "").unwrap();
    assert!(sb.wait_until(Duration::from_secs(10), || dir2.join("exit").exists()));
}
#[test]
fn s5_s7_file_boundaries_refuse_escape_and_symlinks() {
    let sb = sandbox();
    let service = sb.serve();
    let created = create(&sb, &service, "read files");
    let id = created["task_id"].as_str().unwrap();
    let record = task(&sb, id);
    let dir = PathBuf::from(record["run"]["dir"].as_str().unwrap());
    let _guard = HostGuard(dir.clone());
    let outside = sb.home().join("private");
    fs::write(&outside, "private").unwrap();
    symlink(&outside, sb.repo().join("escape")).unwrap();
    for reference in [
        outside.display().to_string(),
        "../home/private".into(),
        "escape".into(),
    ] {
        let reply = sb.http(
            &service,
            "session.file.read",
            json!({"id":id,"attempt":1,"reference":reference}),
        );
        assert_eq!(
            reply.json()["error"]["code"],
            "not_allowed",
            "{}",
            reply.body
        );
    }
    assert_eq!(
        result(
            &sb,
            &service,
            "session.file.read",
            json!({"id":id,"attempt":1,"reference":"README.md"})
        )["text"],
        "acceptance\n"
    );
    assert_eq!(fs::read_to_string(outside).unwrap(), "private");
    let missing = sb.http(
        &service,
        "session.attachment.prepare",
        json!({"id":id,"attachmentId":"123e4567-e89b-12d3-a456-426614174000"}),
    );
    assert_ne!(missing.status, 200);
    // Another write lands while the session is being stopped: the end is still answered and recorded.
    let other = sb.pacer_home().join(".test-session-end-other-write");
    fs::write(&other, "").unwrap();
    let current = task(&sb, id);
    let stopped = result(
        &sb,
        &service,
        "session.end",
        json!({"id":id,"expect_rev":current["rev"]}),
    );
    assert!(!other.exists());
    assert_eq!(stopped["state"], "stopped");
    assert_eq!(stopped["conversation"]["endReason"], "user");
    assert_eq!(stopped["conversation"]["activity"], "ended");
    assert!(sb.wait_until(Duration::from_secs(10), || dir.join("exit").exists()));
    // The liveness pass finds the session gone while its host fails the stop: it ended, so no error.
    fs::write(&other, "ended").unwrap();
    let gone = result(
        &sb,
        &service,
        "session.end",
        json!({"id":id,"expect_rev":task(&sb, id)["rev"]}),
    );
    assert!(!other.exists());
    assert_eq!(gone["conversation"]["activity"], "ended");
    assert!(gone["conversation"]["stopError"].is_null(), "{gone}");
}
#[test]
fn s2_executor_cannot_create_a_conversation() {
    let mut sb = sandbox();
    sb.set_env("PACER_ROLE", "executor");
    let service = sb.serve();
    let reply = sb.http(&service, "session.create", json!({}));
    assert_eq!(
        reply.json()["error"]["code"],
        "not_allowed",
        "{}",
        reply.body
    );
}

#[test]
fn new_workspace_retains_branch_and_end_preserves_settled_state() {
    let sb = sandbox();
    let service = sb.serve();
    let draft = result(&sb, &service, "session.draft.create", json!({}));
    let base = std::process::Command::new("git")
        .args([
            "-C",
            sb.repo().to_str().unwrap(),
            "branch",
            "--show-current",
        ])
        .output()
        .unwrap();
    let base = String::from_utf8(base.stdout).unwrap();
    let created = result(
        &sb,
        &service,
        "session.create",
        json!({"request_id":"new-tree", "draftId":draft["id"], "request":"work", "repo":sb.repo(), "executor":"claude-code", "workspace":{"mode":"new", "base":base.trim()}, "attachments":[]}),
    );
    let id = created["task_id"].as_str().unwrap();
    let record = task(&sb, id);
    let dir = PathBuf::from(record["run"]["dir"].as_str().unwrap());
    let _guard = HostGuard(dir.clone());
    assert_eq!(record["brief"]["repo"], json!(sb.repo()));
    let branch = format!("pacer/{id}");
    assert!(
        std::process::Command::new("git")
            .args([
                "-C",
                sb.repo().to_str().unwrap(),
                "show-ref",
                "--verify",
                &format!("refs/heads/{branch}")
            ])
            .status()
            .unwrap()
            .success()
    );
    let tree = PathBuf::from(record["worktree"].as_str().unwrap());
    fs::write(tree.join("new-file"), "committed work").unwrap();
    assert!(
        std::process::Command::new("git")
            .args(["-C", tree.to_str().unwrap(), "add", "new-file"])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        std::process::Command::new("git")
            .args([
                "-C",
                tree.to_str().unwrap(),
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "-m",
                "test work"
            ])
            .status()
            .unwrap()
            .success()
    );
    let diff = std::process::Command::new("git")
        .args([
            "-C",
            sb.repo().to_str().unwrap(),
            "diff",
            "--name-only",
            &format!("{}...{branch}", base.trim()),
        ])
        .output()
        .unwrap();
    assert!(String::from_utf8(diff.stdout).unwrap().contains("new-file"));
    fs::write(dir.join("go"), "").unwrap();
    assert!(sb.wait_until(Duration::from_secs(10), || task(&sb, id)["state"] == "done"));
    assert!(
        std::process::Command::new("git")
            .args([
                "-C",
                sb.repo().to_str().unwrap(),
                "worktree",
                "remove",
                tree.to_str().unwrap()
            ])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        std::process::Command::new("git")
            .args([
                "-C",
                sb.repo().to_str().unwrap(),
                "show",
                &format!("{branch}:new-file")
            ])
            .status()
            .unwrap()
            .success()
    );
    let done = task(&sb, id);
    let ended = result(
        &sb,
        &service,
        "session.end",
        json!({"id":id,"expect_rev":done["rev"]}),
    );
    assert_eq!(ended["state"], "done");
    assert_eq!(ended["conversation"]["endReason"], "user");
}

#[test]
fn reconcile_recovers_stopped_host_and_does_not_infer_death_from_missing_pid() {
    let sb = sandbox();
    let mut service = sb.serve();
    let created = create(&sb, &service, "reconcile");
    let id = created["task_id"].as_str().unwrap();
    let record = task(&sb, id);
    let dir = PathBuf::from(record["run"]["dir"].as_str().unwrap());
    let _guard = HostGuard(dir.clone());
    assert!(sb.wait_until(Duration::from_secs(10), || dir.join("stub.argv").exists()));
    let _missing = MissingPid::remove(&dir);
    std::thread::sleep(Duration::from_secs(5));
    assert_eq!(task(&sb, id)["state"], "running");
    let ps = sb.home().parent().unwrap().join("stubs/ps");
    fs::write(&ps, "#!/bin/sh\nexit 1\n").unwrap();
    fs::set_permissions(&ps, fs::Permissions::from_mode(0o755)).unwrap();
    std::thread::sleep(Duration::from_secs(5));
    assert_eq!(task(&sb, id)["state"], "running");
    fs::remove_file(ps).unwrap();
    assert!(service.kill_hard(Duration::from_secs(5)).is_some());
    drop(service);
    let current = task(&sb, id);
    TaskStore::open(sb.pacer_home())
        .unwrap()
        .update(
            id,
            current["rev"].as_i64().unwrap(),
            1_000_000_000.0,
            |row| {
                row["state"] = json!("stopped");
                row["conversation"]["endReason"] = json!("user");
            },
        )
        .unwrap();
    let _service = sb.serve();
    assert!(sb.wait_until(Duration::from_secs(15), || dir.join("exit").exists()));
    assert_eq!(task(&sb, id)["state"], "stopped");
}

#[test]
fn failed_create_preflight_does_not_create_worktree() {
    let sb = sandbox();
    let service = sb.serve();
    let draft = result(&sb, &service, "session.draft.create", json!({}));
    let base = std::process::Command::new("git")
        .args([
            "-C",
            sb.repo().to_str().unwrap(),
            "branch",
            "--show-current",
        ])
        .output()
        .unwrap();
    let base = String::from_utf8(base.stdout).unwrap();
    let before = std::process::Command::new("git")
        .args([
            "-C",
            sb.repo().to_str().unwrap(),
            "worktree",
            "list",
            "--porcelain",
        ])
        .output()
        .unwrap()
        .stdout;
    let reply = sb.http(&service, "session.create", json!({"request_id":"failed-tree", "draftId":draft["id"], "request":"work", "repo":sb.repo(), "executor":"claude-code", "workspace":{"mode":"new", "base":base.trim()}, "attachments":["123e4567-e89b-12d3-a456-426614174000"]}));
    assert_ne!(reply.status, 200, "{}", reply.body);
    let after = std::process::Command::new("git")
        .args([
            "-C",
            sb.repo().to_str().unwrap(),
            "worktree",
            "list",
            "--porcelain",
        ])
        .output()
        .unwrap()
        .stdout;
    assert_eq!(before, after);
}

#[test]
fn resume_admits_the_saved_brief_before_requeueing() {
    let sb = sandbox();
    let service = sb.serve();
    let created = create(&sb, &service, "admission");
    let id = created["task_id"].as_str().unwrap();
    let initial = task(&sb, id);
    let dir = PathBuf::from(initial["run"]["dir"].as_str().unwrap());
    let _guard = HostGuard(dir.clone());
    fs::write(dir.join("go"), "").unwrap();
    assert!(sb.wait_until(Duration::from_secs(10), || task(&sb, id)["state"] == "done"));
    let ended = task(&sb, id);
    let invalid = TaskStore::open(sb.pacer_home())
        .unwrap()
        .update(id, ended["rev"].as_i64().unwrap(), 1_000_000_000.0, |row| {
            row["brief"]["goal"] = json!("")
        })
        .unwrap();
    let reply = sb.http(
        &service,
        "session.resume",
        json!({"id":id,"expect_rev":invalid["rev"]}),
    );
    assert_eq!(
        reply.json()["error"]["code"],
        "not_allowed",
        "{}",
        reply.body
    );
    assert_eq!(reply.json()["error"]["message"], "goal is required");
    assert_eq!(task(&sb, id)["state"], "done");
    assert_eq!(task(&sb, id)["run"], invalid["run"]);
    let restored = TaskStore::open(sb.pacer_home())
        .unwrap()
        .update(
            id,
            invalid["rev"].as_i64().unwrap(),
            1_000_000_000.0,
            |row| row["brief"]["goal"] = json!("admission"),
        )
        .unwrap();
    fs::write(
        sb.pacer_home().join("blocked.json"),
        r#"{"claude":{"reason":"test","until":null}}"#,
    )
    .unwrap();
    let blocked = sb.http(
        &service,
        "session.resume",
        json!({"id":id,"expect_rev":restored["rev"]}),
    );
    assert_eq!(
        blocked.json()["error"]["message"],
        "claude-code: Blocked by you",
        "{}",
        blocked.body
    );
    fs::remove_file(sb.pacer_home().join("blocked.json")).unwrap();
    fs::write(
        sb.pacer_home().join("exhausted.json"),
        r#"{"claude":2100000000}"#,
    )
    .unwrap();
    fs::create_dir_all(sb.pacer_home().join("state")).unwrap();
    fs::write(
        sb.pacer_home().join("state/exhausted-evidence.json"),
        r#"{"claude":{"until":2100000000,"manual":true,"observedAt":1700000000,"scope":null}}"#,
    )
    .unwrap();
    let exhausted = sb.http(
        &service,
        "session.resume",
        json!({"id":id,"expect_rev":restored["rev"]}),
    );
    assert_eq!(
        exhausted.json()["error"]["message"],
        "claude-code: exhausted",
        "{}",
        exhausted.body
    );
    fs::remove_file(sb.pacer_home().join("exhausted.json")).unwrap();
    fs::remove_file(sb.pacer_home().join("state/exhausted-evidence.json")).unwrap();

    let strategy_path = sb.pacer_home().join("strategy.yaml");
    let strategy = fs::read_to_string(&strategy_path).unwrap();
    fs::write(
        &strategy_path,
        strategy.replace("claude-code: {}", "claude-code: {enabled: false}"),
    )
    .unwrap();
    let disabled = sb.http(
        &service,
        "session.resume",
        json!({"id":id,"expect_rev":restored["rev"]}),
    );
    assert_eq!(
        disabled.json()["error"]["message"],
        "claude-code: disabled",
        "{}",
        disabled.body
    );
    fs::write(strategy_path, strategy).unwrap();
    let cli = sb.home().parent().unwrap().join("stubs/claude");
    let script = fs::read_to_string(&cli).unwrap();
    fs::write(
        &cli,
        script.replace(
            "--session-id --resume --add-dir --model --settings",
            "--session-id --add-dir --model --settings",
        ),
    )
    .unwrap();
    let incapable = sb.http(
        &service,
        "session.resume",
        json!({"id":id,"expect_rev":restored["rev"]}),
    );
    assert_eq!(
        incapable.json()["error"]["message"],
        "claude-code is missing interactive CLI option --resume",
        "{}",
        incapable.body
    );
    fs::write(cli, script).unwrap();
    let no_identity = TaskStore::open(sb.pacer_home())
        .unwrap()
        .update(
            id,
            restored["rev"].as_i64().unwrap(),
            1_000_000_000.0,
            |row| {
                row["conversation"]
                    .as_object_mut()
                    .unwrap()
                    .remove("agentSessionId");
                row["run"].as_object_mut().unwrap().remove("agentSession");
            },
        )
        .unwrap();
    let reply = sb.http(
        &service,
        "session.resume",
        json!({"id":id,"expect_rev":no_identity["rev"]}),
    );
    assert_eq!(
        reply.json()["error"]["message"],
        "The agent did not report a resumable session identity"
    );
}

#[cfg(feature = "test-seams")]
#[test]
fn failed_create_after_worktree_creation_removes_tree_and_branch() {
    let mut sb = sandbox();
    sb.set_env("PACER_TEST_SESSION_CREATE_AFTER_WORKTREE", "fail");
    let service = sb.serve();
    let draft = result(&sb, &service, "session.draft.create", json!({}));
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(sb.repo())
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    let before = git(&["worktree", "list", "--porcelain"]);
    let branches = git(&["for-each-ref", "refs/heads/pacer/"]);
    let base = git(&["branch", "--show-current"]);
    let reply = sb.http(&service, "session.create", json!({"request_id":"post-tree-failure","draftId":draft["id"],"request":"work","repo":sb.repo(),"executor":"claude-code","workspace":{"mode":"new","base":base.trim()},"attachments":[]}));
    assert_eq!(
        reply.json()["error"]["message"],
        "Injected failure after worktree creation",
        "{}",
        reply.body
    );
    let tree =
        PathBuf::from(fs::read_to_string(sb.pacer_home().join("test-created-worktree")).unwrap());
    assert!(!tree.exists());
    assert_eq!(git(&["worktree", "list", "--porcelain"]), before);
    assert_eq!(git(&["for-each-ref", "refs/heads/pacer/"]), branches);
}

#[test]
fn resume_refuses_active_rows_and_a_settled_row_with_a_live_host() {
    let sb = sandbox();
    let service = sb.serve();
    let created = create(&sb, &service, "live refusal");
    let id = created["task_id"].as_str().unwrap();
    let current = task(&sb, id);
    let dir = PathBuf::from(current["run"]["dir"].as_str().unwrap());
    let _guard = HostGuard(dir.clone());
    assert!(sb.wait_until(Duration::from_secs(10), || dir.join("stub.argv").exists()));
    let active = sb.http(
        &service,
        "session.resume",
        json!({"id":id,"expect_rev":current["rev"]}),
    );
    assert_eq!(
        active.json()["error"]["message"],
        "Session is active or changed; refresh and try again"
    );
    let current = task(&sb, id);
    let settled = TaskStore::open(sb.pacer_home())
        .unwrap()
        .update(
            id,
            current["rev"].as_i64().unwrap(),
            1_000_000_000.0,
            |row| row["state"] = json!("done"),
        )
        .unwrap();
    let stopping = sb.http(
        &service,
        "session.resume",
        json!({"id":id,"expect_rev":settled["rev"]}),
    );
    assert_eq!(
        stopping.json()["error"]["message"],
        "The previous session is still stopping; wait and try again"
    );
    fs::write(dir.join("go"), "").unwrap();
    assert!(sb.wait_until(Duration::from_secs(10), || dir.join("exit").exists()));
}

// Restore PID evidence before HostGuard runs, including on assertion failures.
struct MissingPid {
    path: PathBuf,
    bytes: Vec<u8>,
}
impl MissingPid {
    fn remove(dir: &Path) -> Self {
        let path = dir.join("pid");
        let bytes = fs::read(&path).unwrap();
        fs::remove_file(&path).unwrap();
        Self { path, bytes }
    }
}
impl Drop for MissingPid {
    fn drop(&mut self) {
        let _ = fs::write(&self.path, &self.bytes);
    }
}

#[test]
fn missing_pid_end_stops_host() {
    let sb = sandbox();
    let service = sb.serve();
    let created = create(&sb, &service, "missing pid end");
    let id = created["task_id"].as_str().unwrap();
    let dir = PathBuf::from(task(&sb, id)["run"]["dir"].as_str().unwrap());
    let _guard = HostGuard(dir.clone());
    assert!(sb.wait_until(Duration::from_secs(10), || dir.join("stub.argv").exists()));
    let _missing = MissingPid::remove(&dir);
    // Also lose runnerPid: end must recover the host from the process table.
    let current = task(&sb, id);
    let current = TaskStore::open(sb.pacer_home())
        .unwrap()
        .update(
            id,
            current["rev"].as_i64().unwrap(),
            1_000_000_000.0,
            |row| {
                row.as_object_mut().unwrap().remove("runnerPid");
            },
        )
        .unwrap();
    result(
        &sb,
        &service,
        "session.end",
        json!({"id":id,"expect_rev":current["rev"]}),
    );
    assert!(
        sb.wait_until(Duration::from_secs(5), || dir.join("exit").exists()),
        "end orphaned the missing-pid host"
    );
}

#[cfg(feature = "test-seams")]
#[test]
fn post_spawn_failure_is_reaped_before_return_and_stays_settled_on_restart() {
    let mut sb = sandbox();
    sb.set_env("PACER_TEST_SESSION_POST_SPAWN", "1");
    let mut service = sb.serve();
    let created = create(&sb, &service, "post spawn failure");
    let id = created["task_id"].as_str().unwrap();
    let current = task(&sb, id);
    let dir = PathBuf::from(current["run"]["dir"].as_str().unwrap());
    assert_eq!(created["state"], "failed");
    assert_ne!(current["conversation"]["stopPending"], true);
    assert!(dir.join("exit").exists());
    let host_pid = fs::read_to_string(dir.join("pid")).unwrap();
    assert_process_gone(host_pid.trim());
    assert!(service.kill_hard(Duration::from_secs(5)).is_some());
    drop(service);
    let _service = sb.serve();
    assert_eq!(task(&sb, id)["state"], "failed");
}

#[cfg(feature = "test-seams")]
fn assert_process_gone(pid: &str) {
    let output = std::process::Command::new("/bin/ps")
        .args(["-p", pid, "-o", "stat="])
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&output.stdout).trim().is_empty(),
        "process {pid} survived launch failure"
    );
}

#[cfg(feature = "test-seams")]
#[test]
fn identity_probe_and_write_failures_reap_host_and_fail_row_without_pending_stop() {
    for fault in ["host-probe", "host-write", "child-probe", "child-write"] {
        let mut sb = sandbox();
        sb.set_env("PACER_TEST_SESSION_IDENTITY", fault);
        let service = sb.serve();
        let created = create(&sb, &service, fault);
        let id = created["task_id"].as_str().unwrap();
        let current = task(&sb, id);
        let dir = PathBuf::from(current["run"]["dir"].as_str().unwrap());
        let _guard = HostGuard(dir.clone());
        assert_eq!(created["state"], "failed", "{fault}");
        assert_ne!(current["conversation"]["stopPending"], true, "{fault}");
        let pid = fs::read_to_string(dir.join("test.spawned.host")).unwrap();
        assert_process_gone(pid.trim());
        if let Ok(pid) = fs::read_to_string(dir.join("test.spawned.child")) {
            assert_process_gone(pid.trim());
        }
        assert!(!dir.join("host.launch.ready").exists(), "{fault}");
        assert!(!dir.join("stub.argv").exists() || fault.starts_with("child-"));
        let output = std::process::Command::new("/bin/ps")
            .args(["-axww", "-o", "command="])
            .output()
            .unwrap();
        assert!(
            !String::from_utf8_lossy(&output.stdout)
                .lines()
                .any(|line| line.ends_with(&format!("_session {}", dir.display()))),
            "{fault}: orphan host"
        );
    }
}

#[test]
fn resume_binds_stored_account_but_allows_model_change_and_legacy_rows() {
    let sb = sandbox();
    let strategy_path = sb.pacer_home().join("strategy.yaml");
    let strategy = fs::read_to_string(&strategy_path)
        .unwrap()
        .replace("claude-code", "claude-code#claude");
    let original_home = sb.home().join("original-account");
    fs::create_dir_all(&original_home).unwrap();
    let original_account = format!(
        "claude: {{kind: claude, home: {}}}",
        original_home.display()
    );
    fs::write(
        &strategy_path,
        strategy.replace("claude: {kind: claude}", &original_account),
    )
    .unwrap();
    let service = sb.serve();
    let draft = result(&sb, &service, "session.draft.create", json!({}));
    let created = result(
        &sb,
        &service,
        "session.create",
        json!({"request_id":"account-binding","draftId":draft["id"],"request":"account binding","repo":sb.repo(),"executor":"claude-code#claude","workspace":{"mode":"current","path":sb.repo()},"attachments":[]}),
    );
    let id = created["task_id"].as_str().unwrap();
    let original = task(&sb, id);
    let dir = PathBuf::from(original["run"]["dir"].as_str().unwrap());
    let _guard = HostGuard(dir.clone());
    fs::write(dir.join("go"), "").unwrap();
    assert!(sb.wait_until(Duration::from_secs(10), || task(&sb, id)["state"] == "done"));
    let ended = task(&sb, id);
    let path = sb.pacer_home().join("strategy.yaml");
    let strategy = fs::read_to_string(&path).unwrap();
    // The account key includes account configuration and agent, not model.
    let model_strategy = strategy.replace(
        "claude-code#claude: {}",
        "claude-code#claude: {model: sonnet}",
    );
    fs::write(&path, &model_strategy).unwrap();
    result(
        &sb,
        &service,
        "session.resume",
        json!({"id":id,"expect_rev":ended["rev"]}),
    );
    let model_run = task(&sb, id);
    let dir2 = PathBuf::from(model_run["run"]["dir"].as_str().unwrap());
    let _guard2 = HostGuard(dir2.clone());
    assert_eq!(
        model_run["conversation"]["accountKey"],
        original["conversation"]["accountKey"]
    );
    assert!(sb.wait_until(Duration::from_secs(10), || dir2.join("stub.argv").exists()));
    assert!(
        fs::read_to_string(dir2.join("stub.argv"))
            .unwrap()
            .contains("sonnet")
    );
    fs::write(dir2.join("go"), "").unwrap();
    assert!(sb.wait_until(Duration::from_secs(10), || task(&sb, id)["state"] == "done"));
    let ended = task(&sb, id);
    let account_home = sb.home().join("changed-account");
    fs::create_dir_all(&account_home).unwrap();
    fs::write(
        &path,
        model_strategy.replace(
            &original_account,
            &format!("claude: {{kind: claude, home: {}}}", account_home.display()),
        ),
    )
    .unwrap();
    let reply = sb.http(
        &service,
        "session.resume",
        json!({"id":id,"expect_rev":ended["rev"]}),
    );
    // Clean up a mutation's incorrectly launched attempt as well.
    let after = task(&sb, id);
    let _foreign_attempt_guard = HostGuard(PathBuf::from(after["run"]["dir"].as_str().unwrap()));
    assert_eq!(
        reply.json()["error"]["code"],
        "not_allowed",
        "{}",
        reply.body
    );
    assert!(
        reply.json()["error"]["message"]
            .as_str()
            .unwrap()
            .contains("account changed")
    );
    assert_eq!(after["run"], ended["run"]);
    let legacy = TaskStore::open(sb.pacer_home())
        .unwrap()
        .update(id, ended["rev"].as_i64().unwrap(), 1_000_000_000.0, |row| {
            row["conversation"]
                .as_object_mut()
                .unwrap()
                .remove("accountKey");
        })
        .unwrap();
    result(
        &sb,
        &service,
        "session.resume",
        json!({"id":id,"expect_rev":legacy["rev"]}),
    );
    let resumed = task(&sb, id);
    let dir3 = PathBuf::from(resumed["run"]["dir"].as_str().unwrap());
    let _guard3 = HostGuard(dir3.clone());
    assert!(sb.wait_until(Duration::from_secs(10), || dir3.join("stub.argv").exists()));
    fs::write(dir3.join("go"), "").unwrap();
    assert!(sb.wait_until(Duration::from_secs(10), || dir3.join("exit").exists()));
}

fn upload(service: &Service, draft: &str, bytes: &[u8]) -> (u16, Value) {
    use std::net::TcpStream;
    let mut stream = TcpStream::connect(("127.0.0.1", service.port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(15)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(15)))
        .unwrap();
    write!(stream, "POST /v3/attachments?draft={draft}&batch=acceptance HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\nContent-Type: text/plain\r\nX-Pacer-Filename: evidence.txt\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", service.port, service.token, bytes.len()).unwrap();
    // A refusing streaming server may close after reading the over-limit chunk.
    let _ = stream.write_all(bytes);
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    let (head, body) = reply.split_once("\r\n\r\n").unwrap();
    let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    let body = if head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        let mut raw = body.as_bytes();
        let mut decoded = Vec::new();
        loop {
            let end = raw.windows(2).position(|w| w == b"\r\n").unwrap();
            let size =
                usize::from_str_radix(std::str::from_utf8(&raw[..end]).unwrap(), 16).unwrap();
            if size == 0 {
                break;
            }
            decoded.extend_from_slice(&raw[end + 2..end + 2 + size]);
            raw = &raw[end + 2 + size + 2..];
        }
        String::from_utf8(decoded).unwrap()
    } else {
        body.into()
    };
    (status, serde_json::from_str(&body).unwrap())
}

#[test]
fn attachment_prepare_claims_upload_and_delivers_reference_to_pty() {
    let sb = sandbox();
    let cli = sb.home().parent().unwrap().join("stubs/claude");
    let script = fs::read_to_string(&cli).unwrap().replace(
        "while [ ! -f", "IFS= read -r delivered\nprintf '%s' \"$delivered\" > \"$PACER_RUN_DIR/delivered\"\nwhile [ ! -f");
    fs::write(cli, script).unwrap();
    let service = sb.serve();
    let created = create(&sb, &service, "attachment delivery");
    let id = created["task_id"].as_str().unwrap();
    let current = task(&sb, id);
    let dir = PathBuf::from(current["run"]["dir"].as_str().unwrap());
    let _guard = HostGuard(dir.clone());
    assert!(
        sb.wait_until(Duration::from_secs(10), || dir.join("stub.argv").exists()
            && socket(&dir).exists())
    );
    let draft = current["sessionDraftId"].as_str().unwrap();
    let (status, file) = upload(&service, draft, b"attachment evidence\n");
    assert_eq!(status, 201, "{file}");
    let prepared = result(
        &sb,
        &service,
        "session.attachment.prepare",
        json!({"id":id,"attachmentId":file["id"]}),
    );
    assert_eq!(prepared["kind"], "reference");
    assert_eq!(prepared["requiresUserSubmit"], true);
    let text = prepared["text"].as_str().unwrap();
    assert!(text.contains("evidence.txt"));
    let mut store = TaskStore::open(sb.pacer_home()).unwrap();
    assert!(pacer_store::attachments::owned(&mut store, file["id"].as_str().unwrap(), id).unwrap());
    let file = pacer_store::attachments::read(
        &mut store,
        draft,
        file["id"].as_str().unwrap(),
        1_000_000_000.0,
    )
    .unwrap();
    assert_eq!(fs::read(&file.path).unwrap(), b"attachment evidence\n");
    assert!(text.contains(&file.path.display().to_string()));
    let mut viewer = UnixStream::connect(socket(&dir)).unwrap();
    let hello = json!({"v":1,"versions":[2,2],"client":"cli","label":"attachment acceptance","cols":120,"rows":40}).to_string();
    for (kind, body) in [(1u8, hello), (10, format!("{text}\r"))] {
        let mut frame = vec![kind];
        frame.extend_from_slice(&(body.len() as u32).to_be_bytes());
        frame.extend_from_slice(body.as_bytes());
        viewer.write_all(&frame).unwrap();
    }
    assert!(sb.wait_until(Duration::from_secs(5), || {
        fs::read_to_string(dir.join("delivered")).is_ok_and(|body| body == text)
    }));
    fs::write(dir.join("go"), "").unwrap();
    assert!(sb.wait_until(Duration::from_secs(10), || dir.join("exit").exists()));
}

#[test]
fn attachment_prepare_refuses_another_drafts_file() {
    let sb = sandbox();
    let service = sb.serve();
    let created = create(&sb, &service, "foreign attachment");
    let id = created["task_id"].as_str().unwrap();
    let current = task(&sb, id);
    let _guard = HostGuard(PathBuf::from(current["run"]["dir"].as_str().unwrap()));
    let foreign = result(&sb, &service, "session.draft.create", json!({}));
    let (status, file) = upload(
        &service,
        foreign["id"].as_str().unwrap(),
        b"foreign evidence",
    );
    assert_eq!(status, 201, "{file}");
    let reply = sb.http(
        &service,
        "session.attachment.prepare",
        json!({"id":id,"attachmentId":file["id"]}),
    );
    assert_eq!(reply.json()["error"]["code"], "not_found", "{}", reply.body);
    let mut store = TaskStore::open(sb.pacer_home()).unwrap();
    assert!(
        !pacer_store::attachments::owned(&mut store, file["id"].as_str().unwrap(), id).unwrap()
    );
}

#[test]
fn attachment_upload_refuses_oversize_without_leaving_a_ready_file() {
    let sb = sandbox();
    let service = sb.serve();
    let draft = result(&sb, &service, "session.draft.create", json!({}));
    let draft = draft["id"].as_str().unwrap();
    let (status, reply) = upload(&service, draft, &vec![b'x'; 25 * 1024 * 1024 + 1]);
    assert_eq!(status, 413, "{reply}");
    assert_eq!(reply["error"]["code"], "too_large");
    let listing = sb.http_raw(&service, "GET", &format!("/v3/attachments?draft={draft}"));
    assert_eq!(listing.status, 200, "{}", listing.body);
    assert_eq!(listing.json(), json!([]));
}

#[test]
fn missing_pid_live_attempt_refuses_resume() {
    let sb = sandbox();
    let service = sb.serve();
    let created = create(&sb, &service, "missing pid resume");
    let id = created["task_id"].as_str().unwrap();
    let current = task(&sb, id);
    let dir = PathBuf::from(current["run"]["dir"].as_str().unwrap());
    let _guard = HostGuard(dir.clone());
    assert!(sb.wait_until(Duration::from_secs(10), || dir.join("stub.argv").exists()));
    let _missing = MissingPid::remove(&dir);
    let current = task(&sb, id);
    let current = TaskStore::open(sb.pacer_home())
        .unwrap()
        .update(
            id,
            current["rev"].as_i64().unwrap(),
            1_000_000_000.0,
            |row| {
                row["state"] = json!("stopped");
            },
        )
        .unwrap();
    let reply = sb.http(
        &service,
        "session.resume",
        json!({"id":id,"expect_rev":current["rev"]}),
    );
    let after = task(&sb, id);
    let _overlap_guard = HostGuard(PathBuf::from(after["run"]["dir"].as_str().unwrap()));
    assert_eq!(reply.json()["error"]["code"], "conflict", "{}", reply.body);
    assert_eq!(current["run"], after["run"]);
}

#[test]
fn stale_present_pid_end_and_reconcile_stop_authenticated_real_host() {
    use std::process::{Child, Command};
    struct Sentinel(Child);
    impl Drop for Sentinel {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    for reconcile in [false, true] {
        let sb = sandbox();
        let service = sb.serve();
        let created = create(&sb, &service, "stale present pid");
        let id = created["task_id"].as_str().unwrap();
        let dir = PathBuf::from(task(&sb, id)["run"]["dir"].as_str().unwrap());
        let _guard = HostGuard(dir.clone());
        assert!(sb.wait_until(Duration::from_secs(10), || dir.join("stub.argv").exists()));
        let real = fs::read_to_string(dir.join("pid")).unwrap();
        let mut sentinel = Sentinel(Command::new("/bin/sleep").arg("60").spawn().unwrap());
        fs::write(dir.join("pid"), sentinel.0.id().to_string()).unwrap();
        let current = task(&sb, id);
        if reconcile {
            TaskStore::open(sb.pacer_home())
                .unwrap()
                .update(
                    id,
                    current["rev"].as_i64().unwrap(),
                    1_000_000_000.0,
                    |row| {
                        row["state"] = json!("stopped");
                        row["conversation"]["endReason"] = json!("user");
                    },
                )
                .unwrap();
        } else {
            result(
                &sb,
                &service,
                "session.end",
                json!({"id":id,"expect_rev":current["rev"]}),
            );
        }
        assert!(
            sb.wait_until(Duration::from_secs(15), || dir.join("exit").exists()),
            "real host survived contradictory PID evidence"
        );
        assert!(sb.wait_until(Duration::from_secs(5), || {
            let output = Command::new("/bin/ps")
                .args(["-p", real.trim(), "-o", "stat="])
                .output()
                .unwrap();
            String::from_utf8_lossy(&output.stdout).trim().is_empty()
        }));
        assert_eq!(
            fs::read_to_string(dir.join("pid")).unwrap().trim(),
            real.trim()
        );
        let request_time = fs::metadata(dir.join("host.stop.request"))
            .unwrap()
            .modified()
            .unwrap();
        std::thread::sleep(Duration::from_millis(4500));
        assert_eq!(
            fs::metadata(dir.join("host.stop.request"))
                .unwrap()
                .modified()
                .unwrap(),
            request_time,
            "reconcile repeated a settled stop"
        );
        assert!(sentinel.0.try_wait().unwrap().is_none());
        assert_eq!(task(&sb, id)["state"], "stopped");
        let logs = fs::read_dir(sb.home().parent().unwrap())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("stderr-serve")
            })
            .filter_map(|entry| fs::read_to_string(entry.path()).ok())
            .collect::<String>();
        assert!(
            logs.contains("contradictory host PID evidence"),
            "missing contradiction diagnostic: {logs}"
        );
    }
}

#[test]
fn ts_created_conversations_end_or_show_truthful_stop_failure_after_upgrade() {
    use std::process::Command;
    let sb = sandbox();
    let service = sb.serve();
    let source =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test/fixtures/legacy-session/create.ts");
    for (mode, id) in [
        ("verified", "t-20261213-184600-abcd"),
        ("unverifiable", "t-20261213-184601-abcd"),
        ("child-mismatch", "t-20261213-184602-abcd"),
        ("child-parent", "t-20261213-184603-abcd"),
        ("sibling-original", "t-20261213-184604-abcd"),
        ("sibling-recorded", "t-20261213-184605-abcd"),
    ] {
        let dir = sb.pacer_home().join("runs").join(id).join("1");
        struct Sentinel(std::process::Child);
        impl Drop for Sentinel {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let mut sentinel = Sentinel(Command::new("/bin/sleep").arg("60").spawn().unwrap());
        struct Release(PathBuf, PathBuf);
        impl Drop for Release {
            fn drop(&mut self) {
                let _ = fs::write(self.1.join("release"), "1");
                let end = std::time::Instant::now() + Duration::from_secs(5);
                while !self.0.join("exit").exists() && std::time::Instant::now() < end {
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        }
        let _guard = Release(dir.clone(), sb.home());
        let _ = fs::remove_file(sb.home().join("ready"));
        let _ = fs::remove_file(sb.home().join("release"));
        let output = Command::new("bun")
            .arg(&source)
            .arg(&dir)
            .arg(mode)
            .env("HOME", sb.home())
            .env("PACER_HOME", sb.pacer_home())
            .env("PACER_LOGIN_ENV", "off")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            format!(
                "status {:?}: {}; host: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr),
                fs::read_to_string(sb.home().join("legacy-errors")).unwrap_or_default()
            )
        );
        assert!(sb.wait_until(Duration::from_secs(5), || {
            sb.home().join("ready").exists()
        }));
        assert!(sb.wait_until(Duration::from_secs(5), || socket(&dir).exists()));
        assert!(
            socket(&dir).starts_with(sb.home().parent().unwrap()),
            "legacy socket escaped sandbox: {}",
            socket(&dir).display()
        );
        let pid: u32 = String::from_utf8(output.stdout)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let mut store = TaskStore::open(sb.pacer_home()).unwrap();
        store
            .insert(
                &json!({"id":id,"rev":1,"state":"running","createdAt":1_800_000_000.0,"attempts":[],
            "interactionMode":"conversation","conversation":{"activity":"working"},"runnerPid":pid,
            "brief":{"goal":"legacy upgrade","repo":sb.repo()},"run":{"dir":dir,"attempt":1}}),
                1_800_000_000.0,
            )
            .unwrap();
        if mode == "child-parent" {
            fs::write(dir.join("child"), sentinel.0.id().to_string()).unwrap();
        }
        let current = task(&sb, id);
        let reply = sb.http(
            &service,
            "session.end",
            json!({"id":id,"expect_rev":current["rev"]}),
        );
        let current = task(&sb, id);
        assert!(sentinel.0.try_wait().unwrap().is_none());
        if mode == "verified" {
            assert_eq!(reply.status, 200, "{}", reply.body);
            assert_eq!(current["conversation"]["activity"], "ended");
            assert!(dir.join("exit").exists());
        } else {
            assert_ne!(reply.status, 200, "{}", reply.body);
            assert_eq!(current["conversation"]["activity"], "stop-failed");
            assert!(
                current["conversation"]["stopError"]
                    .as_str()
                    .unwrap()
                    .contains(if mode == "unverifiable" {
                        "Legacy host"
                    } else {
                        "Legacy child"
                    })
            );
            assert!(
                !dir.join("exit").exists(),
                "unverified live host was falsely ended"
            );
            let reply = sb.http(
                &service,
                "session.resume",
                json!({"id":id,"expect_rev":current["rev"]}),
            );
            assert_eq!(reply.status, 409, "{}", reply.body);
            assert!(reply.body.contains("stop failed"), "{}", reply.body);
        }
    }
}

#[cfg(feature = "test-seams")]
#[test]
fn unresponsive_launch_releases_task_lock_and_reconciles_pending_cleanup() {
    let mut sb = sandbox();
    sb.set_env("PACER_TEST_SESSION_HOST_STALL", "1");
    let mut service = sb.serve();
    struct Release(PathBuf);
    impl Drop for Release {
        fn drop(&mut self) {
            if let Ok(tasks) = fs::read_dir(self.0.join("runs")) {
                for task in tasks.flatten() {
                    if let Ok(runs) = fs::read_dir(task.path()) {
                        for run in runs.flatten() {
                            let _ = fs::write(run.path().join("test.host.release"), "1");
                            if let Ok(token) =
                                fs::read_to_string(run.path().join("host.stop.token"))
                            {
                                let _ = pacer_foundation::fsutil::write_private(
                                    &run.path().join("host.stop.request"),
                                    &serde_json::to_vec(&(token, 0_u64)).unwrap(),
                                );
                            }
                        }
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(300));
        }
    }
    let _release = Release(sb.pacer_home());
    let leases_before = pacer_admission::lease_count(&sb.pacer_home()).unwrap();
    let started = std::time::Instant::now();
    let created = create(&sb, &service, "unresponsive host");
    assert!(started.elapsed() < Duration::from_secs(16));
    assert_eq!(created["state"], "failed");
    assert_eq!(
        pacer_admission::lease_count(&sb.pacer_home()).unwrap(),
        leases_before,
        "failed launch retained its lease"
    );
    let id = created["task_id"].as_str().unwrap();
    let current = task(&sb, id);
    let dir = PathBuf::from(current["run"]["dir"].as_str().unwrap());
    assert!(dir.join("cleanup-pending.json").exists());
    assert!(dir.join("host.stop.request").exists());
    assert!(!dir.join("exit").exists());
    assert_eq!(current["conversation"]["cleanupPending"], true);
    // The same-task lock is available, although the previous host remains live.
    let before = std::time::Instant::now();
    let reply = sb.http(
        &service,
        "session.resume",
        json!({"id":id,"expect_rev":current["rev"]}),
    );
    assert_eq!(reply.status, 409);
    assert!(before.elapsed() < Duration::from_secs(3));
    // Lose the foreground owner. Recovery must retry the persisted request.
    assert!(service.kill_hard(Duration::from_secs(5)).is_some());
    drop(service);
    fs::remove_file(dir.join("host.stop.request")).unwrap();
    let _service = sb.serve();
    assert!(sb.wait_until(Duration::from_secs(5), || {
        dir.join("host.stop.request").exists()
    }));
    fs::write(dir.join("test.host.release"), "1").unwrap();
    assert!(sb.wait_until(Duration::from_secs(5), || {
        !dir.join("cleanup-pending.json").exists()
    }));
    assert!(sb.wait_until(
        Duration::from_secs(5),
        || task(&sb, id)["conversation"]["cleanupPending"] == false
    ));
}

#[cfg(feature = "test-seams")]
#[test]
fn ungated_session_entry_falls_back_to_owned_pipe_on_pty_failure() {
    let mut sb = sandbox();
    sb.set_env("PACER_TEST_SESSION_PTY_FAIL", "1");
    let dir = sb.pacer_home().join("fallback");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("session.json"), json!({"argv":["/bin/sh","-c","echo pipe-ran; exit 23"],"cwd":sb.repo(),"pacerHome":sb.pacer_home()}).to_string()).unwrap();
    let output = sb.cli(&["_session", dir.to_str().unwrap()]);
    assert_eq!(output.code, 23, "{}", output.stderr);
    assert_eq!(fs::read_to_string(dir.join("exit")).unwrap(), "23");
    assert!(
        fs::read_to_string(dir.join("stdout"))
            .unwrap()
            .contains("pipe-ran")
    );
    assert!(dir.join("child.identity").exists());
    assert!(dir.join("host.stop.token").exists());
    assert_eq!(
        fs::read_to_string(dir.join("session.host")).unwrap(),
        "none"
    );
}

#[cfg(feature = "test-seams")]
#[test]
fn pending_cleanup_settles_after_host_dies_without_receipt() {
    let mut sb = sandbox();
    sb.set_env("PACER_TEST_SESSION_HOST_STALL", "1");
    let mut service = sb.serve();
    let created = create(&sb, &service, "no receipt host death");
    let id = created["task_id"].as_str().unwrap();
    let current = task(&sb, id);
    let dir = PathBuf::from(current["run"]["dir"].as_str().unwrap());
    let _guard = HostGuard(dir.clone());
    assert!(dir.join("cleanup-pending.json").exists());
    assert!(!dir.join("child").exists());
    assert!(service.kill_hard(Duration::from_secs(5)).is_some());
    drop(service);
    let pid = fs::read_to_string(dir.join("pid"))
        .unwrap()
        .parse::<i32>()
        .unwrap();
    // This sandbox started the stalled host; it has not spawned a child.
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(pid),
        nix::sys::signal::Signal::SIGKILL,
    )
    .unwrap();
    assert!(!dir.join("exit").exists());
    struct Sentinel(std::process::Child);
    impl Drop for Sentinel {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    use std::os::unix::process::CommandExt;
    let mut child = Sentinel(
        std::process::Command::new("/bin/sleep")
            .arg("60")
            .process_group(0)
            .spawn()
            .unwrap(),
    );
    // A surviving member pins the saved child group after the leader dies.
    let mut descendant = Sentinel(
        std::process::Command::new("/bin/sleep")
            .arg("60")
            .process_group(child.0.id() as i32)
            .spawn()
            .unwrap(),
    );
    fs::write(dir.join("child"), child.0.id().to_string()).unwrap();
    let evidence = std::process::Command::new("/bin/ps")
        .args(["-p", &child.0.id().to_string(), "-o", "ppid=,pgid=,lstart="])
        .env("LC_ALL", "C")
        .output()
        .unwrap();
    assert!(evidence.status.success());
    fs::write(dir.join("child.identity"), evidence.stdout).unwrap();
    let service = sb.serve();
    std::thread::sleep(Duration::from_secs(3));
    assert!(dir.join("cleanup-pending.json").exists());
    assert!(!dir.join("exit").exists());
    let current = task(&sb, id);
    let reply = sb.http(
        &service,
        "session.resume",
        json!({"id":id,"expect_rev":current["rev"]}),
    );
    assert_eq!(reply.status, 409, "{}", reply.body);
    assert!(reply.body.contains("cleanup is pending"), "{}", reply.body);
    assert!(child.0.try_wait().unwrap().is_none());
    child.0.kill().unwrap();
    child.0.wait().unwrap();
    std::thread::sleep(Duration::from_secs(3));
    assert!(dir.join("cleanup-pending.json").exists());
    assert!(!dir.join("exit").exists());
    let current = task(&sb, id);
    let reply = sb.http(
        &service,
        "session.resume",
        json!({"id":id,"expect_rev":current["rev"]}),
    );
    assert_eq!(reply.status, 409, "{}", reply.body);
    assert!(reply.body.contains("cleanup is pending"), "{}", reply.body);
    assert!(descendant.0.try_wait().unwrap().is_none());
    descendant.0.kill().unwrap();
    descendant.0.wait().unwrap();
    assert!(sb.wait_until(Duration::from_secs(8), || {
        !dir.join("cleanup-pending.json").exists()
    }));
    assert!(sb.wait_until(
        Duration::from_secs(5),
        || task(&sb, id)["conversation"]["cleanupPending"] == false
    ));
    assert_eq!(task(&sb, id)["state"], "failed");
    assert_eq!(fs::read_to_string(dir.join("exit")).unwrap(), "127");
}

#[test]
fn session_prepare_fails_as_the_plugin_call_does_while_pacer_agent_session_is_off() {
    // `agentSessionCapabilities` is a call to the bundled agent-session plugin (`session/capabilities.ts`).
    let sb = sandbox();
    let service = sb.serve();
    let on = result(&sb, &service, "session.prepare", json!({"repo": sb.repo()}));
    let claude = on["executors"]
        .as_array()
        .and_then(|all| all.iter().find(|e| e["id"] == "claude-code"))
        .unwrap_or_else(|| panic!("no claude-code executor: {on}"));
    assert_eq!(claude["available"], true, "{on}");
    let capabilities = claude["capabilities"].clone();
    assert_eq!(
        capabilities,
        json!({"interactive": true, "resume": true, "launchImages": false, "liveImages": false, "files": true}),
        "{on}"
    );
    drop(service);
    let path = sb.pacer_home().join("strategy.yaml");
    let strategy = fs::read_to_string(&path).unwrap();
    // An excluded executor whose CLI works is listed with its reason while the plugin is on.
    let excluded = strategy.replace("claude-code: {}", "claude-code: {enabled: false}");
    assert_ne!(excluded, strategy);
    fs::write(&path, &excluded).unwrap();
    let service = sb.serve();
    let listed = result(&sb, &service, "session.prepare", json!({"repo": sb.repo()}));
    let claude = listed["executors"]
        .as_array()
        .and_then(|all| all.iter().find(|e| e["id"] == "claude-code"))
        .unwrap_or_else(|| panic!("no claude-code executor: {listed}"));
    assert_eq!(claude["available"], false, "{listed}");
    // The plugin answers for the CLI, so the exclusion does not change what it can do.
    assert_eq!(claude["capabilities"], capabilities, "{listed}");
    assert!(
        claude["reason"].as_str().unwrap().contains("disabled"),
        "{listed}"
    );
    drop(service);
    // With the plugin off both fail: TypeScript asks it for every usable CLI before it applies the exclusion.
    for strategy in [&strategy, &excluded] {
        fs::write(
            &path,
            format!("{strategy}plugins:\n  disabled: [pacer-agent-session]\n"),
        )
        .unwrap();
        let service = sb.serve();
        let reply = sb.http(&service, "session.prepare", json!({"repo": sb.repo()}));
        assert_ne!(reply.status, 200, "{}", reply.body);
        let body = reply.json();
        assert_eq!(body["error"]["code"], "plugin_unavailable", "{body}");
        assert_eq!(
            body["error"]["message"], "plugin pacer-agent-session is disabled",
            "{body}"
        );
    }
}

/// `pacer-agent-session` off: a new conversation and an attachment for a live one are refused, and
/// the agent is not launched.
#[test]
fn no_conversation_is_launched_while_pacer_agent_session_is_off() {
    let sb = sandbox();
    let service = sb.serve();
    let created = create(&sb, &service, "attachment delivery");
    let id = created["task_id"].as_str().unwrap().to_owned();
    let current = task(&sb, &id);
    let _guard = HostGuard(PathBuf::from(current["run"]["dir"].as_str().unwrap()));
    let (status, file) = upload(
        &service,
        current["sessionDraftId"].as_str().unwrap(),
        b"evidence",
    );
    assert_eq!(status, 201, "{file}");
    let runs = sb.pacer_home().join("runs");
    let count = || fs::read_dir(&runs).map_or(0, Iterator::count);
    let before = count();
    assert!(before > 0, "the first conversation has a run");
    let _ = result(
        &sb,
        &service,
        "plugin.disable",
        json!({"id": "pacer-agent-session"}),
    );
    let draft = result(&sb, &service, "session.draft.create", json!({}));
    for (op, params) in [
        (
            "session.attachment.prepare",
            json!({"id": id, "attachmentId": file["id"]}),
        ),
        (
            "session.create",
            json!({"request_id":"conversation-two","draftId":draft["id"],"request":"second request","repo":sb.repo(),"executor":"claude-code","workspace":{"mode":"current","path":sb.repo()},"attachments":[]}),
        ),
    ] {
        let reply = sb.http(&service, op, params);
        assert_eq!(reply.status, 503, "{op}: {}", reply.body);
        let error = reply.json()["error"].clone();
        assert_eq!(error["code"], "plugin_unavailable", "{op}: {error}");
        assert_eq!(
            error["message"], "plugin pacer-agent-session is disabled",
            "{op}: {error}"
        );
    }
    assert_eq!(count(), before, "a run directory was created");
}
