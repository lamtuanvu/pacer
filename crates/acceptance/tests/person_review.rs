#![allow(clippy::unwrap_used)]
//! A `review: person` step's task is reviewed by the person only (ADR 0011, main #1535). The
//! native `task.review` and `dispatch.review` refuse every other caller, core off and core on
//! (the native review answers the op in both modes unless a policy plugin or an excluded runner
//! forwards it).
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

fn definition() -> Value {
    json!({"id":"person-gate","version":1,"entry":"q","steps":{
        "q":{"type":"human","decision":"must","question":{"text":"Continue?","kind":"yes_no"}},
        "v":{"type":"agent","kind":"debug","code":true,"review":"person","prompt":"Build the variant."},
        "plain":{"type":"agent","kind":"debug","code":true,"prompt":"Build it."},
        "done":{"type":"end"}},
        "edges":[{"from":"q","to":"v"},{"from":"v","to":"plain"},{"from":"plain","to":"done"}]})
}
const REFUSAL: &str = "the person's choice";
const PERSON: &str = "t-20261211-000000-aabb";
const OTHER: &str = "t-20261211-000001-aacc";

const SOURCE: &str = "id: person-gate\nversion: 1\nentry: q\nsteps:\n  q:\n    type: human\n    decision: must\n    question:\n      text: Continue?\n      kind: yes_no\n  v:\n    type: agent\n    kind: debug\n    code: true\n    review: person\n    prompt: Build the variant.\n  plain:\n    type: agent\n    kind: debug\n    code: true\n    prompt: Build it.\n  done:\n    type: end\nedges:\n  - [q, v]\n  - [v, plain]\n  - [plain, done]\n";

/// With the core off the run is a real one parked at its human step (so the service keeps its
/// grants alive); with the core on the Rust workflow tables are seeded in place.
fn fixture(opts: Opts) -> (Sandbox, Service, String) {
    fixture_with(opts, None)
}

const OPEN_STRATEGY: &str = "planner: codex\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n";

fn fixture_with(mut opts: Opts, strategy: Option<&str>) -> (Sandbox, Service, String) {
    if let Some(strategy) = strategy {
        opts.strategy_yaml = Some(strategy.to_owned());
    }
    let live = matches!(opts.mode, pacer_acceptance::Mode::CoreOff);
    let sb = Sandbox::new(opts);
    let service = sb.serve();
    let ctx = pacer_foundation::Ctx::with(
        sb.home(),
        sb.pacer_home(),
        std::collections::HashMap::new(),
        10.0,
    );
    let db = pacer_workflow_run::db::open(&ctx).unwrap();
    let run = if live {
        let added = sb.http(&service, "workflow.add", json!({"source": SOURCE}));
        assert_eq!(added.status, 200, "{}", added.body);
        let started = sb.http(
            &service,
            "run.start",
            json!({"workflow":"person-gate","repo":sb.repo(),"brief":"wait"}),
        );
        assert_eq!(started.status, 200, "{}", started.body);
        started.json()["result"]["id"].as_str().unwrap().to_owned()
    } else {
        db.execute(
            "INSERT INTO workflow_defs(id, version, source, def, added_at, origin, disabled, invalid) VALUES ('person-gate', 1, 's', ?, 1, 'manual', 0, 0)",
            [definition().to_string()],
        )
        .unwrap();
        db.execute("INSERT INTO workflow_runs(id, workflow, version, repo, brief, title, status, loops, rev, created_at, updated_at) VALUES ('run_persongate', 'person-gate', 1, ?, 'b', 't', 'running', '{}', 1, 1, 1)", [sb.repo().display().to_string()]).unwrap();
        "run_persongate".to_owned()
    };
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
    for (id, step) in [(PERSON, "v"), (OTHER, "plain")] {
        store.insert(&json!({"id":id,"rev":1,"state":"done","kind":"debug","title":"review","brief":{"repo":sb.repo(),"goal":"review"},"createdAt":1,"attempts":[],"result":{"status":"done","report":"ok","files":""}}), 1.0).unwrap();
        db.execute("INSERT INTO workflow_steps(run_id,step_id,attempt,branch,task_id,status,started_at,advanced_at) VALUES (?,?,1,'',?,'done',1,1)", rusqlite::params![run, step, id]).unwrap();
    }
    (sb, service, run)
}

