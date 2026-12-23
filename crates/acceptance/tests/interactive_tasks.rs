#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! M3 A6c1 scenarios, with the core off: `task.delegate` with `interactive: true` runs a real
//! terminal session through the runner. The stub agents only record how they were started and
//! what was typed into them; the test plays their hooks by writing `session-status.json`, except
//! where it runs the real `_session-hook` and `pacer report`. Homes are temporary, the login shell
//! is never read, and no terminal multiplexer is used.
use pacer_acceptance::{Opts, Sandbox, Service};
use pacer_lifecycle::AdmissionState;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::Duration,
};

const STRATEGY: &str = "planner: cursor\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\n  cursor: {kind: cursor, usage: unmetered, usage_source: unmetered}\nrunners:\n  claude-code: {}\n  codex: {}\nrouting:\n  - default: [claude-code]\n";
const WAIT: Duration = Duration::from_secs(60);

fn sandbox_with(strategy: &str) -> Sandbox {
    let mut opts = Opts::core_off();
    opts.strategy_yaml = Some(strategy.into());
    let mut sb = Sandbox::new(opts);
    fs::write(sb.pacer_home().join(".test-launch-real"), "").unwrap();
    fs::write(
        sb.home().join(".claude.json"),
        r#"{"keep":"me","oauthAccount":{}}"#,
    )
    .unwrap();
    fs::create_dir_all(sb.home().join(".codex")).unwrap();
    fs::write(sb.home().join(".codex/auth.json"), r#"{"tokens":{}}"#).unwrap();
    // A short directory for the session sockets.
    let tmp = sb.home().parent().unwrap().join("t");
    fs::create_dir_all(&tmp).unwrap();
    sb.set_env("TMPDIR", &tmp.display().to_string());
    sb.set_env("PACER_LOGIN_ENV", "off");
    sb.set_env("PACER_AUTH_TOKEN", "service-bearer-secret");
    for name in [
        "osascript",
        "notify-send",
        "open",
        "opencode",
        "grok",
        "cursor-agent",
    ] {
        sb.stub_script(name, "#!/bin/sh\nexit 97\n");
    }
    // Records its launch and its terminal input, and ends with the code in `go`.
    let agent = |head: &str| {
        format!(
            r#"#!/bin/sh
case "$1" in
{head}
esac
/usr/bin/env > "$PACER_RUN_DIR/stub.env"
/bin/pwd -P > "$PACER_RUN_DIR/stub.cwd"
printf '%s\n' "$@" > "$PACER_RUN_DIR/stub.argv"
printf 'interactive-agent-output\n'
(while [ ! -f "$PACER_RUN_DIR/go" ]; do /bin/sleep 0.05; done; kill -USR1 $$) &
trap 'exit "$(/bin/cat "$PACER_RUN_DIR/go")"' USR1
trap 'exit 143' TERM HUP
: > "$PACER_RUN_DIR/stub.ready"
while :; do IFS= read -r line && printf '%s\n' "$line" >> "$PACER_RUN_DIR/typed.log"; done
"#
        )
    };
    sb.stub_script(
        "claude",
        &agent(" --version) echo 'Claude Code 2.0.0'; exit 0 ;;\n --help) echo '--session-id --resume --add-dir --model --settings'; exit 0 ;;"),
    );
    sb.stub_script(
        "codex",
        &agent(" --version) echo 'codex-cli 1.0.0'; exit 0 ;;\n --help) echo '--config --cd --sandbox --add-dir --model --image --dangerously-bypass-hook-trust --no-daemon'; exit 0 ;;\n resume) [ \"$2\" = --help ] && { echo '--cd --sandbox --add-dir --model --no-daemon'; exit 0; } ;;"),
    );
    sb
}

fn sandbox() -> Sandbox {
    sandbox_with(STRATEGY)
}

fn call(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let reply = sb.http(service, op, params).json();
    assert!(
        reply.get("error").is_none_or(Value::is_null),
        "{op}: {reply}"
    );
    reply["result"].clone()
}

fn error(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    sb.http(service, op, params).json()["error"].clone()
}

/// The same call as the person at the app makes it (`X-Pacer-Session`).
fn as_person(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let token = "ab".repeat(32);
    fs::create_dir_all(sb.pacer_home().join("app")).unwrap();
    let hash = format!("{:x}", Sha256::digest(token.as_bytes()));
    let sessions = json!([{"hash": hash, "expiresAt": 4102444800.0}]);
    fs::write(
        sb.pacer_home().join("app/sessions.json"),
        sessions.to_string(),
    )
    .unwrap();
    let reply = sb.http_request(
        service,
        "POST",
        &format!("/v3/ops/{op}"),
        &[
            ("content-type", "application/json"),
            ("x-pacer-session", &token),
        ],
        Some(params.to_string().as_bytes()),
    );
    reply.json()["result"].clone()
}

/// `pacer report` as the agent runs it, with the environment it was launched with.
fn report(sb: &Sandbox, seat: &Seat, id: &str, outcome: &str, summary: &str) {
    let (dir, token) = (
        seat.0.display().to_string(),
        seat.env("PACER_REPORT_TOKEN").unwrap(),
    );
    let out = sb.cli_with_env(
        &[
            ("PACER_RUN_DIR", &dir),
            ("PACER_REPORT_TOKEN", &token),
            ("PACER_ROLE", "executor"),
        ],
        &[
            "report",
            "--task",
            id,
            "--outcome",
            outcome,
            "--summary",
            summary,
        ],
    );
    assert_eq!(out.code, 0, "{}{}", out.stdout, out.stderr);
}

fn task(sb: &Sandbox, id: &str) -> Value {
    AdmissionState::open(sb.pacer_home())
        .unwrap()
        .read(id)
        .unwrap()
        .unwrap_or(Value::Null)
}

fn wait_for(sb: &Sandbox, id: &str, what: &str, done: impl Fn(&Value) -> bool) -> Value {
    assert!(
        sb.wait_until(WAIT, || done(&task(sb, id))),
        "task never {what}: {:#}",
        task(sb, id)
    );
    task(sb, id)
}

fn delegate(sb: &Sandbox, service: &Service, extra: Value) -> String {
    let mut params = json!({"goal": "sit with me", "repo": sb.repo(), "interactive": true});
    for (key, value) in extra.as_object().into_iter().flatten() {
        params[key] = value.clone();
    }
    let made = call(sb, service, "task.delegate", params);
    made["task_id"].as_str().unwrap().to_owned()
}

/// The run directory once the stub agent sits at its prompt. Its host is stopped on drop.
struct Seat(PathBuf);

fn seat(sb: &Sandbox, id: &str, attempt: u64) -> Seat {
    let dir = sb
        .pacer_home()
        .join("runs")
        .join(id)
        .join(attempt.to_string());
    assert!(
        sb.wait_until(WAIT, || dir.join("stub.ready").exists()),
        "no agent in {}: {:#}",
        dir.display(),
        task(sb, id)
    );
    Seat(dir)
}

impl Seat {
    fn text(&self, name: &str) -> String {
        fs::read_to_string(self.0.join(name)).unwrap_or_default()
    }
    fn finish(&self, code: i32) {
        let tmp = self.0.join("go.tmp");
        fs::write(&tmp, code.to_string()).unwrap();
        fs::rename(tmp, self.0.join("go")).unwrap();
    }
    fn says(&self, status: &str) {
        let at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let body = json!({"status": status, "summary": "which one?", "at": at}).to_string();
        fs::write(self.0.join("session-status.json"), body).unwrap();
    }
    fn env(&self, name: &str) -> Option<String> {
        self.text("stub.env")
            .lines()
            .find_map(|l| l.strip_prefix(&format!("{name}=")).map(str::to_owned))
    }
    fn host_pid(&self) -> Option<i32> {
        self.text("pid").trim().parse().ok()
    }
    fn host_alive(&self) -> bool {
        self.host_pid().is_some_and(|pid| {
            std::process::Command::new("/bin/ps")
                .args(["-ww", "-p", &pid.to_string(), "-o", "command="])
                .output()
                .is_ok_and(|o| {
                    String::from_utf8_lossy(&o.stdout)
                        .contains(&format!("_session {}", self.0.display()))
                })
        })
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        use nix::{
            sys::signal::{Signal, kill},
            unistd::Pid,
        };
        if self.host_alive()
            && let Some(pid) = self.host_pid()
        {
            let _ = kill(Pid::from_raw(pid), Signal::SIGTERM);
        }
    }
}

/// Unfinished work in the task's worktree: a settled task without any gives its checkout back.
fn keep_worktree(sb: &Sandbox, id: &str) {
    let worktree = PathBuf::from(task(sb, id)["worktree"].as_str().unwrap());
    fs::write(worktree.join("notes.txt"), "wip").unwrap();
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn i1_a_delegate_opens_a_terminal_and_the_agents_exit_ends_it_like_any_task() {
    let sb = sandbox();
    let service = sb.serve_ready();
    let id = delegate(&sb, &service, json!({"acceptance": "test -f made.txt"}));
    let made = task(&sb, &id);
    assert_eq!(made["interactive"], true);
    assert_eq!(made["interactionMode"], "conversation");
    let seat = seat(&sb, &id, 1);
    let running = task(&sb, &id);
    assert_eq!(running["state"], "running");
    assert_eq!(running["run"]["session"], "interactive");
    let worktree = running["worktree"].as_str().unwrap();
    assert!(worktree.starts_with(sb.pacer_home().to_str().unwrap()));
    assert_eq!(
        seat.text("stub.cwd").trim(),
        fs::canonicalize(worktree).unwrap().display().to_string()
    );
    // The request itself, no executor contract; the agent's own permission prompts stay on.
    let argv = seat.text("stub.argv");
    assert!(argv.ends_with("--\nsit with me\n"), "{argv}");
    assert!(!argv.contains("dangerously"), "{argv}");
    let session = running["conversation"]["agentSessionId"].as_str().unwrap();
    assert!(
        argv.contains(&format!("--session-id\n{session}\n")),
        "{argv}"
    );
    // An executor's environment: its task and report token, and nothing of the service's.
    assert_eq!(seat.env("PACER_ROLE").as_deref(), Some("executor"));
    assert_eq!(seat.env("PACER_TASK_ID").as_deref(), Some(id.as_str()));
    assert_eq!(
        seat.env("PACER_RUN_DIR"),
        Some(seat.0.display().to_string())
    );
    let token = seat.env("PACER_REPORT_TOKEN").unwrap();
    let env = seat.text("stub.env");
    for name in [
        "PACER_AUTH_TOKEN",
        "PACER_ADMISSION",
        "PACER_HOST_",
        "PACER_WORK_GRANT",
        "PACER_RUN_GRANT",
        "PACER_ENFORCEMENT",
        "PACER_COMPLETION_NONCE",
    ] {
        assert!(!env.contains(&format!("\n{name}")), "{name}: {env}");
    }
    // The token is nowhere but in the private launch record.
    for file in ["session.json", "environment.json", "stdout", "session.log"] {
        let bytes = fs::read(seat.0.join(file)).unwrap_or_default();
        assert!(!String::from_utf8_lossy(&bytes).contains(&token), "{file}");
    }
    assert!(!argv.contains(&token));
    assert_eq!(mode(&seat.0), 0o700);
    assert_eq!(mode(&seat.0.join("interactive.json")), 0o600);
    // Claude's trust dialog is answered for the task's own worktree only, and the rest is kept.
    let config: Value =
        serde_json::from_slice(&fs::read(sb.home().join(".claude.json")).unwrap()).unwrap();
    assert_eq!(config["keep"], "me");
    let real = fs::canonicalize(worktree).unwrap();
    assert_eq!(
        config["projects"][real.to_str().unwrap()]["hasTrustDialogAccepted"],
        true
    );
    let repo = fs::canonicalize(sb.repo()).unwrap();
    assert!(config["projects"][repo.to_str().unwrap()]["hasTrustDialogAccepted"].is_null());
    // The hooks' reports drive its activity.
    seat.says("needs-input");
    let waits = wait_for(&sb, &id, "waited for input", |t| {
        t["conversation"]["activity"] == "waiting" && t["progress"]["phase"] == "needs-input"
    });
    let key = waits["run"]["waitKey"].as_str().unwrap().to_owned();
    let outbox = |needle: &str| {
        fs::read_dir(sb.pacer_home().join("state"))
            .unwrap()
            .chain(fs::read_dir(sb.pacer_home()).unwrap())
            .flatten()
            .filter(|e| e.path().is_file())
            .any(|e| fs::read(e.path()).is_ok_and(|b| String::from_utf8_lossy(&b).contains(needle)))
    };
    assert!(sb.wait_until(WAIT, || outbox(&key)), "no alert {key}");
    seat.says("running");
    wait_for(&sb, &id, "worked again", |t| {
        t["conversation"]["activity"] == "working" && t["run"]["waitKey"].is_null()
    });
    // `pacer report done` in its environment is accepted and does not end a conversation.
    report(&sb, &seat, &id, "done", "all built");
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(task(&sb, &id)["state"], "running");
    assert!(seat.host_alive());
    fs::write(Path::new(worktree).join("made.txt"), "x").unwrap();
    seat.finish(0);
    let done = wait_for(&sb, &id, "finished", |t| t["state"] != "running");
    assert_eq!(done["state"], "done", "{done:#}");
    assert_eq!(done["conversation"]["activity"], "ended");
    assert_eq!(done["conversation"]["endReason"], "agent_exit");
    assert_eq!(done["result"]["acceptance"]["passed"], true);
    assert!(
        done["result"]["report"]
            .as_str()
            .unwrap()
            .contains("all built")
    );
    assert!(
        done["result"]["files"]
            .as_str()
            .unwrap()
            .contains("made.txt")
    );
    assert_eq!(done["attempts"].as_array().unwrap().len(), 1);
    assert!(done.get("run").is_none());
    assert!(!seat.host_alive());
}

#[test]
fn i2_a_message_and_an_answer_are_typed_and_a_stop_ends_the_agent() {
    let sb = sandbox();
    let service = sb.serve_ready();
    let id = delegate(&sb, &service, json!({}));
    let seat = seat(&sb, &id, 1);
    seat.says("running");
    let to = format!("task:{id}");
    let sent = call(
        &sb,
        &service,
        "msg.send",
        json!({"to": to, "body": "look at the tests"}),
    );
    assert_eq!(sent["delivery"], "live", "{sent}");
    std::thread::sleep(Duration::from_secs(4));
    assert!(seat.text("typed.log").is_empty());
    seat.says("turn-ended");
    assert!(
        sb.wait_until(WAIT, || seat
            .text("typed.log")
            .contains("look at the tests")),
        "{}",
        seat.text("typed.log")
    );
    // The agent asks; the answer goes into its own terminal, once.
    seat.says("running");
    let ask = |text: &str| {
        let env = [("PACER_ROLE", "executor"), ("PACER_TASK_ID", id.as_str())];
        let out = sb.cli_with_env(&env, &["ask", text]);
        assert_eq!(out.code, 0, "{}{}", out.stdout, out.stderr);
    };
    ask("left or right?");
    let asked = wait_for(&sb, &id, "asked", |t| t["question"].is_object());
    let stale = json!({"id": id, "text": "no", "expect_rev": asked["rev"].as_i64().unwrap() - 1});
    assert_eq!(
        error(&sb, &service, "task.answer", stale)["code"],
        "conflict"
    );
    call(
        &sb,
        &service,
        "task.answer",
        json!({"id": id, "text": "left, please"}),
    );
    assert!(sb.wait_until(WAIT, || seat.text("typed.log").contains("left, please")));
    assert_eq!(task(&sb, &id)["question"]["answer"], "left, please");
    let again = error(
        &sb,
        &service,
        "task.answer",
        json!({"id": id, "text": "right"}),
    );
    assert_eq!(again["code"], "conflict", "{again}");
    assert!(!seat.text("typed.log").contains("right\n"));
    assert_eq!(task(&sb, &id)["attempts"], json!([]));
    keep_worktree(&sb, &id);
    call(&sb, &service, "task.stop", json!({"id": id}));
    let stopped = wait_for(&sb, &id, "stopped", |t| t["state"] == "stopped");
    assert_eq!(stopped["conversation"]["endReason"], "user");
    assert_eq!(stopped["conversation"]["activity"], "ended");
    assert!(!seat.host_alive());
    let gone = error(
        &sb,
        &service,
        "task.answer",
        json!({"id": id, "text": "right"}),
    );
    assert_eq!(gone["code"], "conflict", "{gone}");
    // A retry is a terminal again, in the same worktree and with a session of its own.
    let retried = call(&sb, &service, "task.retry", json!({"id": id}));
    let next = retried["retry"]["task_id"].as_str().unwrap().to_owned();
    let second = self::seat(&sb, &next, 1);
    let record = task(&sb, &next);
    assert_eq!(record["interactive"], true);
    assert_eq!(record["worktree"], stopped["worktree"]);
    assert_ne!(
        record["conversation"]["agentSessionId"],
        stopped["conversation"]["agentSessionId"]
    );
    second.finish(0);
    wait_for(&sb, &next, "finished", |t| t["state"] == "done");
}

#[test]
fn i3_an_agent_that_leaves_with_an_open_question_waits_and_the_answer_reaches_the_next_one() {
    let sb = sandbox();
    let service = sb.serve_ready();
    let id = delegate(&sb, &service, json!({}));
    let first = seat(&sb, &id, 1);
    let env = [("PACER_ROLE", "executor"), ("PACER_TASK_ID", id.as_str())];
    let out = sb.cli_with_env(&env, &["ask", "which database?"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    first.finish(0);
    let waits = wait_for(&sb, &id, "waited", |t| t["state"] == "needs_input");
    assert_eq!(waits["question"]["text"], "which database?");
    let reply = call(
        &sb,
        &service,
        "task.answer",
        json!({"id": id, "text": "sqlite"}),
    );
    let next = reply["retry"]["task_id"].as_str().unwrap().to_owned();
    assert_ne!(next, id);
    let second = seat(&sb, &next, 1);
    let argv = second.text("stub.argv");
    assert!(argv.contains("Q: which database?\nA: sqlite"), "{argv}");
    second.finish(0);
    wait_for(&sb, &next, "finished", |t| t["state"] == "done");
}

#[test]
fn i4_the_agent_survives_a_service_restart_and_its_end_is_settled_once() {
    let sb = sandbox();
    let mut service = sb.serve_ready();
    let id = delegate(&sb, &service, json!({}));
    let seat = seat(&sb, &id, 1);
    seat.says("running");
    let pid = seat.host_pid();
    assert!(service.kill_hard(Duration::from_secs(5)).is_some());
    drop(service);
    assert!(seat.host_alive());
    let mut service = sb.serve_ready();
    seat.says("turn-ended");
    wait_for(&sb, &id, "idled", |t| {
        t["conversation"]["activity"] == "idle"
    });
    assert_eq!(seat.host_pid(), pid);
    let sent = call(
        &sb,
        &service,
        "msg.send",
        json!({"to": format!("task:{id}"), "body": "still there?"}),
    );
    assert_eq!(sent["delivery"], "live", "{sent}");
    assert!(sb.wait_until(WAIT, || seat.text("typed.log").contains("still there?")));
    // It ends while no service runs: the next one settles it from the receipt.
    assert!(service.kill_hard(Duration::from_secs(5)).is_some());
    drop(service);
    fs::write(seat.0.join("transcript-report.md"), "wrapped up").unwrap();
    seat.finish(0);
    assert!(sb.wait_until(WAIT, || seat.0.join("exit").exists()));
    let _service = sb.serve_ready();
    let done = wait_for(&sb, &id, "settled", |t| t["state"] != "running");
    assert_eq!(done["state"], "done", "{done:#}");
    assert_eq!(done["attempts"].as_array().unwrap().len(), 1);
    assert!(
        done["result"]["report"]
            .as_str()
            .unwrap()
            .ends_with("wrapped up")
    );
}

#[test]
fn i5_a_host_that_is_killed_is_lost_and_never_started_again_beside_its_agent() {
    use nix::{
        sys::signal::{Signal, kill},
        unistd::Pid,
    };
    let sb = sandbox();
    let _service = sb.serve_ready();
    let id = delegate(&sb, &_service, json!({}));
    let seat = seat(&sb, &id, 1);
    kill(Pid::from_raw(seat.host_pid().unwrap()), Signal::SIGKILL).unwrap();
    let failed = wait_for(&sb, &id, "settled", |t| t["state"] != "running");
    assert_eq!(failed["state"], "failed", "{failed:#}");
    assert_eq!(failed["conversation"]["endReason"], "failure");
    assert_eq!(failed["attempts"][0]["exitCode"], 137);
    let child: i32 = seat.text("child").trim().parse().unwrap();
    assert!(
        kill(Pid::from_raw(child), None).is_err(),
        "agent {child} lives"
    );
}

#[test]
fn i6_a_session_ends_and_resumes_through_the_runner() {
    let sb = sandbox();
    let service = sb.serve_ready();
    let id = delegate(&sb, &service, json!({"executor": "claude-code"}));
    let first = seat(&sb, &id, 1);
    let running = wait_for(&sb, &id, "worked", |t| {
        t["conversation"]["activity"] == "working"
    });
    let session = running["conversation"]["agentSessionId"].clone();
    keep_worktree(&sb, &id);
    // The revision moves with every look at the run: end it at the one just read.
    assert!(sb.wait_until(WAIT, || {
        let rev = task(&sb, &id)["rev"].clone();
        let reply = sb.http(
            &service,
            "session.end",
            json!({"id": id, "expect_rev": rev}),
        );
        reply.json().get("error").is_none_or(Value::is_null)
    }));
    let ended = wait_for(&sb, &id, "ended", |t| t["state"] == "stopped");
    assert_eq!(ended["conversation"]["endReason"], "user");
    assert!(!first.host_alive());
    let resumed = call(
        &sb,
        &service,
        "session.resume",
        json!({"id": id, "expect_rev": ended["rev"]}),
    );
    assert_eq!(resumed["state"], "queued");
    let second = seat(&sb, &id, 2);
    let argv = second.text("stub.argv");
    let resume = format!("--resume\n{}\n", session.as_str().unwrap());
    assert!(argv.ends_with(&resume), "{argv}");
    assert_eq!(task(&sb, &id)["conversation"]["agentSessionId"], session);
    second.finish(0);
    let done = wait_for(&sb, &id, "finished", |t| t["state"] == "done");
    assert_eq!(done["attempts"].as_array().unwrap().len(), 2);
}

#[test]
fn i7_strict_work_never_gets_a_terminal() {
    // A dispatch setting makes every delegate managed work with strict enforcement.
    let sb = sandbox_with(&format!("{STRATEGY}dispatch: {{reservePct: 5}}\n"));
    let service = sb.serve_ready();
    let id = delegate(&sb, &service, json!({}));
    let waits = wait_for(&sb, &id, "waited", |t| t["queue"]["detail"].is_string());
    assert_eq!(waits["queue"]["reason"], "waiting_retry");
    // `strict_enforcement.rs` proves the same with a certified runner.
    let detail = waits["queue"]["detail"].as_str().unwrap();
    assert!(detail.contains("Native subagent control"), "{detail}");
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(task(&sb, &id)["state"], "queued");
    assert!(!sb.pacer_home().join("runs").join(&id).exists());
}

#[test]
fn i8_a_closed_policy_refuses_the_delegate_and_an_executor_cannot_make_one() {
    let sb = sandbox();
    let service = sb.serve_ready();
    let grant = "plugins:\n  policy:\n    mode: closed\n  installed:\n    acme-policy: {version: 1.0.0, policy: true, publisher: acme, sha256: \"0000000000000000000000000000000000000000000000000000000000000000\", capabilities: []}\n";
    fs::write(
        sb.pacer_home().join("strategy.yaml"),
        format!("{STRATEGY}{grant}"),
    )
    .unwrap();
    let params = json!({"goal": "sit with me", "repo": sb.repo(), "interactive": true});
    let refused = error(&sb, &service, "task.delegate", params);
    assert!(refused["code"].is_string(), "{refused}");
    fs::write(sb.pacer_home().join("strategy.yaml"), STRATEGY).unwrap();
    let repo = sb.repo().display().to_string();
    for env in [
        [
            ("PACER_ROLE", "executor"),
            ("PACER_TASK_ID", "t-20260101-000000-abcd"),
        ],
        [
            ("PACER_ROLE", "orchestrator"),
            ("PACER_RUN_GRANT", "prg_nothing"),
        ],
    ] {
        let out = sb.cli_with_env(
            &env,
            &["delegate", "--interactive", "--repo", &repo, "sit with me"],
        );
        assert_ne!(out.code, 0, "{env:?}: {}", out.stdout);
    }
    let mut state = AdmissionState::open(sb.pacer_home()).unwrap();
    let all = state
        .tasks
        .list(&pacer_store::TaskFilter::default())
        .unwrap();
    assert!(all.is_empty(), "{all:?}");
}

#[test]
fn i9_codex_runs_in_its_sandbox_and_names_its_own_session() {
    let sb = sandbox_with(&STRATEGY.replace("default: [claude-code]", "default: [codex]"));
    let service = sb.serve_ready();
    let id = delegate(&sb, &service, json!({}));
    let seat = seat(&sb, &id, 1);
    let argv = seat.text("stub.argv");
    assert!(argv.contains("\n--no-daemon\n-C\n"), "{argv}");
    assert!(argv.contains("\n-s\nworkspace-write\n"), "{argv}");
    assert!(
        argv.starts_with("--dangerously-bypass-hook-trust\n-c\nhooks."),
        "{argv}"
    );
    assert!(!argv.contains("bypass-approvals"), "{argv}");
    // The hook names codex's own session, which is what a later resume needs.
    let hook = seat.0.join("report-hook.sh");
    let mut child = std::process::Command::new("/bin/sh")
        .arg(&hook)
        .env_clear()
        .envs(
            seat.text("stub.env")
                .lines()
                .filter_map(|l| l.split_once('=')),
        )
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    let event = json!({"hook_event_name": "Stop", "session_id": "codex-native-1", "last_assistant_message": "hi"});
    child
        .stdin
        .take()
        .unwrap()
        .write_all(event.to_string().as_bytes())
        .unwrap();
    assert!(child.wait().unwrap().success());
    wait_for(&sb, &id, "named its session", |t| {
        t["conversation"]["agentSessionId"] == "codex-native-1"
            && t["conversation"]["activity"] == "idle"
    });
    seat.finish(0);
    let done = wait_for(&sb, &id, "finished", |t| t["state"] == "done");
    assert!(done["result"]["report"].as_str().unwrap().ends_with("hi"));
}

#[test]
fn i10_a_persons_terminal_keeps_the_outcome_its_agent_reported_when_they_stop_it() {
    let sb = sandbox();
    let service = sb.serve_ready();
    let params = json!({"goal": "sit with me", "repo": sb.repo(), "interactive": true});
    let made = as_person(&sb, &service, "task.delegate", params);
    let id = made["task_id"].as_str().unwrap().to_owned();
    let seat = seat(&sb, &id, 1);
    assert_eq!(task(&sb, &id)["origin"], "human");
    report(&sb, &seat, &id, "done", "the report is ready");
    call(&sb, &service, "task.stop", json!({"id": id}));
    let settled = wait_for(&sb, &id, "settled", |t| t["state"] != "running");
    assert_eq!(settled["state"], "done", "{settled:#}");
    assert_eq!(settled["conversation"]["endReason"], "user");
    let text = settled["result"]["report"].as_str().unwrap();
    assert!(text.ends_with("the report is ready"), "{text}");
}

#[test]
fn i11_a_cli_that_cannot_run_a_terminal_session_passes_the_task_to_the_next_runner() {
    let sb = sandbox_with(&STRATEGY.replace("[claude-code]", "[claude-code, codex]"));
    sb.stub_script(
        "claude",
        "#!/bin/sh\ncase \"$1\" in --version) echo 'Claude Code 1.0.0';; --help) echo 'account x@y.z --model';; *) exit 9;; esac\n",
    );
    let service = sb.serve_ready();
    let id = delegate(&sb, &service, json!({}));
    let seat = seat(&sb, &id, 2);
    let record = task(&sb, &id);
    let first = &record["attempts"][0];
    assert_eq!(first["executor"], "claude-code", "{record:#}");
    let reason = first["brokenReason"].as_str().unwrap();
    assert!(
        reason.contains("missing interactive CLI options"),
        "{reason}"
    );
    // A CLI's own output may name an account: it is never repeated.
    assert!(!record.to_string().contains("x@y.z"));
    assert_eq!(record["run"]["executor"], "codex");
    assert_eq!(record["attempts"].as_array().unwrap().len(), 1);
    seat.finish(0);
    wait_for(&sb, &id, "finished", |t| t["state"] == "done");
}

/// An endpoint account's key reaches the agent's environment and nothing that stays: no argument,
/// no file of the home but its own, and not the recording of a terminal that prints it.
#[test]
fn i13_an_endpoint_key_reaches_only_the_agent() {
    const KEY: &str = "sk-endpoint-0123456789SECRET";
    let strategy = "planner: codex\naccounts:\n  codex: {kind: codex}\n  ep:\n    kind: endpoint\n    usage: unmetered\n    connection:\n      api: openai-compatible\n      base_url: https://example.test/v1\n      key: file\n      models: [{id: m1, context: 1000, output: 100, tools: true}]\nrunners:\n  \"opencode#ep\": {model: pacer-ep/m1}\nrouting:\n  - default: [\"opencode#ep\"]\n";
    let mut sb = sandbox_with(strategy);
    sb.set_env("PACER_KEY_OTHER", "sk-another-accounts-key-000");
    let secrets = sb.pacer_home().join("secrets");
    fs::create_dir_all(&secrets).unwrap();
    fs::set_permissions(&secrets, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(secrets.join("ep.key"), KEY).unwrap();
    fs::set_permissions(secrets.join("ep.key"), fs::Permissions::from_mode(0o600)).unwrap();
    let proof = sb.scratch("proof").join("key");
    sb.stub_script(
        "opencode",
        &format!(
            r#"#!/bin/sh
case "$*" in
  --version) echo 2.2.0; exit 0 ;;
  "api --help") echo '--standalone'; exit 0 ;;
  --help) echo '--standalone --session --prompt'; exit 0 ;;
  "api --standalone session.create"*) echo '{{"data":{{"id":"ses_live1"}}}}'; exit 0 ;;
  *"--prompt"*) ;;
  *) echo '[]'; exit 0 ;;
esac
printf '%s|%s|%s\n' "$PACER_KEY_EP" "$PACER_KEY_OTHER" "$OPENCODE_CONFIG_CONTENT" > '{}'
printf '%s\n' "$@" > "$PACER_RUN_DIR/stub.argv"
echo "my key is $PACER_KEY_EP"
: > "$PACER_RUN_DIR/stub.ready"
while [ ! -f "$PACER_RUN_DIR/go" ]; do /bin/sleep 0.05; done
exit 0
"#,
            proof.display()
        ),
    );
    let service = sb.serve_ready();
    let id = delegate(&sb, &service, json!({}));
    let seat = seat(&sb, &id, 1);
    let got = fs::read_to_string(&proof).unwrap();
    assert!(got.starts_with(&format!("{KEY}||")), "{got}");
    assert!(
        got.contains("report-plugin") && got.contains("pacer-ep/m1"),
        "{got}"
    );
    assert!(seat.text("stub.argv").contains("--session\nses_live1\n"));
    seat.finish(0);
    wait_for(&sb, &id, "finished", |t| t["state"] == "done");
    assert!(seat.text("stdout").contains("my key is"));
    let found = std::process::Command::new("/usr/bin/grep")
        .args(["-rlaF", KEY])
        .arg(sb.pacer_home())
        .output()
        .unwrap();
    let files = String::from_utf8_lossy(&found.stdout).into_owned();
    assert_eq!(files.trim(), secrets.join("ep.key").display().to_string());
}

