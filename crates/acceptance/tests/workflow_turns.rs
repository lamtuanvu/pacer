#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Durable turn scheduling through the core-off service, injected clock and a PATH
//! planner stub. Every service and its process group is owned by the harness.
use pacer_acceptance::{
    Opts, Sandbox, Service,
    stubs::claude::{Act, Scenario},
};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{fs, time::Duration};
const WAIT: Duration = Duration::from_secs(40);
fn setup(delay: u64) -> Sandbox {
    let sb=Sandbox::new(Opts {strategy_yaml:Some("planner: claude-code\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n".into()),..Opts::core_off()});
    fs::write(sb.pacer_home().join(".test-launch-real"), "").unwrap();
    fs::write(sb.home().join(".claude.json"), r#"{"oauthAccount":{}}"#).unwrap();
    for name in [
        "launchctl",
        "systemctl",
        "codex",
        "opencode",
        "grok",
        "cursor",
    ] {
        sb.stub_script(name, "#!/bin/sh\nexit 97\n");
    }
    let scenario = Scenario {
        turns: vec![vec![
            Act::Sleep(delay),
            Act::error("fixture planner failure"),
        ]],
        ..Scenario::default()
    };
    let path = sb.scratch("scenario").join("scenario.json");
    fs::write(&path, scenario.to_json().to_string()).unwrap();
    sb.stub("claude-probe", pacer_acceptance::Recipe::Ok);
    sb.stub_script("claude",&format!("#!/bin/sh\nif [ -n \"$PACER_CANARY_MARKER\" ]; then exec '{1}' \"$@\"; fi\ncase \"$*\" in *--version*) exec '{1}' \"$@\" ;; esac\ncase \"$*\" in\n *stream-json*) PACER_STUB_CLAUDE_SCENARIO='{}' exec '{}' \"$@\" ;;\n *) exec \"$(dirname \"$0\")/claude-probe\" \"$@\" ;;\nesac\n",path.display(),env!("CARGO_BIN_EXE_pacer-stub-claude")));
    sb
}
fn ok(sb: &Sandbox, s: &Service, op: &str, p: Value) -> Value {
    let r = sb.http(s, op, p);
    assert_eq!(r.status, 200, "{op}: {}", r.body);
    r.json()["result"].clone()
}
fn run(sb: &Sandbox, s: &Service) -> String {
    let source = "id: turns\nversion: 1\nentry: q\nsteps:\n  q:\n    type: human\n    decision: must\n    question:\n      text: Wait?\n      kind: yes_no\n  done:\n    type: end\nedges:\n  - [q, done]\n";
    ok(sb, s, "workflow.add", json!({"source":source}));
    ok(
        sb,
        s,
        "run.start",
        json!({"workflow":"turns","repo":sb.repo(),"brief":"turn fixture"}),
    )["id"]
        .as_str()
        .unwrap()
        .into()
}
fn conn(sb: &Sandbox) -> Connection {
    let db = Connection::open(sb.pacer_home().join("state/tasks.db")).unwrap();
    db.busy_timeout(Duration::from_secs(5)).unwrap();
    db
}
fn count(db: &Connection, sql: &str, run: &str) -> i64 {
    db.query_row(sql, [run], |r| r.get(0)).unwrap()
}
fn fail(db: &Connection, run: &str, step: &str) {
    db.execute("INSERT INTO workflow_steps(run_id,step_id,attempt,branch,status,started_at,advanced_at,error) VALUES (?,?,1,'','failed',1,2,'fixture failure')",params![run,step]).unwrap();
}
#[test]
fn lost_wake_scan_and_failure_during_turn_wait_for_next_turn() {
    let sb = setup(5000);
    let service = sb.serve();
    let certified = sb.certify(&service, "claude-code");
    assert_eq!(
        certified.code, 0,
        "{}{}",
        certified.stdout, certified.stderr
    );
    let run = run(&sb, &service);
    let db = conn(&sb);
    // No wake row: the service's needs-orchestrator scan must discover this failure.
    fail(&db, &run, "a");
    assert!(sb.wait_until(WAIT, || count(
        &db,
        "SELECT COUNT(*) FROM workflow_turns WHERE run_id=? AND status='running'",
        &run
    ) == 1));
    fail(&db, &run, "b");
    // Reproduce the ordinary failure enqueue, while the first turn owns a's wake.
    db.execute("INSERT INTO workflow_wakeups(run_id,cause,ref,created_at,by_person) VALUES (?,'step_failed',?,1,0)",params![run,format!("{run}/b#1")]).unwrap();
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM workflow_turns WHERE run_id=?",
            &run
        ),
        1
    );
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM workflow_wakeups WHERE run_id=? AND turn_id IS NULL AND done_at IS NULL",
            &run
        ),
        1
    );
    assert!(sb.wait_until(WAIT, || count(
        &db,
        "SELECT COUNT(*) FROM workflow_turns WHERE run_id=? AND status='failed'",
        &run
    ) == 1));
    sb.advance_clock(61.0);
    assert!(sb.wait_until(WAIT, || count(
        &db,
        "SELECT COUNT(*) FROM workflow_turns WHERE run_id=?",
        &run
    ) == 2));
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM workflow_turns WHERE run_id=? AND status IN ('starting','running')",
            &run
        ),
        1
    );
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM workflow_wakeups WHERE run_id=? AND turn_id=(SELECT id FROM workflow_turns WHERE run_id=workflow_wakeups.run_id ORDER BY seq DESC LIMIT 1)",
            &run
        ),
        2
    );
}
#[test]
fn three_failed_planners_block_and_person_retry_starts_once() {
    let sb = setup(10);
    let service = sb.serve();
    let certified = sb.certify(&service, "claude-code");
    assert_eq!(
        certified.code, 0,
        "{}{}",
        certified.stdout, certified.stderr
    );
    let run = run(&sb, &service);
    let db = conn(&sb);
    fail(&db, &run, "a");
    for i in 1..=3 {
        assert!(sb.wait_until(WAIT, || count(
            &db,
            "SELECT COUNT(*) FROM workflow_turns WHERE run_id=? AND status='failed'",
            &run
        ) == i));
        if i < 3 {
            sb.advance_clock(if i == 1 { 61.0 } else { 301.0 });
        }
    }
    assert_eq!(
        count(
            &db,
            "SELECT orchestrator_state='blocked' FROM workflow_runs WHERE id=?",
            &run
        ),
        1
    );
    let current = ok(&sb, &service, "run.get", json!({"id":run}));
    let rev = current["run"]["rev"].as_i64().unwrap();
    assert_eq!(
        sb.http(
            &service,
            "run.retry_orchestrator",
            json!({"id":run,"expect_rev":rev-1})
        )
        .status,
        409
    );
    ok(
        &sb,
        &service,
        "run.retry_orchestrator",
        json!({"id":run,"expect_rev":rev}),
    );
    assert!(sb.wait_until(WAIT, || count(
        &db,
        "SELECT COUNT(*) FROM workflow_turns WHERE run_id=?",
        &run
    ) == 4));
    assert!(sb.wait_until(WAIT, || count(
        &db,
        "SELECT COUNT(*) FROM workflow_turns WHERE run_id=? AND status='failed'",
        &run
    ) == 4));
    assert_eq!(
        count(
            &db,
            "SELECT MAX(failures) FROM workflow_turns WHERE run_id=?",
            &run
        ),
        1
    );
}
#[test]
fn starting_orphan_restart_twice_refunds_once() {
    let sb = setup(10);
    let service = sb.serve();
    let certified = sb.certify(&service, "claude-code");
    assert_eq!(
        certified.code, 0,
        "{}{}",
        certified.stdout, certified.stderr
    );
    let run = run(&sb, &service);
    let db = conn(&sb);
    drop(service);
    db.execute("UPDATE workflow_runs SET spent='{\"orchestrator_turns\":1,\"message_turns\":0}' WHERE id=?",[&run]).unwrap();
    db.execute("INSERT INTO workflow_turns(id,run_id,planner,status,started_at,deadline) VALUES ('orphan',?,'claude-code','starting',1,9e15)",[&run]).unwrap();
    db.execute("INSERT INTO workflow_wakeups(run_id,cause,ref,created_at,turn_id,by_person) VALUES (?,'message','orphan',1,'orphan',0)",[&run]).unwrap();
    for _ in 0..2 {
        let service = sb.serve();
        let certified = sb.certify(&service, "claude-code");
        assert_eq!(
            certified.code, 0,
            "{}{}",
            certified.stdout, certified.stderr
        );
        assert!(sb.wait_until(WAIT, || count(
            &db,
            "SELECT COUNT(*) FROM workflow_turns WHERE run_id=? AND status='failed'",
            &run
        ) == 1));
        assert_eq!(
            count(
                &db,
                "SELECT json_extract(spent,'$.orchestrator_turns') FROM workflow_runs WHERE id=?",
                &run
            ),
            0
        );
        assert_eq!(
            count(
                &db,
                "SELECT COUNT(*) FROM workflow_wakeups WHERE run_id=? AND turn_id IS NULL AND done_at IS NULL",
                &run
            ),
            1
        );
        drop(service);
    }
}