fn as_person(sb: &Sandbox, s: &Service, op: &str, p: Value) -> pacer_acceptance::HttpReply {
    let token = "ab".repeat(32);
    std::fs::create_dir_all(sb.pacer_home().join("app")).unwrap();
    std::fs::write(
        sb.pacer_home().join("app/sessions.json"),
        json!([{"hash": format!("{:x}", Sha256::digest(token.as_bytes())), "expiresAt": 4102444800.0}]).to_string(),
    )
    .unwrap();
    sb.http_request(
        s,
        "POST",
        &format!("/v3/ops/{op}"),
        &[
            ("content-type", "application/json"),
            ("x-pacer-session", &token),
        ],
        Some(p.to_string().as_bytes()),
    )
}

fn refused(reply: &pacer_acceptance::HttpReply) -> bool {
    reply.status == 403 && reply.body.contains(REFUSAL)
}

fn run(opts: Opts, stdio: bool) {
    let (mut sb, service, _) = fixture(opts);
    // The owner bearer alone is an unknown local caller, not the person.
    let verdict = json!({"id":PERSON,"verdict":"accept","expect_rev":1});
    let reply = sb.http(&service, "task.review", verdict.clone());
    assert!(refused(&reply), "{} {}", reply.status, reply.body);
    let reply = sb.http(
        &service,
        "dispatch.review",
        json!({"id":PERSON,"accepted":true,"expect_rev":1}),
    );
    assert!(refused(&reply), "{} {}", reply.status, reply.body);
    // An orchestrator turn (its run grant) is refused over stdio. With the core on that
    // credential never reaches the native door, so only the core-off door is exercised.
    if stdio {
        let rpc_env = [("PACER_ROLE", "orchestrator"), ("PACER_RUN_GRANT", "prg_x")];
        for (k, v) in rpc_env {
            sb.set_env(k, v);
        }
        let mut rpc = sb.stdio();
        rpc.call("hello", json!({"protocol":3}));
        let answer = rpc.call("task.review", verdict.clone());
        assert!(answer.to_string().contains("error"), "{answer}");
        assert!(!answer.to_string().contains("accepted"), "{answer}");
        for (k, _) in rpc_env {
            sb.unset_env(k);
        }
    }
    // A step that is not `review: person` is unaffected by the gate.
    let reply = sb.http(
        &service,
        "task.review",
        json!({"id":OTHER,"verdict":"accept","expect_rev":1}),
    );
    assert!(!refused(&reply), "{} {}", reply.status, reply.body);
    // The person (an app session) gets past the gate.
    let reply = as_person(&sb, &service, "task.review", verdict);
    assert!(!refused(&reply), "{} {}", reply.status, reply.body);
}

#[test]
fn only_the_person_reviews_a_person_step_with_the_core_off() {
    run(Opts::core_off(), true);
}

#[test]
fn only_the_person_reviews_a_person_step_with_the_core_on() {
    run(Opts::core_on(), false);
}

#[test]
fn a_run_grant_cannot_stop_or_skip_a_person_reviewed_step_with_the_core_off() {
    let (sb, service, run_id) = fixture(Opts::core_off());
    let db = rusqlite::Connection::open(sb.pacer_home().join("state/tasks.db")).unwrap();
    let token = format!("prg_{}", "e".repeat(64));
    db.execute("INSERT INTO workflow_turns(id, run_id, planner, status, started_at, deadline) VALUES ('person-turn', ?, 'claude-code', 'running', 1, 9.0e15)", [&run_id]).unwrap();
    db.execute("INSERT INTO work_grants(hash,task_id,attempt,expires,kind,conversation_id) VALUES (?,'person-turn',0,9.0e15,'run',?)", rusqlite::params![format!("{:x}", Sha256::digest(token.as_bytes())), run_id]).unwrap();
    let call = |op: &str, p: Value| sb.http_with_token(&service, &token, op, p);
    // The person-reviewed variant: stopping it would reject it for the person.
    let reply = call("task.stop", json!({"id": PERSON, "expect_rev": 1}));
    assert!(refused(&reply), "{} {}", reply.status, reply.body);
    // A rejected or held variant is not the orchestrator's to skip, with or without a branch.
    for p in [
        json!({"id":run_id.as_str(),"step":"v"}),
        json!({"id":run_id.as_str(),"step":"v","branch":""}),
    ] {
        let reply = call("step.skip", p);
        assert!(refused(&reply), "{} {}", reply.status, reply.body);
    }
    // Everything else about the run stays the orchestrator's: another step, another branch,
    // and a task that is not person-reviewed.
    for (op, p) in [
        ("step.skip", json!({"id":run_id.as_str(),"step":"plain"})),
        (
            "step.skip",
            json!({"id":run_id.as_str(),"step":"v","branch":"other"}),
        ),
        ("task.stop", json!({"id": OTHER, "expect_rev": 1})),
    ] {
        let reply = call(op, p);
        assert!(!refused(&reply), "{op}: {} {}", reply.status, reply.body);
    }
}