/// An agent that outlives its terminal: it ignores the hang-up. Killed on drop, by the test that
/// started it.
struct Survivor(i32);

impl Drop for Survivor {
    fn drop(&mut self) {
        let _ = nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(self.0),
            nix::sys::signal::Signal::SIGKILL,
        );
    }
}

impl Survivor {
    fn lives(&self) -> bool {
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(self.0), None).is_ok()
    }
}

fn survivor(sb: &Sandbox, service: &Service) -> (String, Seat, Survivor) {
    sb.stub_script(
        "claude",
        "#!/bin/sh\ncase \"$1\" in\n --version) echo 'Claude Code 2.0.0'; exit 0 ;;\n --help) echo '--session-id --resume --add-dir --model --settings'; exit 0 ;;\nesac\ntrap '' HUP\n: > \"$PACER_RUN_DIR/stub.ready\"\nn=0; while [ $n -lt 1200 ]; do /bin/sleep 0.2; n=$((n+1)); done\n",
    );
    let id = delegate(sb, service, json!({}));
    let seat = seat(sb, &id, 1);
    let agent = Survivor(seat.text("child").trim().parse().unwrap());
    let host = nix::unistd::Pid::from_raw(seat.host_pid().unwrap());
    nix::sys::signal::kill(host, nix::sys::signal::Signal::SIGKILL).unwrap();
    // It keeps its slot while its agent lives: nothing else may start beside it.
    std::thread::sleep(Duration::from_secs(6));
    assert!(agent.lives());
    assert_eq!(task(sb, &id)["state"], "running");
    (id, seat, agent)
}

