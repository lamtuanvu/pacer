#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! S6.W2 scenarios: workflow runs with agent, human and end steps on the Rust engine, with the
//! core off. Step tasks are drained and run by the attempt runner against the stub Claude
//! agent first on `PATH`; `launchctl` and `systemctl` are recording stubs; `HOME` and
//! `PACER_HOME` are temporary. The stub agent cannot call `step.result`, so an agent step
//! settles done without a result and fails "no step result", which is the person's skip or
//! retry path.
use pacer_acceptance::stubs::claude::{Act, Scenario};
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use std::{
    fs,
    time::{Duration, Instant},
};

const CLAUDE: &str = "planner: codex\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n";
const WAIT: Duration = Duration::from_secs(90);

const HUMAN: &str = "id: gate\nversion: 1\nsteps:\n  q:\n    type: human\n    decision: must\n    question:\n      text: Ship it?\n      kind: yes_no\n  go:\n    type: agent\n    kind: debug\n    prompt: go\n  done:\n    type: end\nedges:\n  - [q, go, \"result.answer == 'yes'\"]\n  - [q, done, \"result.answer == 'no'\"]\n  - [go, done]\n";

const TWO: &str = "id: two\nversion: 1\nsteps:\n  a:\n    type: agent\n    kind: debug\n    prompt: first step\n  b:\n    type: agent\n    kind: debug\n    prompt: second step\n  done:\n    type: end\nedges:\n  - [a, b]\n  - [b, done]\n";

fn setup(real: bool) -> Sandbox {
    let sb = Sandbox::new(Opts::core_off());
    fs::create_dir_all(sb.pacer_home()).unwrap();
    if real {
        fs::write(sb.pacer_home().join(".test-launch-real"), "").unwrap();
    }
    fs::write(sb.pacer_home().join("strategy.yaml"), CLAUDE).unwrap();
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
    fs::write(sb.home().join(".claude.json"), r#"{"oauthAccount":{}}"#).unwrap();
    let scenario = Scenario {
        turns: vec![vec![Act::text("all done"), Act::ok("all done")]],
        ..Scenario::default()
    };
    let file = sb.scratch("claude-scenario").join("scenario.json");
    fs::write(&file, scenario.to_json().to_string()).unwrap();
    sb.stub("claude-probe", pacer_acceptance::Recipe::Ok);
    sb.stub_script(
        "claude",
        &format!(
            "#!/bin/sh\ncase \"$*\" in\n  *stream-json*|*--version*) PACER_STUB_CLAUDE_SCENARIO='{}' exec '{}' \"$@\" ;;\n  *) exec \"$(dirname \"$0\")/claude-probe\" \"$@\" ;;\nesac\n",
            file.display(),
            env!("CARGO_BIN_EXE_pacer-stub-claude")
        ),
    );
    sb
}

fn quiet(sb: &Sandbox) {
    let log = sb.scratch("service-manager-calls").join("calls.log");
    assert!(!log.exists(), "a service manager was reached");
    assert!(!sb.marker_present(), "the core tripwire ran");
}

fn ok(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let reply = sb.http(service, op, params);
    assert_eq!(reply.status, 200, "{op}: {}", reply.body);
    reply.json()["result"].clone()
}

fn add(sb: &Sandbox, service: &Service, source: &str) {
    ok(sb, service, "workflow.add", json!({"source": source}));
}

fn start(sb: &Sandbox, service: &Service, workflow: &str) -> Value {
    ok(
        sb,
        service,
        "run.start",
        json!({"workflow": workflow, "repo": sb.repo().display().to_string(), "brief": "do the thing"}),
    )
}

fn get(sb: &Sandbox, service: &Service, id: &str) -> Value {
    ok(sb, service, "run.get", json!({"id": id}))
}

fn step<'a>(run: &'a Value, name: &str) -> &'a Value {
    run["steps"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|s| s["stepId"] == name)
        .unwrap_or_else(|| panic!("no step {name}: {run}"))
}

fn has_step(run: &Value, name: &str) -> bool {
    run["steps"]
        .as_array()
        .is_some_and(|steps| steps.iter().any(|s| s["stepId"] == name))
}