#[test]
fn concurrent_failure_wakes_start_one_service_turn() {
    let sb = setup(5000);
    let service = sb.serve();
    let certified = sb.certify(&service, "claude-code");
    assert_eq!(
        certified.code, 0,
        "{}{}",
        certified.stdout, certified.stderr
    );
    let run = run(&sb, &service);
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let threads:Vec<_>=(0..2).map(|i| {
        let path=sb.pacer_home().join("state/tasks.db");let run=run.clone();let barrier=barrier.clone();
        std::thread::spawn(move|| {
            let db=Connection::open(path).unwrap();db.busy_timeout(Duration::from_secs(5)).unwrap();
            barrier.wait();
            db.execute("INSERT INTO workflow_wakeups(run_id,cause,ref,created_at,by_person) VALUES (?,'message',?,1,0)",params![run,format!("thread-{i}")]).unwrap();
        })
    }).collect();
    for t in threads {
        t.join().unwrap();
    }
    let db = conn(&sb);
    assert!(sb.wait_until(WAIT, || count(
        &db,
        "SELECT COUNT(*) FROM workflow_turns WHERE run_id=? AND status='running'",
        &run
    ) == 1));
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM workflow_turns WHERE run_id=?",
            &run
        ),
        1
    );
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM workflow_wakeups WHERE run_id=? AND turn_id IS NOT NULL",
            &run
        ),
        2
    );
}

