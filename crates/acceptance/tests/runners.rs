//! S2.7 scenarios over the real binary: `runner.add` (with its check job) and `runner.check`,
//! answered natively with `PACER_CORE=off` over HTTP and over stdio, and, with the fake core
//! running, the refusals and the strategy edit natively while the check job stays the core's.
//! Agents are scripts first on `PATH`; nothing resolves a real agent CLI (`PACER_LOGIN_ENV=off`,
//! a `PATH` of the sandbox stubs and the system tools).
#![allow(clippy::unwrap_used)]
use pacer_acceptance::{Opts, Rpc, Sandbox, Service};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, path::Path, time::Duration};

const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\n  work: {kind: codex, home: ~/.codex-work}\nrunners:\n  claude-code: {}\n  codex: {}\nrouting:\n  - default: [codex]\n";
const WORKING_CODEX: &str = "#!/bin/sh\ncat >/dev/null\nprintf ok > hello.txt\n";
const STEPS: [&str; 5] = [
    "CLI found",
    "Signed in",
    "Usage readable",
    "Model offered",
    "Test task",
];

fn sandbox(opts: Opts) -> Sandbox {
    let mut sb = Sandbox::new(opts);
    // Never merge a login-shell PATH: no real agent CLI can be resolved.
    sb.set_env("PACER_LOGIN_ENV", "off");
    sb.set_env("PACER_BIN", "/opt/pacer/bin/pacer");
    fs::write(sb.pacer_home().join("strategy.yaml"), STRATEGY).unwrap();
    for folder in [".codex", ".codex-work"] {
        let folder = sb.home().join(folder);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("auth.json"), "{}").unwrap();
    }
    sb
}

fn strategy(sb: &Sandbox) -> String {
    fs::read_to_string(sb.pacer_home().join("strategy.yaml")).unwrap()
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path)
        .map(|m| m.permissions().mode() & 0o777)
        .unwrap_or(0)
}

/// What a door answers: the result, or the error object.
trait Door {
    fn op(&mut self, op: &str, params: Value) -> Result<Value, Value>;
}

struct Http<'a>(&'a Sandbox, &'a Service);
struct Stdio(Rpc);

impl Door for Http<'_> {
    fn op(&mut self, op: &str, params: Value) -> Result<Value, Value> {
        let reply = self.0.http(self.1, op, params).json();
        if reply["error"].is_null() {
            Ok(reply["result"].clone())
        } else {
            Err(reply["error"].clone())
        }
    }
}

impl Door for Stdio {
    fn op(&mut self, op: &str, params: Value) -> Result<Value, Value> {
        let reply = self.0.call(op, params);
        if reply["error"].is_null() {
            Ok(reply["result"].clone())
        } else {
            // JSON-RPC carries the typed code in `data.code`; the HTTP door's error is the
            // object itself.
            let error = &reply["error"];
            Err(json!({"code": error["data"]["code"], "message": error["message"]}))
        }
    }
}

fn stdio(sb: &Sandbox) -> Stdio {
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    Stdio(rpc)
}

/// The job once it left `running` (a serving process answers before the job ends).
fn settled(sb: &Sandbox, door: &mut dyn Door, job: &Value) -> Value {
    let id = job["id"].as_str().unwrap().to_owned();
    let mut last = job.clone();
    let done = sb.wait_until(Duration::from_secs(60), || {
        last = door.op("job.get", json!({"id": id})).unwrap();
        last["state"] != "running"
    });
    assert!(done, "job {id} never settled: {last}");
    last
}