fn wait_status(sb: &Sandbox, service: &Service, id: &str, status: &str) -> Value {
    assert!(
        sb.wait_until(WAIT, || get(sb, service, id)["run"]["status"] == status),
        "run never {status}: {}",
        get(sb, service, id)
    );
    get(sb, service, id)
}

#[test]
fn a_must_human_step_waits_and_the_answer_ends_the_run() {
    let sb = setup(false);
    let service = sb.serve();
    add(&sb, &service, HUMAN);
    let run = start(&sb, &service, "gate");
    let id = run["id"].as_str().unwrap().to_owned();
    assert_eq!(run["status"], "waiting", "{run}");
    let got = get(&sb, &service, &id);
    assert_eq!(step(&got, "q")["status"], "waiting", "{got}");
    let rev = got["run"]["rev"].as_i64().unwrap();
    let stale = sb.http(
        &service,
        "run.answer",
        json!({"id": id, "step": "q", "answer": "no", "expect_rev": rev + 1}),
    );
    assert_eq!(stale.status, 409, "{}", stale.body);
    let done = ok(
        &sb,
        &service,
        "run.answer",
        json!({"id": id, "step": "q", "answer": "No", "expect_rev": rev}),
    );
    assert_eq!(done["status"], "done", "{done}");
    let got = get(&sb, &service, &id);
    assert_eq!(step(&got, "q")["result"], json!({"answer": "no"}), "{got}");
    let listed = ok(&sb, &service, "run.list", json!({"status": "done"}));
    assert!(listed.as_array().unwrap().iter().any(|r| r["id"] == id));
    drop(service);
    quiet(&sb);
}

#[test]
fn a_step_without_a_result_waits_for_the_person_and_a_skip_moves_on() {
    let sb = setup(true);
    let service = sb.serve();
    let certified = sb.certify(&service, "claude-code");
    assert_eq!(
        certified.code, 0,
        "{}{}",
        certified.stdout, certified.stderr
    );
    add(&sb, &service, TWO);
    let run = start(&sb, &service, "two");
    let id = run["id"].as_str().unwrap().to_owned();
    assert_eq!(run["status"], "running", "{run}");
    // The step task settles done without a result: the step fails and the run waits.
    let waiting = wait_status(&sb, &service, &id, "waiting");
    let a = step(&waiting, "a");
    assert_eq!(a["status"], "failed", "{waiting}");
    assert_eq!(a["error"], "no step result", "{waiting}");
    let task = ok(&sb, &service, "task.get", json!({"id": a["taskId"]}));
    assert_eq!(task["state"], "done", "{task}");
    // The person skips it: b starts and runs the same way; a retry of b, then a skip, ends it.
    let rev = waiting["run"]["rev"].as_i64().unwrap();
    let skipped = ok(
        &sb,
        &service,
        "step.skip",
        json!({"id": id, "step": "a", "expect_rev": rev}),
    );
    assert_eq!(skipped["action"]["mode"], "skip", "{skipped}");
    assert!(
        sb.wait_until(WAIT, || {
            let run = get(&sb, &service, &id);
            run["run"]["status"] == "waiting" && has_step(&run, "b")
        }),
        "b never failed: {}",
        get(&sb, &service, &id)
    );
    let run = get(&sb, &service, &id);
    let retried = ok(
        &sb,
        &service,
        "step.retry",
        json!({"id": id, "step": "b", "expect_rev": run["run"]["rev"]}),
    );
    assert_eq!(retried["action"]["mode"], "retry", "{retried}");
    assert!(
        sb.wait_until(WAIT, || {
            let run = get(&sb, &service, &id);
            run["run"]["status"] == "waiting" && step(&run, "b")["attempt"] == 2
        }),
        "the retry never settled: {}",
        get(&sb, &service, &id)
    );
    let run = get(&sb, &service, &id);
    ok(
        &sb,
        &service,
        "step.skip",
        json!({"id": id, "step": "b", "expect_rev": run["run"]["rev"]}),
    );
    let done = wait_status(&sb, &service, &id, "done");
    assert_eq!(
        step(&done, "a")["result"],
        json!({"skipped": true}),
        "{done}"
    );
    // Each step attempt made exactly one task.
    let tasks: Vec<&Value> = done["steps"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| !s["taskId"].is_null())
        .collect();
    assert_eq!(tasks.len(), 3, "{done}");
    // Step tasks are hidden from the ordinary task list.
    let listed = ok(&sb, &service, "task.list", json!({}));
    let text = listed.to_string();
    for s in tasks {
        assert!(!text.contains(s["taskId"].as_str().unwrap()), "{listed}");
    }
    drop(service);
    quiet(&sb);
}

