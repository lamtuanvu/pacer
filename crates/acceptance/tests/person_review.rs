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

fn fixture(opts: Opts) -> (Sandbox, Service) {
    let sb = Sandbox::new(opts);
    let service = sb.serve();
    // The workflow tables are the Rust engine's; seed a run in `state/tasks.db` without starting one.
    let ctx = pacer_foundation::Ctx::with(
        sb.home(),
        sb.pacer_home(),
        std::collections::HashMap::new(),
        10.0,
    );
    let db = pacer_workflow_run::db::open(&ctx).unwrap();
    db.execute(
        "INSERT INTO workflow_defs(id, version, source, def, added_at, origin, disabled, invalid) VALUES ('person-gate', 1, 's', ?, 1, 'manual', 0, 0)",
        [definition().to_string()],
    )
    .unwrap();
    db.execute("INSERT INTO workflow_runs(id, workflow, version, repo, brief, title, status, loops, rev, created_at, updated_at) VALUES ('run_persongate', 'person-gate', 1, ?, 'b', 't', 'running', '{}', 1, 1, 1)", [sb.repo().display().to_string()]).unwrap();
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
    for (id, step) in [(PERSON, "v"), (OTHER, "plain")] {
        store.insert(&json!({"id":id,"rev":1,"state":"done","kind":"debug","brief":{"repo":sb.repo(),"goal":"review"},"createdAt":1,"attempts":[],"result":{"status":"done","report":"ok","files":""}}), 1.0).unwrap();
        db.execute("INSERT INTO workflow_steps(run_id,step_id,attempt,branch,task_id,status,started_at,advanced_at) VALUES ('run_persongate',?,1,'',?,'done',1,1)", rusqlite::params![step, id]).unwrap();
    }
    (sb, service)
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
    let (mut sb, service) = fixture(opts);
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