/// `pacer review` is the person's alone on a `review: person` step (main #1535/#1537): a pipe or a
/// session that is not a terminal is refused with the step's text before anything is recorded; the
/// person at a terminal decides as the human.
#[test]
fn the_cli_review_of_a_person_step_is_the_persons_alone_with_the_core_off() {
    let (mut sb, service, _) = fixture(Opts::core_off());
    sb.set_env("PACER_PORT", &service.port.to_string());
    let piped = sb.cli(&["review", PERSON, "--accept"]);
    assert_eq!(piped.code, 2, "{}", piped.stdout);
    assert!(piped.stderr.contains(REFUSAL), "{}", piped.stderr);
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
    assert!(store.read(PERSON).unwrap().unwrap()["review"].is_null());
    // A planner's session is not the person either, terminal or not.
    sb.set_env("CLAUDECODE", "1");
    let planner = sb.cli_pty(&["review", PERSON, "--accept"], &[]);
    assert_eq!(planner.code, 2, "{}", planner.stdout);
    assert!(
        planner.stderr.contains(REFUSAL) || planner.stdout.contains(REFUSAL),
        "{} {}",
        planner.stdout,
        planner.stderr
    );
    sb.unset_env("CLAUDECODE");
    // The person at a terminal.
    let person = sb.cli_pty(&["review", PERSON, "--reject"], &[]);
    assert_eq!(person.code, 0, "{} {}", person.stdout, person.stderr);
    assert!(
        person.stdout.contains(&format!("{PERSON} reviewed")),
        "{}",
        person.stdout
    );
    assert_eq!(
        store.read(PERSON).unwrap().unwrap()["review"]["accepted"],
        false
    );
    // A task that is not person-reviewed is any caller's, a pipe included.
    let other = sb.cli(&["review", OTHER, "--accept"]);
    assert_eq!(other.code, 0, "{} {}", other.stdout, other.stderr);
}

/// A work grant runs only the canvas commands a design step's prompts use; every other canvas
/// command stays on the scoped-dispatch refusal (`isGrantCanvasCommand`).
#[test]
fn a_work_grant_runs_only_the_canvas_commands_a_design_step_uses() {
    let mut sb = Sandbox::new(Opts::core_off());
    let service = sb.serve();
    sb.set_env("PACER_PORT", &service.port.to_string());
    sb.set_env("PACER_WORK_GRANT", &format!("pwg_{}", "a".repeat(64)));
    for args in [
        vec!["canvas", "close", "p"],
        vec!["canvas", "list"],
        vec!["canvas", "board", "remove", "p", "b"],
        vec!["canvas", "comment", "p", "b", "x"],
        vec!["canvas", "export", "p", "--out", "d"],
        vec!["canvas", "--json", "show", "p"],
    ] {
        let out = sb.cli(&args);
        assert_eq!(out.code, 2, "{args:?}: {}", out.stdout);
        assert_eq!(
            out.stderr.trim(),
            "pacer: work grants only allow scoped dispatch commands",
            "{args:?}"
        );
    }
    // The allowed ones pass the gate: the service, not the CLI, judges the (unknown) grant.
    for args in [
        vec!["canvas", "boards", "p"],
        vec!["canvas", "board", "get", "p", "b"],
        vec!["canvas", "findings", "p"],
        vec!["canvas", "wait", "p", "--lease", "l"],
    ] {
        let out = sb.cli(&args);
        assert!(
            !out.stderr.contains("work grants only allow"),
            "{args:?}: {}",
            out.stderr
        );
    }
}