#[test]
fn a_restarted_service_continues_a_run() {
    let sb = setup(true);
    let service = sb.serve();
    let certified = sb.certify(&service, "claude-code");
    assert_eq!(
        certified.code, 0,
        "{}{}",
        certified.stdout, certified.stderr
    );
    add(&sb, &service, TWO);
    let id = start(&sb, &service, "two")["id"]
        .as_str()
        .unwrap()
        .to_owned();
    drop(service);
    let service = sb.serve();
    let waiting = wait_status(&sb, &service, &id, "waiting");
    assert_eq!(step(&waiting, "a")["error"], "no step result", "{waiting}");
    assert_eq!(
        waiting["steps"].as_array().unwrap().len(),
        1,
        "nothing ran twice: {waiting}"
    );
    drop(service);
    quiet(&sb);
}

#[test]
fn stop_ends_the_run_and_a_second_stop_conflicts() {
    let sb = setup(false);
    let service = sb.serve();
    add(&sb, &service, TWO);
    let run = start(&sb, &service, "two");
    let id = run["id"].as_str().unwrap().to_owned();
    let stopped = ok(
        &sb,
        &service,
        "run.stop",
        json!({"id": id, "expect_rev": run["rev"]}),
    );
    assert_eq!(stopped["status"], "stopped", "{stopped}");
    let got = get(&sb, &service, &id);
    assert_eq!(step(&got, "a")["status"], "stopped", "{got}");
    let again = sb.http(
        &service,
        "run.stop",
        json!({"id": id, "expect_rev": got["run"]["rev"]}),
    );
    assert_eq!(again.status, 409, "{}", again.body);
    drop(service);
    quiet(&sb);
}

#[test]
fn bad_parameters_are_refused_and_orchestrator_entries_start_natively() {
    let sb = setup(false);
    let service = sb.serve();
    let bad = sb.http(&service, "run.get", json!({"id": "nope"}));
    assert_eq!(bad.status, 400, "{}", bad.body);
    assert!(
        bad.body
            .contains("id: Invalid string: must match pattern /^run_[a-z2-7]{10}$/"),
        "{}",
        bad.body
    );
    let unknown = sb.http(&service, "run.get", json!({"id": "run_aaaaaaaaaa"}));
    assert_eq!(unknown.status, 404, "{}", unknown.body);
    // W8 closes the staged orchestrator-entry boundary used by the bundled workflow.
    let started = ok(
        &sb,
        &service,
        "run.start",
        json!({"workflow":"pacer-dev/feature","repo":sb.repo(),"brief":"b"}),
    );
    let id = started["id"].as_str().unwrap();
    let current = get(&sb, &service, id);
    assert!(
        !current["steps"].as_array().unwrap().is_empty(),
        "{current}"
    );
    let runs = ok(&sb, &service, "run.list", json!({}));
    assert_eq!(runs.as_array().unwrap().len(), 1, "{runs}");
    ok(
        &sb,
        &service,
        "run.stop",
        json!({"id":id,"expect_rev":current["run"]["rev"]}),
    );
    drop(service);
    quiet(&sb);
}

#[test]
fn run_get_answers_in_under_50_ms_at_p95_with_twenty_runs() {
    let sb = setup(false);
    let service = sb.serve();
    add(&sb, &service, HUMAN);
    let ids: Vec<String> = (0..20)
        .map(|_| {
            start(&sb, &service, "gate")["id"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    let mut times: Vec<Duration> = (0..60)
        .map(|n| {
            let at = Instant::now();
            get(&sb, &service, &ids[n % ids.len()]);
            at.elapsed()
        })
        .collect();
    times.sort();
    let p95 = times[(times.len() * 95) / 100 - 1];
    assert!(p95 < Duration::from_millis(50), "p95 {p95:?}");
    drop(service);
    quiet(&sb);
}
