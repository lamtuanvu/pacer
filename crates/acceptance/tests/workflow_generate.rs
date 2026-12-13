#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used)]
//! S6.W4: native graph limits, approval, generated human gates and re-plan. Every process
//! belongs to the sandbox; the only agent is the stub Claude protocol child.
use pacer_acceptance::stubs::claude::{Act, Scenario};
use pacer_acceptance::{Opts, Sandbox, Service};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs, time::Duration};

fn ok(sb: &Sandbox, s: &Service, op: &str, p: Value) -> Value {
    let r = sb.http(s, op, p);
    assert_eq!(r.status, 200, "{op}: {}", r.body);
    r.json()["result"].clone()
}
fn get(sb: &Sandbox, s: &Service, id: &str) -> Value {
    ok(sb, s, "run.get", json!({"id":id}))
}
fn row(v: &Value, id: &str) -> Value {
    v["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["stepId"] == id)
        .unwrap()
        .clone()
}
fn conn(sb: &Sandbox) -> Connection {
    let db = Connection::open(sb.pacer_home().join("state/tasks.db")).unwrap();
    db.busy_timeout(Duration::from_secs(5)).unwrap();
    db
}
fn setup() -> Sandbox {
    let sb = Sandbox::new(Opts::core_off());
    fs::create_dir_all(sb.pacer_home()).unwrap();
    fs::write(sb.pacer_home().join(".test-launch-real"), "").unwrap();
    fs::write(sb.pacer_home().join("strategy.yaml"),"planner: codex\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n").unwrap();
    fs::write(sb.home().join(".claude.json"), r#"{"oauthAccount":{}}"#).unwrap();
    let dir = sb.scratch("stub");
    let scenario = Scenario {
        turns: vec![vec![Act::text("done"), Act::ok("done")]],
        ..Default::default()
    };
    fs::write(dir.join("scenario.json"), scenario.to_json().to_string()).unwrap();
    sb.stub("claude-probe", pacer_acceptance::Recipe::Ok);
    sb.stub_script("claude",&format!("#!/bin/sh\ncase \"$*\" in *stream-json*) PACER_STUB_CLAUDE_SCENARIO='{}' exec '{}' \"$@\" ;; *) exec \"$(dirname \"$0\")/claude-probe\" \"$@\" ;; esac\n",dir.join("scenario.json").display(),env!("CARGO_BIN_EXE_pacer-stub-claude")));
    for tool in ["launchctl", "systemctl", "gh", "ssh", "security"] {
        sb.stub_script(tool, "#!/bin/sh\nexit 97\n");
    }
    sb
}
fn start(
    sb: &Sandbox,
    s: &Service,
    approval: Option<&str>,
    policy: Option<Value>,
    limits: Value,
) -> (String, String) {
    let mut step = json!({"type":"generate","prompt":"Plan","limits":limits,"retries":2});
    if let Some(a) = approval {
        step["approval"] = json!(a);
    }
    let mut def = json!({"id":"parent","version":1,"steps":{"plan":step,"done":{"type":"end"}},"edges":[["plan","done"]]});
    if let Some(p) = policy {
        def["policy"] = json!({"replan":p});
    }
    ok(sb, s, "workflow.add", json!({"source":def.to_string()}));
    let run = ok(
        sb,
        s,
        "run.start",
        json!({"workflow":"parent","repo":sb.repo(),"brief":"generate a plan"}),
    );
    let id = run["id"].as_str().unwrap().to_owned();
    let token = format!("prg_{}", "ab".repeat(32));
    let db = conn(sb);
    db.execute("INSERT INTO workflow_turns(id,run_id,planner,status,started_at,deadline) VALUES ('gen-turn',?,'claude-code','running',1,9e15)",[&id]).unwrap();
    db.execute("INSERT INTO work_grants(hash,task_id,attempt,expires,kind,conversation_id) VALUES (?,'gen-turn',0,9e15,'run',?)",params![hex::encode(Sha256::digest(token.as_bytes())),id]).unwrap();
    (id, token)
}
fn submit(sb: &Sandbox, s: &Service, token: &str, id: &str, source: Value) -> Value {
    let r = sb.http_with_token(
        s,
        token,
        "run.submit_graph",
        json!({"id":id,"step":"plan","source":source}),
    );
    assert_eq!(r.status, 200, "{}", r.body);
    r.json()["result"].clone()
}
fn limits() -> Value {
    json!({"step_types":["agent","human","fanout"],"max_steps":8})
}
fn human() -> Value {
    json!({"id":"child","version":1,"steps":{"q":{"type":"human","decision":"auto","question":{"text":"Proceed?","kind":"yes_no"}},"done":{"type":"end"}},"edges":[["q","done"]]})
}
fn answer(sb: &Sandbox, s: &Service, id: &str, step: &str, answer: &str) {
    let rev = get(sb, s, id)["run"]["rev"].clone();
    ok(
        sb,
        s,
        "run.answer",
        json!({"id":id,"step":step,"answer":answer,"expect_rev":rev}),
    );
}
#[test]
fn all_limits_are_reported_and_invalid_submissions_exhaust_retries() {
    let sb = setup();
    let s = sb.serve();
    let (id, token) = start(
        &sb,
        &s,
        None,
        None,
        json!({"step_types":["human"],"max_steps":1,"max_depth":1,"kinds":["docs"],"require_after":{"feature":"reviewer"},"require_last":{"kind":"tests"}}),
    );
    let graph = json!({"id":"bad","version":1,"steps":{"a":{"type":"agent","kind":"feature","prompt":"a"},"b":{"type":"agent","kind":"feature","prompt":"b"},"done":{"type":"end"}},"edges":[["a","b"],["b","done"]]});
    for _ in 0..3 {
        let reply = submit(&sb, &s, &token, &id, graph.clone());
        assert_eq!(reply["ok"], false);
        for limit in [
            "max_steps",
            "step_types",
            "limits.kinds",
            "require_after",
            "require_last",
        ] {
            assert!(reply["errors"].to_string().contains(limit), "{reply}");
        }
    }
    assert_eq!(row(&get(&sb, &s, &id), "plan")["status"], "failed");
    assert!(!sb.marker_present());
}
#[test]
fn must_approval_revises_then_starts_a_forced_must_human_child() {
    let sb = setup();
    let s = sb.serve();
    let (id, token) = start(&sb, &s, Some("must"), None, limits());
    let person = sb.http(
        &s,
        "run.submit_graph",
        json!({"id":id,"step":"plan","source":human()}),
    );
    assert_ne!(person.status, 200);
    assert_eq!(submit(&sb, &s, &token, &id, human())["version"], 1);
    let first = get(&sb, &s, &id);
    assert!(row(&first, "plan")["result"].get("childRunId").is_none());
    assert_eq!(
        first["pendingApproval"]["graph"]["steps"]["q"]["decision"],
        "must"
    );
    let denied = sb.http_with_token(
        &s,
        &token,
        "run.decide",
        json!({"id":id,"step":"plan","choice":"approve","reason":"yes"}),
    );
    assert_eq!(denied.status, 403, "{}", denied.body);
    answer(&sb, &s, &id, "plan", "revise: smaller");
    assert_eq!(submit(&sb, &s, &token, &id, human())["version"], 2);
    answer(&sb, &s, &id, "plan", "approve");
    let child = row(&get(&sb, &s, &id), "plan")["result"]["childRunId"]
        .as_str()
        .unwrap()
        .to_owned();
    answer(&sb, &s, &child, "q", "yes");
    assert_eq!(get(&sb, &s, &id)["run"]["status"], "done");
    assert!(!sb.marker_present());
}
#[test]
fn auto_approval_requires_root_auto_and_an_unexpired_own_run_grant() {
    let sb = setup();
    let s = sb.serve();
    let (id, token) = start(&sb, &s, Some("auto"), None, limits());
    submit(&sb, &s, &token, &id, human());
    let p = json!({"id":id,"step":"plan","choice":"approve","reason":"fine"});
    assert_eq!(
        sb.http_with_token(&s, &token, "run.decide", p.clone())
            .status,
        403
    );
    conn(&sb)
        .execute("UPDATE workflow_runs SET auto=1 WHERE id=?", [&id])
        .unwrap();
    let accepted = sb.http_with_token(&s, &token, "run.decide", p);
    assert_eq!(accepted.status, 200, "{}", accepted.body);
    let child = row(&get(&sb, &s, &id), "plan")["result"]["childRunId"]
        .as_str()
        .unwrap()
        .to_owned();
    answer(&sb, &s, &child, "q", "yes");
    assert_eq!(get(&sb, &s, &id)["run"]["status"], "done");
    sb.advance_clock(10.0);
    assert!(!sb.marker_present());
}
#[test]
fn replan_auto_once_then_person_and_finished_step_cannot_be_dropped() {
    let sb = setup();
    let s = sb.serve();
    let (id, token) = start(
        &sb,
        &s,
        None,
        Some(json!({"auto":1,"then":"ask"})),
        limits(),
    );
    let mut graph = human();
    graph["steps"]["b"] = json!({"type":"agent","kind":"research","prompt":"Fail without result"});
    graph["edges"] = json!([["q", "b"], ["b", "done"]]);
    submit(&sb, &s, &token, &id, graph.clone());
    let child = row(&get(&sb, &s, &id), "plan")["result"]["childRunId"]
        .as_str()
        .unwrap()
        .to_owned();
    answer(&sb, &s, &child, "q", "yes");
    assert!(
        sb.wait_until(Duration::from_secs(60), || row(&get(&sb, &s, &id), "plan")
            ["result"]["replanMode"]
            == "auto")
    );
    let mut bad = graph.clone();
    bad["steps"].as_object_mut().unwrap().remove("q");
    bad["entry"] = json!("b");
    bad["edges"] = json!([["b", "done"]]);
    let refused = submit(&sb, &s, &token, &id, bad);
    assert_eq!(refused["ok"], false);
    assert!(refused["errors"].to_string().contains("finished step 'q'"));
    graph["steps"]["b"]["prompt"] = json!("Try another plan");
    submit(&sb, &s, &token, &id, graph.clone());
    let second = row(&get(&sb, &s, &id), "plan")["result"]["childRunId"]
        .as_str()
        .unwrap()
        .to_owned();
    let copied = row(&get(&sb, &s, &second), "q");
    assert_eq!(copied["status"], "done");
    assert!(copied.get("taskId").is_none());
    assert!(
        sb.wait_until(Duration::from_secs(60), || row(&get(&sb, &s, &id), "plan")
            ["result"]["replanMode"]
            == "ask")
    );
    submit(&sb, &s, &token, &id, graph);
    let got = get(&sb, &s, &id);
    assert_eq!(got["pendingApproval"]["replanDiff"]["added"], json!([]));
    assert!(
        got["pendingApproval"]["replanSummary"]
            .as_str()
            .unwrap()
            .contains("Failed step: b")
    );
    assert!(row(&got, "plan")["result"].get("childRunId").is_none());
    answer(&sb, &s, &id, "plan", "revise");
    ok(
        &sb,
        &s,
        "run.stop",
        json!({"id":id,"expect_rev":get(&sb,&s,&id)["run"]["rev"]}),
    );
    assert!(!sb.marker_present());
}
