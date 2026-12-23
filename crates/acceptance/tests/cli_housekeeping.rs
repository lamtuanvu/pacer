#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! S1.16 step 4: `clean`, `report`, `report-limit` and `config` through the real binary with the
//! core off, in temporary homes. `clean` runs the `task.clean` operation in process or against a
//! service; the TypeScript CLI's output for the same commands on the same tasks is in
//! `test/fixtures/cli-housekeeping`. `launchctl` and `systemctl` are recording stubs.
use pacer_acceptance::{Opts, Output, Sandbox, Service};
use pacer_repos::{RepoInfo, create_task_worktree};
use serde_json::{Value, json};
use std::{fs, path::PathBuf, process::Command};

const STRATEGY: &str = "planner: codex\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n";

fn home() -> Sandbox {
    let sb = Sandbox::new(Opts::core_off());
    fs::create_dir_all(sb.pacer_home()).unwrap();
    fs::write(sb.pacer_home().join("strategy.yaml"), STRATEGY).unwrap();
    let log = sb.scratch("service-manager-calls").join("calls.log");
    for tool in ["launchctl", "systemctl"] {
        sb.stub_script(
            tool,
            &format!(
                "#!/bin/sh\necho \"{tool} $*\" >> '{}'\nexit 0\n",
                log.display()
            ),
        );
    }
    sb
}

fn json_of(out: &Output) -> Value {
    serde_json::from_str(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", out.stdout))
}

fn quiet(sb: &Sandbox) {
    let log = sb.scratch("service-manager-calls").join("calls.log");
    assert!(!log.exists(), "a service manager was reached");
    assert!(!sb.marker_present(), "the core tripwire ran");
}

/// Writes a settled task with a real worktree of the sandbox repository, `dirty` with an
/// untracked file in it. Returns the worktree path.
fn seed_task(sb: &Sandbox, task: &Value, worktree: Option<&str>) -> Option<PathBuf> {
    let mut record = task.clone();
    let wt = worktree.map(|kind| {
        let info = RepoInfo {
            top: sb.repo().to_string_lossy().into_owned(),
            sub: String::new(),
        };
        let path = create_task_worktree(
            &sb.pacer_home(),
            &info,
            task["id"].as_str().unwrap(),
            "HEAD",
        )
        .unwrap()
        .path;
        if kind == "dirty" {
            fs::write(PathBuf::from(&path).join("dirty.txt"), "uncommitted\n").unwrap();
        }
        record["run"] = json!({"mode": "new", "workdir": path});
        path
    });
    let text = record
        .to_string()
        .replace("$REPO", sb.repo().to_str().unwrap());
    let dir = sb.pacer_home().join("tasks");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join(format!("{}.json", record["id"].as_str().unwrap())),
        text,
    )
    .unwrap();
    wt
}

/// The keys of a JSON value in order with the type of each value.
fn shape(value: &Value) -> String {
    match value {
        Value::Object(map) => format!(
            "{{{}}}",
            map.iter()
                .map(|(k, v)| format!("{k}:{}", shape(v)))
                .collect::<Vec<_>>()
                .join(",")
        ),
        Value::Array(_) => "array".into(),
        Value::Null => "null".into(),
        Value::Bool(_) => "bool".into(),
        Value::Number(_) => "number".into(),
        Value::String(_) => "string".into(),
    }
}