fn step_states(job: &Value) -> Vec<String> {
    job["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["state"].as_str().unwrap().to_owned())
        .collect()
}

fn checks(sb: &Sandbox) -> Value {
    serde_json::from_slice(&fs::read(sb.pacer_home().join("state/runner-checks.json")).unwrap())
        .unwrap()
}

fn no_scratch_left(sb: &Sandbox) {
    let scratch = sb.pacer_home().join("scratch");
    assert!(!scratch.exists() || fs::read_dir(scratch).unwrap().count() == 0);
}

/// Scenario 1: a stub `codex` and a signed-in account; `runner.add` with `test: true` returns the
/// job id and the job passes its five steps. The rule, the rank and the stored result follow.
fn scenario_1_add_with_a_check(sb: &Sandbox, door: &mut dyn Door) {
    sb.stub_script("codex", WORKING_CODEX);
    let reply = door
        .op(
            "runner.add",
            json!({"agent": "codex", "account": "work", "test": true, "rank": 0}),
        )
        .unwrap();
    assert_eq!(reply["id"], "codex#work", "{reply}");
    assert_eq!(reply["job"]["kind"], "runner.check");
    assert_eq!(reply["job"]["target"], "codex#work");
    assert!(reply["job"]["id"].is_string(), "{reply}");
    let job = settled(sb, door, &reply["job"]);
    assert_eq!(job["state"], "passed", "{job}");
    let names: Vec<_> = job["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(names, STEPS);
    let states = step_states(&job);
    assert_eq!(states[0], "passed", "{job}");
    assert_eq!(states[1], "passed", "{job}");
    assert_ne!(states[2], "failed", "{job}");
    assert_eq!(states[4], "passed", "{job}");
    // One validated edit: the declaration, the routing rule and the pacing rank.
    let text = strategy(sb);
    assert!(text.contains("codex#work"), "{text}");
    let pacing = text.split("pacing").nth(1).unwrap_or("");
    assert!(pacing.contains("codex#work"), "{text}");
    // The stored result, with the secret-file modes.
    let file = sb.pacer_home().join("state/runner-checks.json");
    assert_eq!(mode(&file), 0o600);
    assert_eq!(mode(file.parent().unwrap()), 0o700);
    let stored = checks(sb);
    assert_eq!(stored["codex#work"]["passed"], true, "{stored}");
    assert_eq!(stored["codex#work"]["detail"], "Executor is ready");
    no_scratch_left(sb);
    // The same check on its own, over the runner that already exists.
    let job = door.op("runner.check", json!({"id": "codex"})).unwrap();
    assert_eq!(job["target"], "codex");
    assert_eq!(settled(sb, door, &job)["state"], "passed");
    assert_eq!(checks(sb)["codex"]["passed"], true);
}

/// Scenario 2: no `codex` on `PATH`: step 1 fails with the install hint and no later step runs.
fn scenario_2_a_missing_cli(sb: &Sandbox, door: &mut dyn Door) {
    let job = door.op("runner.check", json!({"id": "codex"})).unwrap();
    let job = settled(sb, door, &job);
    assert_eq!(job["state"], "failed", "{job}");
    assert_eq!(job["error"]["message"], "npm install -g @openai/codex");
    assert_eq!(
        step_states(&job),
        ["failed", "skipped", "skipped", "skipped", "skipped"],
        "{job}"
    );
    assert_eq!(job["steps"][0]["detail"], "npm install -g @openai/codex");
    let stored = checks(sb);
    assert_eq!(stored["codex"]["passed"], false);
    // The test task never started: nothing was made for it.
    assert!(!sb.pacer_home().join("scratch").exists());
}

/// Scenario 3: an unknown runner is `unknown_executor`, before any job exists.
fn scenario_3_an_unknown_runner(sb: &Sandbox, door: &mut dyn Door) {
    let error = door
        .op("runner.check", json!({"id": "cursor"}))
        .unwrap_err();
    assert_eq!(error["code"], "unknown_executor", "{error}");
    assert_eq!(error["message"], "unknown runner cursor");
    assert!(
        !sb.pacer_home().join("state/jobs").exists()
            || fs::read_dir(sb.pacer_home().join("state/jobs"))
                .unwrap()
                .count()
                == 0
    );
}

/// Scenario 5: Orca inputs are refused, whatever else is in the request, and nothing changes.
fn scenario_5_orca_flags(sb: &Sandbox, door: &mut dyn Door) {
    let before = strategy(sb);
    for params in [
        json!({"agent": "codex", "account": "work", "orca": "id-1"}),
        json!({"agent": "codex", "account": "work", "test": false, "source": "orca"}),
        json!({"interactive": "account-add-orca"}),
    ] {
        let error = door.op("runner.add", params.clone()).unwrap_err();
        assert_eq!(error["code"], "not_allowed", "{params}: {error}");
        assert_eq!(error["message"], "orca not available in this build");
    }
    assert_eq!(strategy(sb), before);
}

fn scenario_headless_interactive(door: &mut dyn Door) {
    let reply = door
        .op("runner.add", json!({"interactive": "runner-add"}))
        .unwrap();
    assert_eq!(reply["opened"], false, "{reply}");
    assert_eq!(reply["target"], "none");
    assert_eq!(reply["command"], "/opt/pacer/bin/pacer runner add");
}

#[test]
fn http_scenario_1_an_add_with_a_check_passes_five_steps() {
    let sb = sandbox(Opts::core_off());
    let service = sb.serve();
    scenario_1_add_with_a_check(&sb, &mut Http(&sb, &service));
}

#[test]
fn http_scenario_2_a_missing_cli_fails_step_one() {
    let sb = sandbox(Opts::core_off());
    let service = sb.serve();
    scenario_2_a_missing_cli(&sb, &mut Http(&sb, &service));
}

#[test]
fn http_scenario_3_an_unknown_runner_is_unknown_executor() {
    let sb = sandbox(Opts::core_off());
    let service = sb.serve();
    scenario_3_an_unknown_runner(&sb, &mut Http(&sb, &service));
}

/// Scenario 4: a job a dead service left running is shown as interrupted, not running forever;
/// a live owner's job is untouched.
#[test]
fn http_scenario_4_a_restart_mid_job_shows_the_job_as_interrupted() {
    let sb = sandbox(Opts::core_off());
    let job = |id: &str, pid: u64| {
        json!({"id": id, "kind": "runner.check", "target": "codex", "state": "running",
          "steps": STEPS.iter().map(|n| json!({"name": n, "state": if *n == "CLI found" {"running"} else {"pending"}})).collect::<Vec<_>>(),
          "startedAt": 1_900_000_000u64, "pid": pid, "cancellable": false})
    };
    let jobs = sb.pacer_home().join("state/jobs");
    fs::create_dir_all(&jobs).unwrap();
    fs::write(
        jobs.join("dead.json"),
        job("dead", 2_000_000_000).to_string(),
    )
    .unwrap();
    fs::write(
        jobs.join("live.json"),
        job("live", u64::from(std::process::id())).to_string(),
    )
    .unwrap();
    let service = sb.serve();
    let mut door = Http(&sb, &service);
    let mut dead = Value::Null;
    assert!(sb.wait_until(Duration::from_secs(20), || {
        dead = door.op("job.get", json!({"id": "dead"})).unwrap();
        dead["state"] != "running"
    }));
    assert_eq!(dead["state"], "failed", "{dead}");
    assert_eq!(dead["error"]["code"], "interrupted");
    assert_eq!(dead["steps"][0]["state"], "failed");
    assert_eq!(step_states(&dead)[1], "skipped");
    assert_eq!(
        door.op("job.get", json!({"id": "live"})).unwrap()["state"],
        "running"
    );
}

/// A real restart: the service is killed (SIGKILL, the pid the test started) while the check's
/// test task runs, then a new service starts on the same home and shows the job as interrupted.
#[test]
fn http_a_killed_service_mid_check_shows_the_job_as_interrupted_after_the_restart() {
    let sb = sandbox(Opts::core_off());
    let started = sb.home().join("task-started");
    sb.stub_script(
        "codex",
        &format!(
            "#!/bin/sh\ncat >/dev/null\ntouch '{}'\nsleep 25\nprintf ok > hello.txt\n",
            started.display()
        ),
    );
    let mut first = sb.serve();
    let job = Http(&sb, &first)
        .op("runner.check", json!({"id": "codex"}))
        .unwrap();
    let id = job["id"].as_str().unwrap().to_owned();
    assert!(
        sb.wait_until(Duration::from_secs(30), || started.exists()),
        "the test task never started"
    );
    let running = Http(&sb, &first).op("job.get", json!({"id": id})).unwrap();
    assert_eq!(running["state"], "running", "{running}");
    assert!(first.kill_hard(Duration::from_secs(5)).is_some());
    let second = sb.serve();
    let mut door = Http(&sb, &second);
    let mut got = Value::Null;
    assert!(sb.wait_until(Duration::from_secs(30), || {
        got = door.op("job.get", json!({"id": id})).unwrap();
        got["state"] != "running"
    }));
    assert_eq!(got["state"], "failed", "{got}");
    assert_eq!(got["error"]["code"], "interrupted", "{got}");
    assert_eq!(step_states(&got)[4], "failed", "{got}");
}

#[test]
fn http_scenario_5_orca_flags_are_refused() {
    let sb = sandbox(Opts::core_off());
    let service = sb.serve();
    scenario_5_orca_flags(&sb, &mut Http(&sb, &service));
}

#[test]
fn http_the_edit_without_a_check_and_the_interactive_form_are_native() {
    let sb = sandbox(Opts::core_off());
    let service = sb.serve();
    let mut door = Http(&sb, &service);
    let reply = door
        .op(
            "runner.add",
            json!({"agent": "codex", "account": "work", "test": false}),
        )
        .unwrap();
    assert_eq!(reply, json!({"id": "codex#work"}));
    assert!(strategy(&sb).contains("codex#work"));
    scenario_headless_interactive(&mut door);
    assert!(!sb.pacer_home().join("state/jobs").exists());
}

#[test]
fn stdio_scenarios_1_to_5_core_off() {
    let sb = sandbox(Opts::core_off());
    let mut door = stdio(&sb);
    scenario_3_an_unknown_runner(&sb, &mut door);
    scenario_5_orca_flags(&sb, &mut door);
    scenario_2_a_missing_cli(&sb, &mut door);
    // The jobs of the first scenario run to the end before stdio answers.
    scenario_1_add_with_a_check(&sb, &mut door);
    scenario_headless_interactive(&mut door);
}

#[test]
fn stdio_scenario_4_a_restart_mid_job_core_off() {
    let sb = sandbox(Opts::core_off());
    let jobs = sb.pacer_home().join("state/jobs");
    fs::create_dir_all(&jobs).unwrap();
    let dead = json!({"id": "dead", "kind": "runner.check", "target": "codex", "state": "running",
        "steps": STEPS.iter().map(|n| json!({"name": n, "state": "pending"})).collect::<Vec<_>>(),
        "startedAt": 1_900_000_000u64, "pid": 2_000_000_000u64, "cancellable": false});
    fs::write(jobs.join("dead.json"), dead.to_string()).unwrap();
    // The stdio door runs no jobs loop; the service that restarts does, and shows the job.
    let service = sb.serve();
    let mut http = Http(&sb, &service);
    assert!(sb.wait_until(Duration::from_secs(20), || {
        http.op("job.get", json!({"id": "dead"})).unwrap()["state"] != "running"
    }));
    let mut door = stdio(&sb);
    let seen = door.op("job.get", json!({"id": "dead"})).unwrap();
    assert_eq!(seen["state"], "failed", "{seen}");
    assert_eq!(seen["error"]["code"], "interrupted");
}

/// With the fake core running, stdio answers the refusals and the strategy edit itself; the check
/// job is the TypeScript service's, so those inputs reach the core.
#[test]
fn stdio_with_a_core_refusals_and_the_plain_edit_are_native_and_the_check_job_forwards() {
    let sb = sandbox(Opts::core_on());
    let mut door = stdio(&sb);
    scenario_3_an_unknown_runner(&sb, &mut door);
    scenario_5_orca_flags(&sb, &mut door);
    let reply = door
        .op(
            "runner.add",
            json!({"agent": "codex", "account": "work", "test": false}),
        )
        .unwrap();
    assert_eq!(reply["id"], "codex#work", "{reply}");
    assert!(reply["forwarded"].is_null(), "{reply}");
    assert!(strategy(&sb).contains("codex#work"));
    for (op, params) in [
        ("runner.check", json!({"id": "codex"})),
        ("runner.add", json!({"agent": "claude-code", "test": true})),
        ("runner.add", json!({"interactive": "runner-add"})),
    ] {
        let reply = door.op(op, params.clone()).unwrap();
        assert_eq!(reply["forwarded"], true, "{op} {params}: {reply}");
    }
    assert!(!sb.pacer_home().join("state/jobs").exists());
}