#[test]
fn budget_questions_are_stable_and_current_revision_raise_unblocks() {
    let sb = setup(5000);
    let service = sb.serve();
    let certified = sb.certify(&service, "claude-code");
    assert_eq!(
        certified.code, 0,
        "{}{}",
        certified.stdout, certified.stderr
    );
    let run = run(&sb, &service);
    let db = conn(&sb);
    // Seed the first 47 successful turns; the next turn crosses the 80% bound.
    db.execute("UPDATE workflow_runs SET spent='{\"orchestrator_turns\":47,\"message_turns\":0}' WHERE id=?",[&run]).unwrap();
    fail(&db, &run, "budget");
    assert!(sb.wait_until(WAIT, || count(
        &db,
        "SELECT json_extract(spent,'$.orchestrator_turns') FROM workflow_runs WHERE id=?",
        &run
    ) == 48));
    let items = |id: &str| -> Vec<Value> {
        ok(&sb, &service, "snapshot.get", json!({}))["snapshot"]["attention"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|i| i["id"] == id)
            .cloned()
            .collect()
    };
    let warning_id = format!("budget_warn:{run}");
    let warning = items(&warning_id);
    assert_eq!(warning.len(), 1);
    assert_eq!(warning[0]["detail"], "Used 48 of 60 planning steps.");
    assert_eq!(warning[0]["severity"], "problem");
    assert_eq!(items(&warning_id)[0]["since"], warning[0]["since"]);
    assert!(sb.wait_until(WAIT, || count(
        &db,
        "SELECT COUNT(*) FROM workflow_turns WHERE run_id=? AND status='running'",
        &run
    ) == 1));
    // Settle a successful final allowed turn through the service's W6 lifecycle.
    // The seed models 59 preceding turns without spending real agents.
    db.execute(
        "UPDATE workflow_runs SET spent=json_set(spent,'$.orchestrator_turns',60) WHERE id=?",
        [&run],
    )
    .unwrap();
    db.execute("UPDATE tasks SET state='done',record=json_set(record,'$.state','done') WHERE id=(SELECT task_id FROM workflow_turns WHERE run_id=? AND status='running')",[&run]).unwrap();
    assert!(sb.wait_until(WAIT, || count(
        &db,
        "SELECT orchestrator_state='blocked' FROM workflow_runs WHERE id=?",
        &run
    ) == 1));
    let spent_id = format!("budget_spent:{run}");
    let question = items(&spent_id);
    assert_eq!(question.len(), 1);
    assert_eq!(question[0]["kind"], "question");
    assert_eq!(question[0]["severity"], "decide");
    assert_eq!(question[0]["detail"], "Add 20 planning steps.");
    assert_eq!(question[0]["actions"][0]["op"], "run.set_budget");
    assert_eq!(question[0]["actions"][1]["op"], "run.stop");
    assert!(items(&warning_id).is_empty());
    assert_eq!(items(&spent_id)[0]["since"], question[0]["since"]);
    let current = ok(&sb, &service, "run.get", json!({"id":run}));
    let rev = current["run"]["rev"].as_i64().unwrap();
    assert_eq!(
        sb.http(
            &service,
            "run.set_budget",
            json!({"id":run,"expect_rev":rev-1,"orchestrator_turns":80})
        )
        .status,
        409
    );
    let raised = ok(
        &sb,
        &service,
        "run.set_budget",
        json!({"id":run,"expect_rev":rev,"orchestrator_turns":80}),
    );
    assert_eq!(raised["orchestrator"]["state"], "idle");
    assert!(items(&spent_id).is_empty());
}