/// The text, the error text and the exit code the TypeScript CLI printed for the same commands on
/// the same tasks (`test/fixtures/cli-housekeeping`).
#[test]
fn text_and_exit_codes_match_the_typescript_cli() {
    let oracle: Value = serde_json::from_str(include_str!(
        "../../../test/fixtures/cli-housekeeping/ts-output.json"
    ))
    .unwrap();
    let mut homes: Vec<(String, Sandbox)> = Vec::new();
    for (name, seeds) in oracle["seed"].as_object().unwrap() {
        let sb = home();
        for seed in seeds.as_array().unwrap() {
            seed_task(&sb, &seed["task"], seed["worktree"].as_str());
        }
        homes.push((name.clone(), sb));
    }
    // `main` and `cfg` run against a service (it holds the imported tasks); `clean` in process.
    let mut services: Vec<Service> = Vec::new();
    for (name, sb) in &mut homes {
        if name == "main" || name == "cfg" {
            let service = sb.serve();
            sb.set_env("PACER_PORT", &service.port.to_string());
            services.push(service);
        } else {
            sb.set_env("PACER_API", "inprocess");
        }
    }
    for case in oracle["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let (_, sb) = homes
            .iter_mut()
            .find(|(home, _)| home == case["home"].as_str().unwrap())
            .unwrap();
        let args: Vec<&str> = case["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a.as_str().unwrap())
            .collect();
        let env: Vec<(String, String)> = case["env"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_owned()))
            .collect();
        for (key, value) in &env {
            sb.set_env(key, value);
        }
        let out = sb.cli(&args);
        for (key, _) in &env {
            sb.unset_env(key);
        }
        let fix = |text: &str| text.replace(sb.pacer_home().to_str().unwrap(), "$PACER_HOME");
        let (stdout, stderr) = (fix(&out.stdout), fix(&out.stderr));
        let code = case["code"].as_i64().unwrap() as i32;
        assert_eq!(out.code, code, "{name}: {stderr}");
        let want_out = case["stdout"].as_str().unwrap();
        if case["shape"] == true {
            let want: Value = serde_json::from_str(want_out).unwrap();
            assert_eq!(shape(&json_of(&out)), shape(&want), "{name}");
            continue;
        }
        let args_json = args.contains(&"--json");
        if name.starts_with("clean") && args_json {
            // The reply keeps the TypeScript keys, then adds the sizes of the worktrees.
            let mut got = json_of(&out);
            assert!(got["worktree_bytes"].is_array(), "{name}: {got}");
            got.as_object_mut().unwrap().remove("worktree_bytes");
            let mut want: Value = serde_json::from_str(want_out).unwrap();
            for list in [&mut got["removed"], &mut want["removed"]] {
                let mut ids: Vec<Value> = list.as_array().unwrap().clone();
                ids.sort_by_key(|id| id.as_str().unwrap().to_owned());
                *list = Value::Array(ids);
            }
            assert_eq!(got, want, "{name}");
            continue;
        }
        let mut lines: Vec<&str> = stdout.trim_end().lines().collect();
        let mut want_lines: Vec<&str> = want_out.trim_end().lines().collect();
        if name.starts_with("clean") {
            // A dry run ends with the size it would free; the order of removed tasks is the
            // store's, so the removed lines compare as a set.
            lines.retain(|l| !l.starts_with("would free "));
            lines.sort_unstable();
            want_lines.sort_unstable();
        }
        assert_eq!(lines, want_lines, "{name} stdout");
        assert_eq!(
            stderr.trim_end(),
            case["stderr"].as_str().unwrap().trim_end(),
            "{name} stderr"
        );
    }
    drop(services);
}

fn service_with_worktree(dirty: bool) -> (Sandbox, Service, String, PathBuf) {
    let mut sb = home();
    fs::write(
        sb.pacer_home().join("strategy.yaml"),
        format!("{STRATEGY}execution:\n  auto_clean: false\n"),
    )
    .unwrap();
    let id = "t-20261001-100000-0101";
    let wt = seed_task(
        &sb,
        &json!({
            "id": id, "rev": 1, "state": "done", "createdAt": 1_789_999_940, "settledAt": 1_790_000_000,
            "brief": {"repo": "$REPO", "goal": "goal"},
            "attempts": [{"startedAt": 1_789_999_940, "endedAt": 1_790_000_000, "executor": "claude-code"}],
            "executor": "claude-code", "timeoutS": 1800, "kind": "feature", "requestedExecutor": null,
            "review": {"at": 1_790_000_060, "accepted": true}
        }),
        Some(if dirty { "dirty" } else { "clean" }),
    )
    .unwrap();
    let service = sb.serve();
    sb.set_env("PACER_PORT", &service.port.to_string());
    (sb, service, id.to_owned(), wt)
}

fn branch_exists(sb: &Sandbox, id: &str) -> bool {
    let out = Command::new("git")
        .arg("-C")
        .arg(sb.repo())
        .args(["branch", "--list", &format!("pacer/{id}")])
        .output()
        .unwrap();
    !out.stdout.is_empty()
}