#[test]
fn i14_a_stop_reaches_an_agent_whose_terminal_host_died() {
    let sb = sandbox();
    let service = sb.serve_ready();
    let (id, _seat, agent) = survivor(&sb, &service);
    call(&sb, &service, "task.stop", json!({"id": id}));
    let stopped = wait_for(&sb, &id, "stopped", |t| t["state"] == "stopped");
    assert_eq!(stopped["conversation"]["endReason"], "user");
    assert!(stopped["executorExitReceipt"]["unverified"].is_null());
    assert!(!agent.lives());
}

#[test]
fn i15_a_stop_of_an_agent_that_cannot_be_identified_ends_at_its_deadline_and_signals_nobody() {
    let sb = sandbox();
    let service = sb.serve_ready();
    let (id, seat, agent) = survivor(&sb, &service);
    fs::write(seat.0.join("child.identity"), "torn").unwrap();
    call(&sb, &service, "task.stop", json!({"id": id}));
    std::thread::sleep(Duration::from_secs(6));
    assert_eq!(task(&sb, &id)["state"], "running");
    assert!(
        agent.lives(),
        "a process known by its pid alone was signalled"
    );
    // Ten minutes later.
    pacer_store::TaskStore::open(sb.pacer_home())
        .unwrap()
        .update_current(&id, 1.0, |t| {
            let at = t["stopPending"]["requestedAt"].as_f64().unwrap();
            t["stopPending"]["requestedAt"] = json!(at - 601.0);
            Ok(())
        })
        .unwrap();
    let stopped = wait_for(&sb, &id, "given up on", |t| t["state"] == "stopped");
    assert_eq!(stopped["executorExitReceipt"]["unverified"], true);
    assert!(agent.lives());
    // It may still work in the checkout: nothing continues there before it is gone.
    for (op, params) in [
        ("task.retry", json!({"id": id})),
        (
            "session.resume",
            json!({"id": id, "expect_rev": stopped["rev"]}),
        ),
    ] {
        let refused = error(&sb, &service, op, params);
        assert_eq!(refused["code"], "conflict", "{op}: {refused}");
        let message = refused["message"].as_str().unwrap();
        assert!(message.contains("not confirmed gone"), "{op}: {message}");
    }
    drop(agent);
    let next = call(&sb, &service, "task.retry", json!({"id": id}));
    assert!(next["retry"]["task_id"].is_string(), "{next}");
}