#[test]
fn pacing_and_person_pauses_survive_mode_changes() {
    let sb = setup(5000);
    let service = sb.serve();
    let certified = sb.certify(&service, "claude-code");
    assert_eq!(
        certified.code, 0,
        "{}{}",
        certified.stdout, certified.stderr
    );
    let run = run(&sb, &service);
    let db = conn(&sb);
    db.execute(
        "UPDATE workflow_runs SET priority='background' WHERE id=?",
        [&run],
    )
    .unwrap();
    let hold = sb.pacer_home().join("state/mode-hold.json");
    fs::write(&hold, json!({"mode":"strict","until":9e15}).to_string()).unwrap();
    assert!(sb.wait_until(WAIT, || count(
        &db,
        "SELECT COALESCE(paused_reason='pacing: strict',0) FROM workflow_runs WHERE id=?",
        &run
    ) == 1));
    fs::write(&hold, json!({"mode":"normal","until":9e15}).to_string()).unwrap();
    assert!(sb.wait_until(WAIT, || count(
        &db,
        "SELECT paused_reason IS NULL FROM workflow_runs WHERE id=?",
        &run
    ) == 1));
    let current = ok(&sb, &service, "run.get", json!({"id":run}));
    let paused = ok(
        &sb,
        &service,
        "run.pause",
        json!({"id":run,"expect_rev":current["run"]["rev"]}),
    );
    assert_eq!(paused["pausedReason"], "person");
    fs::write(&hold, json!({"mode":"emergency","until":9e15}).to_string()).unwrap();
    sb.advance_clock(2.0);
    assert_eq!(
        ok(&sb, &service, "run.get", json!({"id":run}))["run"]["pausedReason"],
        "person"
    );
    let resumed = ok(
        &sb,
        &service,
        "run.resume",
        json!({"id":run,"expect_rev":paused["rev"]}),
    );
    assert_eq!(resumed["pausedReason"], "pacing: emergency");
    fs::write(&hold, json!({"mode":"relaxed","until":9e15}).to_string()).unwrap();
    assert!(sb.wait_until(WAIT, || count(
        &db,
        "SELECT paused_reason IS NULL FROM workflow_runs WHERE id=?",
        &run
    ) == 1));
    db.execute(
        "UPDATE workflow_runs SET priority='normal' WHERE id=?",
        [&run],
    )
    .unwrap();
    fs::write(&hold, json!({"mode":"emergency","until":9e15}).to_string()).unwrap();
    assert!(sb.wait_until(WAIT, || count(
        &db,
        "SELECT COALESCE(paused_reason='pacing: emergency',0) FROM workflow_runs WHERE id=?",
        &run
    ) == 1));
}

#[test]
fn planner_limit_holds_until_reset_and_never_tries_another_runner() {
    let sb = setup(5000);
    let service = sb.serve();
    let certified = sb.certify(&service, "claude-code");
    assert_eq!(
        certified.code, 0,
        "{}{}",
        certified.stdout, certified.stderr
    );
    let run = run(&sb, &service);
    let db = conn(&sb);
    let reset = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
        + 3600.0;
    fs::write(
        sb.pacer_home().join("exhausted.json"),
        json!({"claude-code":reset}).to_string(),
    )
    .unwrap();
    fail(&db, &run, "limit");
    assert!(sb.wait_until(WAIT, || count(
        &db,
        "SELECT COALESCE(reason LIKE 'planner at limit until %',0) FROM workflow_runs WHERE id=?",
        &run
    ) == 1));
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM workflow_turns WHERE run_id=?",
            &run
        ),
        0
    );
    let next: f64 = db
        .query_row(
            "SELECT next_wake_at FROM workflow_runs WHERE id=?",
            [&run],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(next, reset);
    sb.advance_clock(3500.0);
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM workflow_turns WHERE run_id=?",
            &run
        ),
        0
    );
    sb.advance_clock(101.0);
    assert!(sb.wait_until(WAIT, || count(
        &db,
        "SELECT COUNT(*) FROM workflow_turns WHERE run_id=? AND status='running'",
        &run
    ) == 1));
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM workflow_turns WHERE run_id=? AND planner!='claude-code'",
            &run
        ),
        0
    );
}