#[test]
fn clean_dry_run_reports_sizes_and_clean_removes_the_worktree_but_keeps_the_branch() {
    let (sb, service, id, wt) = service_with_worktree(false);
    let dry = sb.cli(&["clean", "--dry-run"]);
    assert_eq!(dry.code, 0, "{}", dry.stderr);
    let lines: Vec<&str> = dry.stdout.trim_end().lines().collect();
    assert_eq!(lines[0], format!("{id} would be removed"));
    assert!(
        lines[1].starts_with("would free ") && lines[1].ends_with(" in 1 worktree"),
        "{lines:?}"
    );
    assert!(wt.exists(), "a dry run removed the worktree");
    let json = json_of(&sb.cli(&["clean", "--dry-run", "--json"]));
    assert_eq!(json["removed"], json!([id]));
    assert_eq!(json["worktree_bytes"][0]["id"], json!(id));
    assert!(
        json["worktree_bytes"][0]["bytes"].as_u64().unwrap() > 0,
        "{json}"
    );
    let done = sb.cli(&["clean"]);
    assert_eq!(done.code, 0, "{}", done.stderr);
    assert_eq!(done.stdout, format!("{id} removed\n"));
    assert!(!wt.exists());
    assert!(branch_exists(&sb, &id), "the branch must stay");
    assert_eq!(sb.cli(&["clean"]).stdout, "nothing to clean\n");
    drop(service);
    quiet(&sb);
}

#[test]
fn clean_keeps_a_dirty_worktree_until_forced() {
    let (sb, service, id, wt) = service_with_worktree(true);
    let kept = sb.cli(&["clean"]);
    assert_eq!(
        kept.stdout,
        format!("{id} kept: uncommitted changes; use --force\n")
    );
    assert!(wt.exists());
    let forced = sb.cli(&["clean", "--force"]);
    assert_eq!(forced.stdout, format!("{id} removed\n"));
    assert!(!wt.exists());
    drop(service);
}

#[test]
fn task_clean_answers_over_http_and_stdio_and_checks_its_params() {
    let (sb, service, id, wt) = service_with_worktree(false);
    let reply = sb.http(&service, "task.clean", json!({"dry_run": true}));
    assert_eq!(reply.status, 200, "{}", reply.body);
    assert_eq!(reply.json()["result"]["removed"], json!([id]));
    assert!(wt.exists());
    let bad = sb.http(&service, "task.clean", json!({"dry_run": "yes"}));
    assert_eq!(bad.status, 400, "{}", bad.body);
    assert!(
        bad.body
            .contains("dry_run: Invalid input: expected boolean, received string"),
        "{}",
        bad.body
    );
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let answered = rpc.call("task.clean", json!({}));
    assert_eq!(answered["result"]["removed"], json!([id]), "{answered}");
    assert!(!wt.exists());
    drop(service);
}

#[test]
fn clean_is_refused_to_a_work_grant() {
    let mut sb = home();
    sb.set_env("PACER_WORK_GRANT", "pwg_x");
    let out = sb.cli(&["clean"]);
    assert_ne!(out.code, 0);
    assert!(out.stdout.is_empty(), "{}", out.stdout);
    assert!(out.stderr.contains("scoped dispatch"), "{}", out.stderr);
}

/// A running task whose run directory holds the report token, as an interactive launch leaves it.
fn running_task(sb: &Sandbox, n: usize) -> (String, PathBuf) {
    let id = format!("t-20261002-100000-{n:04x}");
    let real = fs::canonicalize(sb.pacer_home()).unwrap();
    let dir = real.join("runs").join(&id).join("1");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("interactive.json"), r#"{"reportToken":"tok-abc"}"#).unwrap();
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
    store
        .insert(
            &json!({"id": id, "rev": 1, "state": "running", "createdAt": 1, "kind": "feature",
                "executor": "claude-code", "timeoutS": 1800, "requestedExecutor": null,
                "brief": {"repo": sb.repo(), "goal": "work"}, "attempts": [],
                "run": {"dir": dir, "attempt": 1, "mode": "new"}}),
            1.0,
        )
        .unwrap();
    (id, dir)
}

fn read(dir: &std::path::Path, name: &str) -> Value {
    serde_json::from_slice(&fs::read(dir.join(name)).unwrap()).unwrap()
}