/// With no service the CLI reviews in process, as the TypeScript CLI did: a pipe, a planner
/// session and an orchestrator run grant are refused with the step's text and exit 2; the person
/// at a terminal and any other task go through.
#[test]
fn the_cli_review_without_a_service_refuses_with_exit_two_and_reviews_in_process() {
    let (mut sb, service, _) = fixture(Opts::core_off());
    drop(service);
    let piped = sb.cli(&["review", PERSON, "--accept"]);
    assert_eq!(piped.code, 2, "{} {}", piped.stdout, piped.stderr);
    assert!(piped.stderr.contains(REFUSAL), "{}", piped.stderr);
    sb.set_env("CLAUDECODE", "1");
    let planner = sb.cli_pty(&["review", PERSON, "--accept"], &[]);
    assert_eq!(planner.code, 2, "{} {}", planner.stdout, planner.stderr);
    assert!(planner.stderr.contains(REFUSAL) || planner.stdout.contains(REFUSAL));
    sb.unset_env("CLAUDECODE");
    sb.set_env("PACER_ROLE", "orchestrator");
    sb.set_env("PACER_RUN_GRANT", "prg_x");
    let orchestrator = sb.cli(&["review", PERSON, "--accept"]);
    assert_eq!(orchestrator.code, 2, "{}", orchestrator.stderr);
    sb.unset_env("PACER_ROLE");
    sb.unset_env("PACER_RUN_GRANT");
    let other = sb.cli(&["review", OTHER, "--accept"]);
    assert_eq!(other.code, 0, "{} {}", other.stdout, other.stderr);
    assert!(
        other.stdout.contains(&format!("{OTHER} reviewed")),
        "{}",
        other.stdout
    );
    let person = sb.cli_pty(&["review", PERSON, "--reject"], &[]);
    assert_eq!(person.code, 0, "{} {}", person.stdout, person.stderr);
    assert!(
        person.stdout.contains(&format!("{PERSON} reviewed")),
        "{}",
        person.stdout
    );
}

fn closed() -> String {
    format!("{OPEN_STRATEGY}plugins:\n  policy:\n    mode: closed\n")
}

fn stored_task(sb: &Sandbox, id: &str) -> Value {
    pacer_store::TaskStore::open(sb.pacer_home())
        .unwrap()
        .read(id)
        .unwrap()
        .unwrap()
}

/// Policy is never skipped (API-5): a closed policy no plugin can answer refuses every verdict
/// from the in-process CLI, core off and core on, and nothing is recorded.
fn closed_policy_without_a_service(opts: Opts) {
    let (mut sb, service, _) = fixture_with(opts, Some(&closed()));
    drop(service);
    for verdict in ["--accept", "--reject"] {
        let out = sb.cli(&["review", OTHER, verdict]);
        assert_ne!(out.code, 0, "{verdict}: {} {}", out.stdout, out.stderr);
        assert!(out.stdout.is_empty(), "{}", out.stdout);
        assert!(
            out.stderr.contains("no service answers"),
            "{verdict}: {}",
            out.stderr
        );
        assert!(stored_task(&sb, OTHER)["review"].is_null(), "{verdict}");
    }
    // A person at a terminal gets no way around it either.
    let person = sb.cli_pty(&["review", OTHER, "--accept"], &[]);
    assert_ne!(person.code, 0, "{} {}", person.stdout, person.stderr);
    assert!(stored_task(&sb, OTHER)["review"].is_null());
    sb.set_env("PACER_CORE", "off");
    let off = sb.cli(&["review", OTHER, "--accept"]);
    assert_ne!(off.code, 0, "{}", off.stderr);
    assert!(stored_task(&sb, OTHER)["review"].is_null());
}

#[test]
fn a_closed_policy_refuses_the_cli_review_without_a_service_with_the_core_off() {
    closed_policy_without_a_service(Opts::core_off());
}

#[test]
fn a_closed_policy_refuses_the_cli_review_without_a_service_with_the_core_on() {
    closed_policy_without_a_service(Opts::core_on());
}

#[test]
fn an_open_policy_reviews_in_process_and_a_send_back_is_only_queued() {
    for opts in [Opts::core_off(), Opts::core_on()] {
        let (sb, service, _) = fixture_with(opts, Some(OPEN_STRATEGY));
        drop(service);
        let accepted = sb.cli(&["review", PERSON, "--accept"]);
        assert_eq!(accepted.code, 2, "{}", accepted.stderr);
        let sent = sb.cli(&["review", OTHER, "--retry-on", "claude-code"]);
        assert_eq!(sent.code, 0, "{} {}", sent.stdout, sent.stderr);
        let task = stored_task(&sb, OTHER);
        assert_eq!(task["review"]["accepted"], false, "{task}");
        let retry = stored_task(&sb, task["retriedBy"].as_str().unwrap());
        assert_eq!(retry["state"], "queued", "{retry}");
        assert_eq!(retry["retryOf"], OTHER, "{retry}");
    }
}