#[test]
fn run_controls_queue_switch_and_seen_summary_round_trip() {
    use sha2::{Digest, Sha256};
    let sb = setup(15000);
    sb.stub_script("cursor-agent", "#!/bin/sh\nexit 97\n");
    let service = sb.serve();
    let certified = sb.certify(&service, "claude-code");
    assert_eq!(
        certified.code, 0,
        "{}{}",
        certified.stdout, certified.stderr
    );
    let run = run(&sb, &service);
    let db = conn(&sb);
    let current = ok(&sb, &service, "run.get", json!({"id":run}));
    let updated = ok(
        &sb,
        &service,
        "run.set_priority",
        json!({"id":run,"expect_rev":current["run"]["rev"],"priority":"urgent"}),
    );
    assert_eq!(updated["priority"], "urgent");
    let updated = ok(
        &sb,
        &service,
        "run.set_auto",
        json!({"id":run,"expect_rev":updated["rev"],"auto":true,"strict_steps":["q"]}),
    );
    assert_eq!(updated["auto"], true);
    assert_eq!(updated["strictSteps"], json!(["q"]));
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM workflow_questions WHERE run_id=? AND answerer='person' AND status='open'",
            &run
        ),
        1
    );
    ok(&sb, &service, "run.seen", json!({"id":run}));
    ok(&sb, &service, "run.seen", json!({"id":run}));
    assert!(sb.wait_until(WAIT, || count(
        &db,
        "SELECT COUNT(*) FROM workflow_turns WHERE run_id=? AND status='running'",
        &run
    ) == 1));
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM workflow_wakeups WHERE run_id=? AND cause='returned'",
            &run
        ),
        1
    );
    let turn: String = db
        .query_row(
            "SELECT id FROM workflow_turns WHERE run_id=? AND status='running'",
            [&run],
            |r| r.get(0),
        )
        .unwrap();
    let token = format!("prg_{}", "ab".repeat(32));
    db.execute("INSERT INTO work_grants(hash,task_id,attempt,expires,kind,conversation_id) VALUES (?,?,0,9e15,'run',?)",params![format!("{:x}",Sha256::digest(token.as_bytes())),turn,run]).unwrap();
    let response=sb.http_with_token(&service,&token,"run.decide",json!({"id":run,"kind":"summary","summary":"  Since you last looked: planning continued.  "}));
    assert_eq!(response.status, 200, "{}", response.body);
    assert_eq!(
        response.json()["result"]["summary"],
        "Since you last looked: planning continued."
    );
    assert_eq!(
        sb.http_with_token(
            &service,
            &token,
            "run.decide",
            json!({"id":run,"kind":"summary","summary":"🙂".repeat(1025)})
        )
        .status,
        400
    );
    assert_eq!(
        sb.http_with_token(&service, &token, "run.seen", json!({"id":run}))
            .status,
        403
    );
    ok(&sb, &service, "run.seen", json!({"id":run}));
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM workflow_wakeups WHERE run_id=? AND cause='returned'",
            &run
        ),
        1
    );
    let current = ok(&sb, &service, "run.get", json!({"id":run}));
    let updated = ok(
        &sb,
        &service,
        "run.set_planner",
        json!({"id":run,"expect_rev":current["run"]["rev"],"planner":"cursor"}),
    );
    assert_eq!(updated["pendingPlanner"], "cursor");
    let old: String = db
        .query_row(
            "SELECT planner FROM workflow_turns WHERE id=?",
            [&turn],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(old, "claude-code");
    db.execute("UPDATE tasks SET state='done',record=json_set(record,'$.state','done') WHERE id=(SELECT task_id FROM workflow_turns WHERE id=?)",[&turn]).unwrap();
    db.execute("INSERT INTO workflow_wakeups(run_id,cause,ref,created_at,by_person) VALUES (?,'message','next-planner',1,1)",[&run]).unwrap();
    assert!(sb.wait_until(WAIT, || count(
        &db,
        "SELECT COUNT(*) FROM workflow_turns WHERE run_id=? AND planner='cursor'",
        &run
    ) == 1));
}
