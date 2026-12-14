#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used)]
//! W9 CLI/MCP over owned loopback services; every agent probe resolves a stub.
use pacer_acceptance::{Opts, Output, Sandbox, Service};
#[path = "support/c5_oracle.rs"]
mod oracle;
use pacer_store::TaskStore;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
fn setup() -> Sandbox {
    let sb = Sandbox::new(Opts::core_off());
    for tool in [
        "claude",
        "codex",
        "opencode",
        "grok",
        "cursor",
        "cursor-agent",
        "agent",
        "gh",
        "ssh",
        "security",
        "launchctl",
        "systemctl",
    ] {
        sb.stub_script(tool, "#!/bin/sh\nexit 97\n");
    }
    sb
}
fn ok(sb: &Sandbox, s: &Service, op: &str, p: Value) -> Value {
    let r = sb.http(s, op, p);
    assert_eq!(r.status, 200, "{op}: {}", r.body);
    r.json()["result"].clone()
}
fn cli(sb: &Sandbox, args: &[&str]) -> Output {
    let r = sb.cli(args);
    assert_eq!(r.code, 0, "{args:?}: {} {}", r.stdout, r.stderr);
    r
}
fn value(out: Output) -> Value {
    serde_json::from_str(out.stdout.trim()).unwrap()
}
fn definition() -> String {
    json!({"id":"w9-human","version":1,"steps":{"q":{"type":"human","decision":"must","question":{"text":"Continue?","kind":"yes_no"}},"done":{"type":"end"}},"edges":[["q","done"]]}).to_string()
}
fn start(sb: &Sandbox, s: &Service) -> String {
    ok(sb, s, "workflow.add", json!({"source":definition()}));
    ok(
        sb,
        s,
        "run.start",
        json!({"workflow":"w9-human","repo":sb.repo(),"brief":"fixture"}),
    )["id"]
        .as_str()
        .unwrap()
        .into()
}
fn db(sb: &Sandbox) -> Connection {
    let db = Connection::open(sb.pacer_home().join("state/tasks.db")).unwrap();
    db.busy_timeout(std::time::Duration::from_secs(5)).unwrap();
    db
}
fn grant(sb: &Sandbox, run: &str) -> String {
    let db = db(sb);
    let token = format!("prg_{}", "ab".repeat(32));
    db.execute("INSERT INTO workflow_turns(id,run_id,planner,status,started_at,deadline) VALUES ('w9-turn',?,'codex','running',1,9e15)",[run]).unwrap();
    db.execute("INSERT INTO work_grants(hash,task_id,attempt,expires,kind,conversation_id) VALUES (?,'w9-turn',0,9e15,'run',?)",params![hex::encode(Sha256::digest(token.as_bytes())),run]).unwrap();
    token
}
fn worker(sb: &Sandbox, run: &str, id: &str, step: &str) {
    let mut store = TaskStore::open(sb.pacer_home()).unwrap();
    store.insert(&json!({"id":id,"rev":1,"state":"running","kind":"debug","brief":{"repo":sb.repo(),"goal":"fixture"},"createdAt":1,"attempts":[]}),1.0).unwrap();
    db(sb).execute("INSERT INTO workflow_steps(run_id,step_id,attempt,branch,task_id,status,started_at) VALUES (?,?,1,'',?,'running',1)",params![run,step,id]).unwrap();
}
#[test]
fn native_workflow_and_run_commands_round_trip_and_revision_controls() {
    let mut sb = setup();
    std::fs::write(
        sb.pacer_home().join("strategy.yaml"),
        "planner: codex\naccounts:\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  codex: {}\nrouting:\n  - default: [codex]\nworkflows:\n  router: w9-human\n",
    )
    .unwrap();
    let service = sb.serve();
    sb.set_env("PACER_PORT", &service.port.to_string());
    let file = sb.scratch("workflow").join("workflow.json");
    std::fs::write(&file, definition()).unwrap();
    let file = file.to_str().unwrap();
    assert_eq!(
        cli(&sb, &["workflow", "validate", file]).stdout.trim(),
        "ok"
    );
    assert!(
        cli(&sb, &["workflow", "add", file])
            .stdout
            .contains("w9-human@1 installed")
    );
    let started = value(cli(
        &sb,
        &[
            "run",
            "start",
            "auto",
            "--brief",
            "fixture",
            "--repo",
            sb.repo().to_str().unwrap(),
            "--json",
        ],
    ));
    let id = started["id"].as_str().unwrap();
    assert_eq!(
        value(cli(&sb, &["run", "show", id, "--json"])),
        ok(&sb, &service, "run.get", json!({"id":id}))
    );
    assert!(cli(&sb, &["run", "show", id]).stdout.contains("Continue?"));
    assert_eq!(value(cli(&sb, &["run", "graph", id, "--json"])), json!([]));
    assert!(cli(&sb, &["run", "list"]).stdout.contains(id));
    for args in [
        vec!["run", "auto", id, "off"],
        vec!["run", "priority", id, "urgent"],
        vec!["run", "budget", id, "--turns", "80"],
        vec!["run", "pause", id],
        vec!["run", "resume", id],
        vec!["run", "seen", id],
    ] {
        cli(&sb, &args);
    }
    let summary = json!({"kind":"summary","summary":"fixture summary"}).to_string();
    assert_eq!(sb.cli(&["run", "decide", id, "--json", &summary]).code, 2);
    assert!(cli(&sb, &["run", "stop", id]).stdout.contains("stopped"));
}
#[test]
fn invalid_workflows_print_every_path_and_json_matches_ts_exit() {
    let sb = setup();
    let file = sb.scratch("invalid").join("bad.json");
    std::fs::write(&file, r#"{"id":"BAD ID","version":0,"steps":{}}"#).unwrap();
    let path = file.to_str().unwrap();
    let r = sb.cli(&["workflow", "validate", path]);
    assert_eq!(r.code, 1, "{}", r.stderr);
    assert!(r.stderr.contains("edges:"), "{}", r.stderr);
    assert!(r.stderr.contains("version:"), "{}", r.stderr);
    let json = value(cli(&sb, &["workflow", "validate", path, "--json"]));
    assert_eq!(json["ok"], false);
    assert!(json["errors"].as_array().unwrap().len() >= 2);
    let missing = sb.cli(&["workflow", "validate", "missing.yaml"]);
    assert_eq!(missing.code, 2);
    assert!(missing.stderr.contains("cannot read workflow file"));
}
#[test]
fn step_result_and_questions_keep_the_plain_executor_identity() {
    let mut sb = setup();
    let s = sb.serve();
    let run = start(&sb, &s);
    let own = "t-20261214-000001-aa11";
    let other = "t-20261214-000002-aa11";
    worker(&sb, &run, own, "own");
    worker(&sb, &run, other, "other");
    sb.set_env("PACER_ROLE", "executor");
    sb.set_env("PACER_TASK_ID", own);
    let participant = value(cli(&sb, &["run", "show", &run, "--json"]));
    assert!(participant.get("decisions").is_none());
    assert_eq!(participant["run"]["id"], run);
    cli(&sb, &["workflow", "list", "--json"]);
    let result = value(cli(&sb, &["step", "result", "--json", r#"{"ok":true}"#]));
    assert!(!result.is_null());
    let got = ok(&sb, &s, "run.get", json!({"id":run}));
    let steps = got["steps"].as_array().unwrap();
    assert!(steps.iter().find(|r| r["stepId"] == "own").unwrap()["result"].is_object());
    assert!(steps.iter().find(|r| r["stepId"] == "other").unwrap()["result"].is_null());
    let q = value(cli(
        &sb,
        &[
            "ask",
            "--type",
            "text",
            "--blocks=nothing",
            "Which direction?",
        ],
    ));
    assert_eq!(q["askerTaskId"], own);
    let spoof = sb.cli(&[
        "ask",
        "--type",
        "text",
        "--step",
        "other",
        "Which direction?",
    ]);
    assert_eq!(spoof.code, 2);
    let mut state = pacer_lifecycle::AdmissionState::open(sb.pacer_home()).unwrap();
    state
        .register(
            own,
            &json!({"allowDelegation":true}),
            None,
            pacer_foundation::ctx::unix_now(),
        )
        .unwrap();
    let token = pacer_lifecycle::work_grants::issue_work_grant(
        state.tasks.connection().unwrap(),
        own,
        1,
        pacer_foundation::ctx::unix_now(),
    )
    .unwrap();
    sb.set_env("PACER_WORK_GRANT", &token);
    sb.set_env("PACER_TASK_ID", other);
    assert_eq!(sb.cli(&["step", "result", "--json", "{}"]).code, 2);
    sb.unset_env("PACER_WORK_GRANT");
    sb.unset_env("PACER_TASK_ID");
    assert_eq!(sb.cli(&["step", "result", "--json", "{}"]).code, 2);
}
#[test]
fn plain_ask_records_one_question_and_instructs_the_executor_to_stop() {
    let mut sb = setup();
    let s = sb.serve();
    let run = start(&sb, &s);
    let own = "t-20261214-000003-aa11";
    worker(&sb, &run, own, "asker");
    sb.set_env("PACER_ROLE", "executor");
    sb.set_env("PACER_TASK_ID", own);
    let output = cli(&sb, &["ask", "Need a decision?"]);
    assert_eq!(
        output.stdout.trim(),
        "Question recorded; stop and wait for the answer."
    );
    let mut tasks = TaskStore::open(sb.pacer_home()).unwrap();
    let row = tasks.read(own).unwrap().unwrap();
    assert_eq!(row["state"], "running");
    assert_eq!(row["question"]["text"], "Need a decision?");
    assert_eq!(sb.cli(&["ask", "Duplicate?"]).code, 2);
}
#[test]
fn run_mcp_tools_use_the_grant_and_refuse_every_outside_write() {
    let mut sb = setup();
    let s = sb.serve();
    let own = start(&sb, &s);
    let other = start(&sb, &s);
    let token = grant(&sb, &own);
    let outside = "t-20261214-000004-aa11";
    worker(&sb, &other, outside, "foreign");
    let outsider = worker_question(&mut sb, &s, &other, outside);
    sb.set_env("PACER_RUN_GRANT", &token);
    sb.set_env("PACER_ROLE", "orchestrator");
    sb.set_env("PACER_PORT", &s.port.to_string());
    let mut rpc = sb.mcp();
    let tools = rpc.call("tools/list", json!({}));
    assert!(
        tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "run_publish")
    );
    let call = |rpc: &mut pacer_acceptance::Rpc, name: &str, args: Value| {
        rpc.call("tools/call", json!({"name":name,"arguments":args}))["result"].clone()
    };
    let got = call(&mut rpc, "run_get", json!({"id":own}));
    assert!(got["isError"].is_null(), "{got}");
    assert_eq!(got["structuredContent"]["run"]["id"], own);
    for (name, args) in [
        (
            "run_publish",
            json!({"id":other,"title":"fixture","body":"body","draft":true,"expect_rev":1}),
        ),
        ("run_sync_base", json!({"id":other,"expect_rev":1})),
        (
            "run_decide",
            json!({"id":other,"step":"q","choice":"yes","reason":"forbidden"}),
        ),
        (
            "run_choose",
            json!({"id":other,"step":"q","workflow":"w9-human","reason":"forbidden"}),
        ),
        (
            "run_submit_graph",
            json!({"id":other,"step":"q","source":"{}"}),
        ),
        ("step_skip", json!({"id":other,"step":"foreign"})),
        ("step_retry", json!({"id":other,"step":"foreign"})),
        ("task_stop", json!({"task_id":outside})),
        ("task_review", json!({"task_id":outside,"verdict":"accept"})),
        (
            "pacer_question",
            json!({"action":"answer","id":outsider["id"],"answer":"forbidden","expect_rev":1}),
        ),
    ] {
        let r = call(&mut rpc, name, args);
        assert_eq!(r["isError"], true, "{name}: {r}");
        assert!(!r.to_string().contains(&token));
        assert!(!r.to_string().contains("unavailable until S6.W9"));
    }
    assert_eq!(
        ok(&sb, &s, "run.get", json!({"id":other}))["run"]["status"],
        "waiting"
    );
    let question = call(
        &mut rpc,
        "pacer_question",
        json!({"action":"ask","text":"Planner question","answerType":"text","blocks":"nothing","runId":own,"stepId":"q","attempt":1}),
    );
    assert!(question["isError"].is_null(), "{question}");
    let id = question["structuredContent"]["id"].clone();
    let read = call(&mut rpc, "pacer_question", json!({"action":"get","id":id}));
    assert_eq!(read["structuredContent"]["id"], id);
    db(&sb)
        .execute("UPDATE work_grants SET revoked=1 WHERE kind='run'", [])
        .unwrap();
    let denied = call(&mut rpc, "run_get", json!({"id":own}));
    assert_eq!(denied["isError"], true);
    assert_eq!(rpc.finish(), Some(0));
}
fn worker_question(sb: &mut Sandbox, s: &Service, run: &str, task: &str) -> Value {
    sb.set_env("PACER_ROLE", "executor");
    sb.set_env("PACER_TASK_ID", task);
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol":3}));
    let r = rpc.call(
        "question.ask",
        json!({"text":"Outside?","answerType":"text","blocks":"nothing"}),
    );
    assert!(r.get("error").is_none(), "{r}");
    drop(rpc);
    sb.unset_env("PACER_ROLE");
    sb.unset_env("PACER_TASK_ID");
    let q = r["result"].clone();
    assert_eq!(
        ok(sb, s, "question.get", json!({"id":q["id"]}))["runId"],
        run
    );
    q
}

#[test]
fn read_and_validation_output_matches_the_typescript_commands() {
    let mut sb = setup();
    let service = sb.serve();
    let id = start(&sb, &service);
    sb.set_env("PACER_PORT", &service.port.to_string());
    let file = sb.scratch("oracle").join("bad.json");
    std::fs::write(&file, r#"{"id":"x","version":0,"steps":{}}"#).unwrap();
    let oracle =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/w9_cli_oracle.ts");
    for args in [
        vec!["run", "show", &id],
        vec!["run", "show", &id, "--json"],
        vec!["run", "list"],
        vec!["run", "graph", &id],
        vec!["workflow", "list", "--json"],
        vec!["workflow", "validate", file.to_str().unwrap()],
    ] {
        let mut argv = vec![oracle.to_str().unwrap()];
        argv.extend(args.iter().copied());
        let reference = sb.run_on_path(oracle::bun().to_str().unwrap(), &argv);
        assert_eq!(reference.code, 0, "{}", reference.stderr);
        let expected: Value = serde_json::from_str(reference.stdout.trim()).unwrap();
        let actual = sb.cli(&args);
        assert_eq!(
            actual.code,
            expected["code"].as_i64().unwrap() as i32,
            "{args:?}: {}",
            actual.stderr
        );
        assert_eq!(
            actual.stdout.trim_end_matches('\n'),
            expected["out"].as_str().unwrap(),
            "{args:?}"
        );
        assert_eq!(
            actual.stderr.trim_end_matches('\n'),
            expected["err"].as_str().unwrap(),
            "{args:?}"
        );
    }
}