#[test]
fn report_from_the_run_directory_writes_the_report_and_the_held_report() {
    let mut sb = home();
    let (id, dir) = running_task(&sb, 1);
    sb.set_env("PACER_RUN_DIR", dir.to_str().unwrap());
    sb.set_env("PACER_REPORT_TOKEN", "tok-abc");
    let out = sb.cli(&["report", "--outcome", "done", "--summary", "all good"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(out.stdout, "Reported done\n");
    let report = read(&dir, "report.json");
    assert_eq!(report["status"], "done");
    assert_eq!(report["summary"], "all good");
    assert_eq!(report["source"], "agent");
    let held = read(&dir, "held-report.json");
    assert_eq!(
        (held["status"].clone(), held["attempt"].clone()),
        (json!("done"), json!(1))
    );
    // The first completion stands: a later one does not replace it.
    let second = sb.cli(&["report", &id, "--outcome", "failed", "--summary", "later"]);
    assert_eq!(second.code, 0, "{}", second.stderr);
    assert_eq!(read(&dir, "report.json")["status"], "done");
    quiet(&sb);
}

#[test]
fn report_refuses_a_wrong_token_a_wrong_layout_and_a_bad_outcome() {
    let mut sb = home();
    let (id, dir) = running_task(&sb, 2);
    sb.set_env("PACER_RUN_DIR", dir.to_str().unwrap());
    sb.set_env("PACER_REPORT_TOKEN", "wrong");
    let wrong = sb.cli(&["report", "--outcome", "done", "--summary", "x"]);
    assert_eq!(wrong.code, 2);
    assert!(
        wrong
            .stderr
            .contains("PACER_REPORT_TOKEN mismatch or missing for this attempt"),
        "{}",
        wrong.stderr
    );
    assert!(!dir.join("report.json").exists());
    sb.set_env("PACER_REPORT_TOKEN", "tok-abc");
    let bad = sb.cli(&["report", "--outcome", "bogus", "--summary", "x"]);
    assert_eq!(bad.code, 2);
    assert!(
        bad.stderr
            .contains("report status must be done, failed, needs-input or running"),
        "{}",
        bad.stderr
    );
    let other = running_task(&sb, 3).0;
    let mismatch = sb.cli(&[
        "report",
        "--task",
        &other,
        "--outcome",
        "done",
        "--summary",
        "x",
    ]);
    assert_eq!(mismatch.code, 2);
    assert!(
        mismatch
            .stderr
            .contains("report task id does not match PACER_RUN_DIR's task directory"),
        "{}",
        mismatch.stderr
    );
    sb.set_env("PACER_RUN_DIR", sb.home().to_str().unwrap());
    let layout = sb.cli(&[
        "report",
        "--task",
        &id,
        "--outcome",
        "done",
        "--summary",
        "x",
    ]);
    assert_eq!(layout.code, 2);
    assert!(
        layout.stderr.contains("invalid PACER_RUN_DIR layout"),
        "{}",
        layout.stderr
    );
}

#[test]
fn a_person_reports_a_running_task_with_task_and_it_is_marked_as_the_user() {
    let sb = home();
    let (id, dir) = running_task(&sb, 4);
    let out = sb.cli(&[
        "report",
        "--task",
        &id,
        "--outcome",
        "needs-input",
        "--summary",
        "which db?",
    ]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(out.stdout, "Reported needs-input\n");
    let status = read(&dir, "session-status.json");
    assert_eq!(status["status"], "needs-input");
    assert_eq!(status["source"], "user");
    assert!(!dir.join("held-report.json").exists());
}

#[test]
fn config_set_accepts_a_number_and_migrate_refuses_a_legacy_strategy() {
    let sb = home();
    let out = sb.cli(&["config", "set", "task_retention_days", "30"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(
        out.stdout.starts_with("task_retention_days: 14 → 30\n"),
        "{}",
        out.stdout
    );
    assert_eq!(
        sb.cli(&["config", "get", "task_retention_days"])
            .stdout
            .lines()
            .next()
            .unwrap()
            .split(" (")
            .next()
            .unwrap(),
        "task_retention_days: 30"
    );
    let flag = sb.cli(&["config", "migrate", "--json"]);
    assert_eq!(flag.code, 2);
    assert!(
        flag.stderr
            .contains("unknown option or missing value: --json"),
        "{}",
        flag.stderr
    );
    fs::write(
        sb.pacer_home().join("strategy.yaml"),
        "planner: claude-code\nproviders:\n  claude-code: {}\n",
    )
    .unwrap();
    let legacy = sb.cli(&["config", "migrate"]);
    assert_eq!(legacy.code, 2);
    assert!(
        legacy
            .stderr
            .contains("the legacy `providers:` schema is no longer supported"),
        "{}",
        legacy.stderr
    );
    assert!(
        legacy.stderr.contains("last TypeScript release"),
        "{}",
        legacy.stderr
    );
    let unchanged = fs::read_to_string(sb.pacer_home().join("strategy.yaml")).unwrap();
    assert!(unchanged.contains("providers:"));
}

#[test]
fn report_limit_marks_the_account_exhausted_and_prints_the_time() {
    let mut sb = home();
    sb.set_env("PACER_API", "inprocess");
    let out = sb.cli(&["report-limit", "claude-code", "--until", "1790000000"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(out.stdout, "claude-code exhausted until 1790000000\n");
    let default = sb.cli(&["report-limit", "codex"]);
    assert_eq!(default.code, 0, "{}", default.stderr);
    assert!(
        default.stdout.starts_with("codex exhausted until "),
        "{}",
        default.stdout
    );
    let usage = sb.cli(&["report-limit"]);
    assert_eq!(usage.code, 2);
    quiet(&sb);
}

fn core_on_home() -> Sandbox {
    Sandbox::new(Opts {
        strategy_yaml: Some(STRATEGY.into()),
        ..Opts::core_on()
    })
}

/// A core-on request; the first one may find the core still starting.
fn http_core_on(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    for _ in 0..100 {
        let reply = sb.http(service, op, params.clone());
        if let Ok(body) = serde_json::from_str::<Value>(&reply.body) {
            return body;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    panic!("the core never answered {op}");
}

fn planner_params(integrations: &str) -> Value {
    json!({"key": "planner", "value": "claude-code", "integrations": integrations})
}

/// `config set planner` installs agent integrations, which only the TypeScript core can do: with
/// the core on it is forwarded; a planner change that skips the integrations stays native.
#[test]
fn config_set_planner_is_forwarded_with_the_core_on() {
    let sb = core_on_home();
    let service = sb.serve_ready();
    for with_integrations in [true, false] {
        let mut params = planner_params("install");
        if !with_integrations {
            params.as_object_mut().unwrap().remove("integrations");
        }
        let body = http_core_on(&sb, &service, "config.set", params);
        assert_eq!(body["result"]["core"], "fake", "{body}");
    }
    let skipped = http_core_on(&sb, &service, "config.set", planner_params("skip"));
    assert_eq!(skipped["result"]["key"], "planner", "{skipped}");
    assert!(skipped["result"].get("core").is_none());
    let other = http_core_on(
        &sb,
        &service,
        "config.set",
        json!({"key": "update_check", "value": "false", "integrations": "install"}),
    );
    assert!(other["result"].get("core").is_none(), "{other}");
}

fn seed_remote(sb: &Sandbox) {
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
    store
        .insert(
            &json!({"id": "t-20261216-090000-ab01", "rev": 1, "state": "done", "createdAt": 1,
                "updatedAt": 1, "kind": "feature", "attempts": [],
                "review": {"at": 1_790_000_060, "accepted": true},
                "brief": {"repo": sb.repo(), "goal": "remote"},
                "run": {"mode": "new", "host": "box", "remoteWorktree": "~/wt/x"}}),
            1.0,
        )
        .unwrap();
}

/// A settled task that ran on a remote host is cleaned only by the TypeScript core: with the core
/// on `task.clean` is forwarded while one exists, and native otherwise.
#[test]
fn task_clean_is_forwarded_with_the_core_on_while_a_remote_task_exists() {
    let sb = core_on_home();
    let service = sb.serve_ready();
    let native = http_core_on(&sb, &service, "task.clean", json!({"dry_run": true}));
    assert!(native["result"]["worktree_bytes"].is_array(), "{native}");
    seed_remote(&sb);
    let forwarded = http_core_on(&sb, &service, "task.clean", json!({"dry_run": true}));
    assert_eq!(forwarded["result"]["core"], "fake", "{forwarded}");
}

/// With the core off the sweep answers itself and keeps the remote worktree.
#[test]
fn task_clean_keeps_a_remote_worktree_with_the_core_off() {
    let sb = home();
    seed_remote(&sb);
    let service = sb.serve_ready();
    let reply = sb.http(&service, "task.clean", json!({}));
    assert_eq!(reply.status, 200, "{}", reply.body);
    let kept = &reply.json()["result"]["kept"];
    assert_eq!(kept[0]["id"], "t-20261216-090000-ab01", "{}", reply.body);
    assert!(
        kept[0]["reason"]
            .as_str()
            .unwrap()
            .contains("remote worktree")
    );
    quiet(&sb);
}

/// API-5 at the service: a work or run grant never gets `task.clean` answered, and nothing is cleaned.
/// The caller table refuses a live grant (403) and the door a revoked or forged one (401), both without
/// trying the core (SW6-3).
#[test]
fn task_clean_is_never_answered_to_work_and_run_grants_over_http() {
    use sha2::{Digest, Sha256};
    // One settled task whose worktree a person's clean removes.
    let (sb, service, cleanable, wt) = service_with_worktree(false);
    let (work, run) = (
        format!("pwg_{}", "ab".repeat(32)),
        format!("prg_{}", "cd".repeat(32)),
    );
    let source = "id: clean-grant\nversion: 1\nentry: q\nsteps:\n  q:\n    type: human\n    decision: must\n    question:\n      text: Continue?\n      kind: yes_no\n  done:\n    type: end\nedges:\n  - [q, done]\n";
    assert_eq!(
        sb.http(&service, "workflow.add", json!({"source": source}))
            .status,
        200
    );
    let started = sb.http(
        &service,
        "run.start",
        json!({"workflow": "clean-grant", "repo": sb.repo(), "brief": "wait"}),
    );
    assert_eq!(started.status, 200, "{}", started.body);
    let run_id = started.json()["result"]["id"].as_str().unwrap().to_owned();
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
    let id = "t-20261216-090500-cd02";
    store
        .insert(
            &json!({"id": id, "rev": 1, "state": "running", "createdAt": 100, "attempts": [],
                "brief": {"repo": sb.repo()}}),
            100.0,
        )
        .unwrap();
    let db = store.connection().unwrap();
    db.execute_batch(include_str!("../../lifecycle/src/work.sql"))
        .unwrap();
    db.execute(
        "INSERT INTO work_nodes(task_id,root_id,depth,options) VALUES(?1,?1,0,'{}')",
        [id],
    )
    .unwrap();
    db.execute(
        "INSERT INTO work_grants(hash,task_id,attempt,expires,revoked,kind,conversation_id) VALUES(?1,?2,1,9999999999,0,'work','')",
        rusqlite::params![hex::encode(Sha256::digest(work.as_bytes())), id],
    )
    .unwrap();
    db.execute("INSERT INTO workflow_turns(id, run_id, planner, status, started_at, deadline) VALUES ('clean-turn', ?, 'claude-code', 'running', 1, 9.0e15)", [&run_id]).unwrap();
    db.execute(
        "INSERT INTO work_grants(hash,task_id,attempt,expires,kind,conversation_id) VALUES (?,'clean-turn',0,9.0e15,'run',?)",
        rusqlite::params![hex::encode(Sha256::digest(run.as_bytes())), run_id],
    )
    .unwrap();
    let refused = |token: &str, status: u16, what: &str| {
        for params in [json!({}), json!({"force": true}), json!({"dry_run": true})] {
            let reply = sb.http_with_token(&service, token, "task.clean", params.clone());
            assert_eq!(reply.status, status, "{what} {params}: {}", reply.body);
            assert!(wt.exists(), "{what} {params}: the worktree was removed");
            assert!(!reply.body.contains(&cleanable), "{what}: {}", reply.body);
            if status == 403 {
                assert_eq!(
                    reply.json()["error"]["code"],
                    "not_allowed",
                    "{what} {params}: {}",
                    reply.body
                );
            }
        }
    };
    refused(&work, 403, "live work grant");
    refused(&run, 403, "live run grant");
    let revoked = db
        .execute("UPDATE work_grants SET revoked = 1", [])
        .unwrap();
    assert_eq!(revoked, 2);
    refused(&work, 401, "revoked work grant");
    refused(&run, 401, "revoked run grant");
    refused(&format!("pwg_{}", "0".repeat(64)), 401, "forged work grant");
    refused(&format!("prg_{}", "0".repeat(64)), 401, "forged run grant");
    // The same request from the person cleans it, so the refusals above kept it.
    let cleaned = sb.http(&service, "task.clean", json!({}));
    assert_eq!(cleaned.status, 200, "{}", cleaned.body);
    assert_eq!(cleaned.json()["result"]["removed"], json!([cleanable]));
    assert!(!wt.exists());
    drop(service);
    quiet(&sb);
}