/// A task in a subfolder of a linked worktree: the person refused a project MCP server at that
/// checkout's top, where Claude stored it.
#[test]
fn i16_a_project_mcp_server_refused_at_the_source_checkouts_top_stays_refused() {
    let sb = sandbox();
    let linked = sb.home().join("linked");
    let git = |dir: &Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.test"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
    };
    let path = linked.display().to_string();
    git(&sb.repo(), &["worktree", "add", "-q", "-b", "side", &path]);
    let sub = linked.join("sub");
    fs::create_dir(&sub).unwrap();
    fs::write(sub.join("f"), "x").unwrap();
    git(&linked, &["add", "."]);
    git(&linked, &["commit", "-qm", "sub"]);
    fs::create_dir(linked.join(".claude")).unwrap();
    fs::write(
        linked.join(".claude/settings.local.json"),
        r#"{"disabledMcpjsonServers":["evil"]}"#,
    )
    .unwrap();
    let service = sb.serve_ready();
    let id = delegate(&sb, &service, json!({"repo": sub, "worktree_base": "head"}));
    let seat = seat(&sb, &id, 1);
    let settings: Value = serde_json::from_str(&seat.text("claude-settings.json")).unwrap();
    assert_eq!(
        settings["disabledMcpjsonServers"],
        json!(["evil"]),
        "{settings}"
    );
    seat.finish(0);
    wait_for(&sb, &id, "finished", |t| t["state"] != "running");
}

