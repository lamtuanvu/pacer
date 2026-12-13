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
    sb.stub_script("claude",&format!("#!/bin/sh\ncase \"$*\" in\n *stream-json*) PACER_STUB_CLAUDE_SCENARIO='{}' exec '{}' \"$@\" ;;\n *) exec \"$(dirname \"$0\")/claude-probe\" \"$@\" ;;\nesac\n",path.display(),env!("CARGO_BIN_EXE_pacer-stub-claude")));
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
    let run = run(&sb, &service);
    let db = conn(&sb);
    drop(service);
    db.execute("UPDATE workflow_runs SET spent='{\"orchestrator_turns\":1,\"message_turns\":0}' WHERE id=?",[&run]).unwrap();
    db.execute("INSERT INTO workflow_turns(id,run_id,planner,status,started_at,deadline) VALUES ('orphan',?,'claude-code','starting',1,9e15)",[&run]).unwrap();
    db.execute("INSERT INTO workflow_wakeups(run_id,cause,ref,created_at,turn_id,by_person) VALUES (?,'message','orphan',1,'orphan',0)",[&run]).unwrap();
    for _ in 0..2 {
        let service = sb.serve();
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
