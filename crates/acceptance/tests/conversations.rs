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
        for _ in 0..100 {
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
    assert!(sb.wait_until(Duration::from_secs(10), || dir2.join("stub.argv").exists()));
    let argv = fs::read_to_string(dir2.join("stub.argv")).unwrap();
    assert!(argv.contains("--resume"));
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
    let current = task(&sb, id);
    let stopped = result(
        &sb,
        &service,
        "session.end",
        json!({"id":id,"expect_rev":current["rev"]}),
    );
    assert_eq!(stopped["state"], "stopped");
    assert_eq!(stopped["conversation"]["endReason"], "user");
    assert!(sb.wait_until(Duration::from_secs(10), || dir.join("exit").exists()));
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
    let service = sb.serve();
    let created = create(&sb, &service, "reconcile");
    let id = created["task_id"].as_str().unwrap();
    let record = task(&sb, id);
    let dir = PathBuf::from(record["run"]["dir"].as_str().unwrap());
    let _guard = HostGuard(dir.clone());
    assert!(sb.wait_until(Duration::from_secs(10), || dir.join("stub.argv").exists()));
    let pid = fs::read(dir.join("pid")).unwrap();
    fs::remove_file(dir.join("pid")).unwrap();
    std::thread::sleep(Duration::from_secs(5));
    assert_eq!(task(&sb, id)["state"], "running");
    let ps = sb.home().parent().unwrap().join("stubs/ps");
    fs::write(&ps, "#!/bin/sh\nexit 1\n").unwrap();
    fs::set_permissions(&ps, fs::Permissions::from_mode(0o755)).unwrap();
    std::thread::sleep(Duration::from_secs(5));
    assert_eq!(task(&sb, id)["state"], "running");
    fs::remove_file(ps).unwrap();
    fs::write(dir.join("pid"), pid).unwrap();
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