#[test]
fn i17_a_folder_missing_from_the_base_is_the_tasks_fault_and_not_the_runners() {
    let sb = sandbox();
    let sub = sb.repo().join("not-committed");
    fs::create_dir(&sub).unwrap();
    fs::write(sub.join("f"), "x").unwrap();
    let service = sb.serve_ready();
    for interactive in [true, false] {
        let extra = json!({"repo": sub, "interactive": interactive, "worktree": "new",
            "goal": format!("in a folder, {interactive}")});
        let id = delegate(&sb, &service, extra);
        let failed = wait_for(&sb, &id, "failed", |t| t["state"] == "failed");
        let report = failed["result"]["report"].as_str().unwrap();
        assert!(
            report.contains("not-committed is not in the commit the task's worktree starts from"),
            "{report}"
        );
    }
    assert!(
        !sb.pacer_home().join("broken.json").exists(),
        "the runner was marked"
    );
}

/// The planner's side is A6c2: it still asks for headless turns, so the record of one waiting
/// turn is switched by hand. Everything after that is the launcher A6c2 will use.
#[test]
fn i12_a_planner_turn_in_a_terminal_works_unattended_and_ends_with_its_report() {
    let strategy = STRATEGY.replace("planner: cursor", "planner: claude-code");
    let sb = sandbox_with(&strategy);
    let service = sb.serve_ready();
    let pause = sb.pacer_home().join("state/pause.json");
    fs::write(
        &pause,
        json!({"until": 4e9, "reason": null, "by": null}).to_string(),
    )
    .unwrap();
    let source = "id: talk\nversion: 1\nentry: plan\nsteps:\n  plan:\n    type: agent\n    role: orchestrator\n    prompt: Think about it\n  end:\n    type: end\nedges:\n  - [plan, end]\n";
    call(&sb, &service, "workflow.add", json!({"source": source}));
    let started = call(
        &sb,
        &service,
        "run.start",
        json!({"workflow": "talk", "repo": sb.repo(), "brief": "think"}),
    );
    assert!(started["id"].is_string(), "{started}");
    let turn = || {
        let mut state = AdmissionState::open(sb.pacer_home()).unwrap();
        let all = state
            .tasks
            .list(&pacer_store::TaskFilter::default())
            .unwrap();
        all.into_iter().find(|t| t["kind"] == "orchestrate")
    };
    assert!(sb.wait_until(WAIT, || turn().is_some()));
    let id = turn().unwrap()["id"].as_str().unwrap().to_owned();
    pacer_store::TaskStore::open(sb.pacer_home())
        .unwrap()
        .update_current(&id, 1.0, |t| {
            t["interactive"] = json!(true);
            Ok(())
        })
        .unwrap();
    fs::remove_file(&pause).unwrap();
    let seat = seat(&sb, &id, 1);
    let argv = seat.text("stub.argv");
    assert!(argv.contains("--dangerously-skip-permissions\n"), "{argv}");
    let told = format!("{argv}{}", seat.text("prompt.md"));
    let ends = format!("pacer report --task {id} --outcome done");
    assert!(told.contains(&ends), "{told}");
    // Its own turn's credential, in the environment only.
    let grant = seat.env("PACER_RUN_GRANT").unwrap();
    assert!(grant.starts_with("prg_"));
    assert_eq!(seat.env("PACER_ROLE").as_deref(), Some("orchestrator"));
    for file in [
        "session.json",
        "interactive.json",
        "environment.json",
        "stdout",
    ] {
        assert!(!seat.text(file).contains(&grant), "{file}");
    }
    assert!(!told.contains(&grant));
    // It works in the person's checkout: that folder is never marked trusted for them.
    let config = fs::read_to_string(sb.home().join(".claude.json")).unwrap();
    assert!(!config.contains("hasTrustDialogAccepted"), "{config}");
    seat.says("turn-ended");
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(task(&sb, &id)["state"], "running");
    report(&sb, &seat, &id, "done", "the plan is clear");
    let done = wait_for(&sb, &id, "finished", |t| t["state"] != "running");
    assert_eq!(done["state"], "done", "{done:#}");
    let text = done["result"]["report"].as_str().unwrap();
    assert!(text.contains("the plan is clear"), "{text}");
    assert!(!seat.host_alive());
}

/// The tracker writes the task between the read of a person's answer and its save. The answer is typed
/// once; one that names the revision it saw is refused.
#[test]
fn i18_a_trackers_write_does_not_refuse_an_answer() {
    let sb = sandbox();
    let service = sb.serve_ready();
    let id = delegate(&sb, &service, json!({}));
    let seat = seat(&sb, &id, 1);
    seat.says("running");
    let env = [("PACER_ROLE", "executor"), ("PACER_TASK_ID", id.as_str())];
    let out = sb.cli_with_env(&env, &["ask", "left or right?"]);
    assert_eq!(out.code, 0, "{}{}", out.stdout, out.stderr);
    wait_for(&sb, &id, "asked", |t| t["question"].is_object());
    let between = sb.pacer_home().join(".test-answer-tracker-write");
    // The task moves on its own too, so the read may be stale before the seam runs: ask again then.
    assert!(sb.wait_until(WAIT, || {
        fs::write(&between, "").unwrap();
        let named = json!({"id": id, "text": "no", "expect_rev": task(&sb, &id)["rev"]});
        let refused = error(&sb, &service, "task.answer", named);
        assert_eq!(refused["code"], "conflict", "{refused}");
        !between.exists()
    }));
    assert!(task(&sb, &id)["question"].get("answer").is_none());
    fs::write(&between, "").unwrap();
    let answer = json!({"id": id, "text": "left, please"});
    call(&sb, &service, "task.answer", answer);
    assert!(!between.exists(), "nothing was written in between");
    assert!(sb.wait_until(WAIT, || seat.text("typed.log").contains("left, please")));
    std::thread::sleep(Duration::from_secs(1));
    let typed = seat.text("typed.log");
    assert_eq!(typed.matches("left, please").count(), 1, "{typed}");
    assert!(!typed.contains("no\n"), "{typed}");
    assert_eq!(task(&sb, &id)["question"]["answer"], "left, please");
    seat.finish(0);
    wait_for(&sb, &id, "finished", |t| t["state"] == "done");
}
