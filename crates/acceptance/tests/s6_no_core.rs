#![allow(clippy::unwrap_used, clippy::expect_used)]
//! SW6: no S6 operation (workflow definitions, runs, steps, the assistant, issues, canvas) nor a run
//! question reaches the TypeScript core with it off. Every such operation in the op catalog gets a
//! minimal valid request and an edge request over HTTP and stdio in a core-off sandbox. None may
//! answer `unavailable` (the code a forward answers without a core), `unknown_op` or a 502/503
//! except the fixed refusals listed below, and none may write the core-skip line (the sandbox checks
//! on drop). `workflow.*` and `run.start` are also asked by every caller shape, so an operation that
//! no longer forwards is not open to a caller TypeScript refuses. Fixed refusals and differences are
//! listed in `docs/testing/m3-sw6-divergences.md`. With the core on, the operations the ledger says
//! still forward are proved to reach a fake core, and the others not to.
//!
//! `question.convert_prompt` is retired and not swept (piece A10).
use pacer_acceptance::{Opts, Recipe, Rpc, Sandbox, Service};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::fs;

const CATALOG: &str = include_str!("../../server-ops/src/op_catalog.json");
const SLICES: &str = include_str!("../../server-ops/src/op_slices.json");
const LEDGERS: &[&str] = &[
    include_str!("../../../docs/testing/m2-ledger/assistant.json"),
    include_str!("../../../docs/testing/m2-ledger/canvas.json"),
    include_str!("../../../docs/testing/m2-ledger/issue.json"),
    include_str!("../../../docs/testing/m2-ledger/question.json"),
    include_str!("../../../docs/testing/m2-ledger/run.json"),
    include_str!("../../../docs/testing/m2-ledger/step.json"),
    include_str!("../../../docs/testing/m2-ledger/workflow.json"),
];

/// Native answers that carry the `unavailable` code or a 503: (operation, start of the message).
const NATIVE_UNAVAILABLE: &[(&str, &str)] = &[];

fn setup_with(opts: Opts) -> Sandbox {
    let sb = Sandbox::new(opts);
    fs::create_dir_all(sb.pacer_home()).unwrap();
    for agent in ["claude", "codex", "grok", "cursor", "agy", "opencode"] {
        sb.stub(agent, Recipe::Ok);
    }
    for tool in ["gh", "ssh", "security", "launchctl", "systemctl"] {
        sb.stub_script(tool, "#!/bin/sh\nexit 97\n");
    }
    sb
}

fn setup() -> Sandbox {
    setup_with(Opts::core_off())
}

/// A value the schema accepts, as small as possible (`anyOf`/`oneOf` take the first branch).
fn sample(schema: &Value) -> Value {
    build(schema, false)
}

/// A schema-valid request built from edge values: every free string is an identifier no store
/// holds, a bounded number takes its maximum and a flag is set. Unlike an unknown key, which a
/// strict schema refuses before any handler runs, this reaches the handler of every operation.
fn edge_sample(schema: &Value) -> Value {
    build(schema, true)
}

fn build(schema: &Value, edge: bool) -> Value {
    if let Some(c) = schema.get("const") {
        return c.clone();
    }
    if let Some(values) = schema["enum"].as_array() {
        let value = if edge { values.last() } else { values.first() };
        return value.unwrap().clone();
    }
    for key in ["anyOf", "oneOf"] {
        if let Some(first) = schema[key].as_array().and_then(|b| b.first()) {
            return build(first, edge);
        }
    }
    match schema["type"].as_str() {
        Some("object") => {
            let mut out = Map::new();
            for name in schema["required"].as_array().into_iter().flatten() {
                let name = name.as_str().unwrap();
                out.insert(name.into(), build(&schema["properties"][name], edge));
            }
            Value::Object(out)
        }
        Some("array") => {
            let n = (schema["minItems"].as_u64().unwrap_or(0) as usize).max(usize::from(edge));
            Value::Array((0..n).map(|_| build(&schema["items"], edge)).collect())
        }
        Some("string") => {
            let min = schema["minLength"].as_u64().unwrap_or(1).max(1) as usize;
            let mut text = String::from(if edge { "edge-missing-0000" } else { "a" });
            while text.len() < min {
                text.push('x');
            }
            if let Some(max) = schema["maxLength"].as_u64() {
                text.truncate(max as usize);
            }
            json!(text)
        }
        Some("integer") | Some("number") => {
            let low = schema["minimum"].as_f64().unwrap_or(1.0);
            let high = schema["maximum"].as_f64().unwrap_or(low);
            json!(if edge { high } else { low } as i64)
        }
        Some("boolean") => json!(edge),
        _ => json!({}),
    }
}

/// The operations of the sweep: the S6 slice and the run questions.
fn s6_ops() -> Vec<String> {
    let slices: Value = serde_json::from_str(SLICES).unwrap();
    slices
        .as_object()
        .unwrap()
        .iter()
        .filter(|(op, slice)| *slice == "S6" || op.starts_with("question."))
        .map(|(op, _)| op.clone())
        .filter(|op| op != "question.convert_prompt")
        .collect()
}

fn requests() -> Vec<(String, Value)> {
    let catalog: Value = serde_json::from_str(CATALOG).unwrap();
    s6_ops()
        .into_iter()
        .flat_map(|op| {
            let schema = &catalog[&op]["params"];
            let (minimal, edge) = (sample(schema), edge_sample(schema));
            [(op.clone(), minimal), (op, edge)]
        })
        .collect()
}

/// The error code of a reply of either door.
fn code(reply: &Value) -> &str {
    reply["error"]["data"]["code"]
        .as_str()
        .or(reply["error"]["code"].as_str())
        .unwrap_or_default()
}

/// Why `op` did not answer natively, if it did not.
fn not_native(op: &str, params: &Value, status: u16, reply: &Value) -> Option<String> {
    let message = reply["error"]["message"].as_str().unwrap_or_default();
    let fixed = NATIVE_UNAVAILABLE
        .iter()
        .any(|(name, start)| *name == op && message.starts_with(start));
    // `unknown_op` is an operation no registry serves: never a native answer.
    let unavailable = matches!(code(reply), "unavailable" | "unknown_op") || status >= 502;
    let empty = reply["error"].is_null() && reply.get("result").is_none();
    // A transport's refusal of the request's shape says nothing about the handler.
    let refused = message.contains("Unrecognized key") || message.contains("unknown key");
    ((unavailable && !fixed) || empty || refused)
        .then(|| format!("{op} {params} did not answer natively: {status} {reply}"))
}

#[test]
fn every_s6_operation_answers_with_the_core_off() {
    let sb = setup();
    let service = sb.serve_ready();
    let mut failures = Vec::new();
    let requests = requests();
    assert!(requests.len() >= 158, "only {} requests", requests.len());
    for (op, params) in &requests {
        let reply = sb.http(&service, op, params.clone());
        let body: Value = serde_json::from_str(&reply.body).unwrap_or(Value::Null);
        failures.extend(
            not_native(op, params, reply.status, &body).map(|failure| format!("http: {failure}")),
        );
    }
    let mut rpc = hello(&sb);
    for (op, params) in &requests {
        let reply = rpc.call(op, params.clone());
        failures
            .extend(not_native(op, params, 200, &reply).map(|failure| format!("stdio: {failure}")));
    }
    assert_eq!(rpc.finish(), Some(0));
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

/// `params` aimed at what the grant covers: its own run, step and question. With the identifiers of
/// the schema samples the target check refuses every operation, so one the door cannot run would
/// never be seen.
fn aimed(op: &str, mut params: Value, run: &str, question: &Value) -> Value {
    if op.starts_with("run.") && !matches!(op, "run.list" | "run.start")
        || matches!(op, "step.skip" | "step.retry")
    {
        params["id"] = json!(run);
        if params.get("step").is_some() {
            params["step"] = json!("worker");
        }
    }
    if matches!(op, "question.get" | "question.answer" | "question.escalate") {
        params["id"] = question.clone();
    }
    params
}

/// The same requests with a live work grant and a live run grant as the bearer, on the grant's own
/// run: an operation the grant does not cover is refused, not handed to a core that is not there,
/// and one it covers is answered.
#[test]
fn every_s6_operation_answers_a_scoped_bearer_with_the_core_off() {
    let sb = setup();
    let service = sb.serve_ready();
    let who = callers(&sb, &service);
    // The run's planner turn drives the worker's task, so the operations on the caller's own step
    // have one.
    db(&sb)
        .execute(
            "UPDATE workflow_turns SET task_id = ? WHERE id = 'turn'",
            [&who.task],
        )
        .unwrap();
    let asked = sb.http_with_token(
        &service,
        &who.work,
        "question.ask",
        json!({"text": "Which?", "answerType": "single", "options": [{"value": "a"}, {"value": "b"}], "blocks": "branch"}),
    );
    assert_eq!(asked.status, 200, "{}", asked.body);
    let question = asked.json()["result"]["id"].clone();
    let mut failures = Vec::new();
    for (name, token) in [("work grant", &who.work), ("run grant", &who.run)] {
        for (op, params) in requests() {
            let params = aimed(&op, params, &who.run_id, &question);
            // An operation before this one may have ended the run and with it the grants.
            let db = db(&sb);
            for sql in [
                "UPDATE workflow_runs SET status = 'running'",
                "UPDATE workflow_turns SET status = 'running' WHERE id = 'turn'",
                "UPDATE work_grants SET revoked = 0",
            ] {
                db.execute(sql, []).unwrap();
            }
            let reply = sb.http_with_token(&service, token, &op, params.clone());
            let body: Value = serde_json::from_str(&reply.body).unwrap_or(Value::Null);
            failures.extend(
                not_native(&op, &params, reply.status, &body)
                    .map(|failure| format!("{name}: {failure}")),
            );
            // A dead grant would prove nothing about the operation.
            if reply.status == 401 {
                failures.push(format!("{name}: {op}: the grant is not live: {body}"));
            }
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

fn hello(sb: &Sandbox) -> Rpc {
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    rpc
}

// ---- callers ----

/// A definition that waits for the person, so nothing is launched.
fn definition(id: &str) -> String {
    json!({"id": id, "version": 1, "entry": "q",
        "steps": {"q": {"type": "human", "decision": "must", "question": {"text": "Continue?", "kind": "yes_no"}}, "done": {"type": "end"}},
        "edges": [["q", "done"]]})
    .to_string()
}

fn db(sb: &Sandbox) -> rusqlite::Connection {
    let db = rusqlite::Connection::open(sb.pacer_home().join("state/tasks.db")).unwrap();
    db.busy_timeout(std::time::Duration::from_secs(5)).unwrap();
    db
}

fn stored(sb: &Sandbox, id: &str) -> i64 {
    db(sb)
        .query_row(
            "SELECT count(*) FROM workflow_defs WHERE id = ?",
            [id],
            |r| r.get(0),
        )
        .unwrap()
}

type Env<'a> = Vec<(&'a str, &'a str)>;

/// The live run, its running step task and that task's work grant, and the run's planner grant.
struct Callers {
    run_id: String,
    task: String,
    work: String,
    run: String,
}

fn callers(sb: &Sandbox, service: &Service) -> Callers {
    let ok = |op: &str, params: Value| {
        let reply = sb.http(service, op, params);
        assert_eq!(reply.status, 200, "{op}: {}", reply.body);
        reply.json()["result"].clone()
    };
    ok("workflow.add", json!({"source": definition("base")}));
    let id = ok(
        "run.start",
        json!({"workflow": "base", "repo": sb.repo(), "brief": "wait"}),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let task = "t-20261222-120000-abcd";
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
    store
        .insert(
            &json!({"id": task, "rev": 1, "state": "running", "kind": "debug", "createdAt": now,
                "brief": {"repo": sb.repo(), "goal": "work"}, "attempts": [], "worktree": sb.repo(), "executor": "codex"}),
            now,
        )
        .unwrap();
    pacer_lifecycle::AdmissionState::open(sb.pacer_home()).unwrap();
    let db = db(sb);
    db.execute(
        "INSERT INTO work_nodes(task_id,parent_id,root_id,depth,options,dependencies) VALUES(?1,NULL,?1,0,?2,'[]')",
        rusqlite::params![task, json!({"allowDelegation": true}).to_string()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO workflow_steps(run_id,step_id,attempt,branch,task_id,status,started_at) VALUES (?,'worker',1,'',?,'running',1)",
        rusqlite::params![id, task],
    )
    .unwrap();
    let work =
        pacer_lifecycle::work_grants::issue_work_grant(store.connection().unwrap(), task, 1, now)
            .unwrap();
    let run = format!("prg_{}", "ab".repeat(32));
    db.execute("INSERT INTO workflow_turns(id,run_id,planner,status,started_at,deadline) VALUES ('turn',?,'claude-code','running',1,9e15)", [&id]).unwrap();
    db.execute(
        "INSERT INTO work_grants(hash,task_id,attempt,expires,kind,conversation_id) VALUES (?,'turn',0,9e15,'run',?)",
        rusqlite::params![format!("{:x}", Sha256::digest(run.as_bytes())), id],
    )
    .unwrap();
    Callers {
        run_id: id,
        task: task.into(),
        work,
        run,
    }
}

/// The op's outcome: `""` for a result, else the code and the message.
fn outcome(reply: &Value) -> String {
    if reply["error"].is_null() {
        assert!(!reply["result"].is_null(), "{reply}");
        return String::new();
    }
    format!(
        "{}: {}",
        code(reply),
        reply["error"]["message"].as_str().unwrap_or_default()
    )
}

/// One stdio call as the given caller.
fn stdio_as(sb: &mut Sandbox, env: &[(&str, &str)], op: &str, params: Value) -> Value {
    for (name, value) in env {
        sb.set_env(name, value);
    }
    let mut rpc = hello(sb);
    let reply = rpc.call(op, params);
    drop(rpc);
    for (name, _) in env {
        sb.unset_env(name);
    }
    reply
}

const DEFINITION_READS: [&str; 2] = ["workflow.validate", "workflow.list"];

fn definition_params(op: &str) -> Value {
    if op == "workflow.list" {
        json!({})
    } else {
        json!({"source": definition("other")})
    }
}

/// `workflow.validate`, `workflow.list` and `workflow.add` from every caller that used to forward
/// (G-S6-1): the reads answer the person and a live run's own participants, `workflow.add` answers
/// the person only, and a refused `workflow.add` stores nothing.
#[test]
fn workflow_definition_operations_check_every_caller_with_the_core_off() {
    let mut sb = setup();
    let service = sb.serve_ready();
    let who = callers(&sb, &service);
    let (task, work, run) = (who.task.as_str(), who.work.as_str(), who.run.as_str());
    let dead_run = format!("prg_{}", "cd".repeat(32));
    let dead_work = format!("pwg_{}", "cd".repeat(32));
    let foreign = "t-20261222-120001-abcd";
    // (caller, its environment, whether the reads answer)
    let table: Vec<(&str, Env, bool)> = vec![
        ("ambient task id", vec![("PACER_TASK_ID", task)], true),
        ("unknown task id", vec![("PACER_TASK_ID", foreign)], true),
        (
            "step worker",
            vec![("PACER_ROLE", "executor"), ("PACER_TASK_ID", task)],
            true,
        ),
        ("executor", vec![("PACER_ROLE", "executor")], false),
        (
            "executor of no run",
            vec![("PACER_ROLE", "executor"), ("PACER_TASK_ID", foreign)],
            false,
        ),
        ("orchestrator", vec![("PACER_ROLE", "orchestrator")], false),
        (
            "run planner",
            vec![("PACER_ROLE", "orchestrator"), ("PACER_RUN_GRANT", run)],
            true,
        ),
        (
            "dead run grant",
            vec![
                ("PACER_ROLE", "orchestrator"),
                ("PACER_RUN_GRANT", &dead_run),
            ],
            false,
        ),
        (
            "dead work grant",
            vec![
                ("PACER_ROLE", "executor"),
                ("PACER_TASK_ID", task),
                ("PACER_WORK_GRANT", &dead_work),
            ],
            false,
        ),
        (
            "enforcement token",
            vec![("PACER_ENFORCEMENT_TOKEN", "pet_x")],
            false,
        ),
        (
            "work grant",
            vec![
                ("PACER_ROLE", "executor"),
                ("PACER_TASK_ID", task),
                ("PACER_WORK_GRANT", work),
            ],
            true,
        ),
        (
            "work grant alone",
            vec![("PACER_ROLE", "executor"), ("PACER_WORK_GRANT", work)],
            true,
        ),
        (
            "work grant of another task",
            vec![
                ("PACER_ROLE", "executor"),
                ("PACER_TASK_ID", foreign),
                ("PACER_WORK_GRANT", work),
            ],
            false,
        ),
    ];
    let mut failures = Vec::new();
    for (name, env, reads) in &table {
        for op in DEFINITION_READS {
            let got = outcome(&stdio_as(&mut sb, env, op, definition_params(op)));
            let fits = if *reads {
                got.is_empty()
            } else {
                got.starts_with("not_allowed: ")
            };
            if !fits {
                failures.push(format!("{name}: {op}: {got:?}"));
            }
        }
        let got = outcome(&stdio_as(
            &mut sb,
            env,
            "workflow.add",
            definition_params("workflow.add"),
        ));
        // An ambient task id alone is a person's own shell, as in TypeScript.
        let person = env.iter().all(|(key, _)| *key == "PACER_TASK_ID");
        if person != got.is_empty() || !(person || got.starts_with("not_allowed: ")) {
            failures.push(format!("{name}: workflow.add: {got:?}"));
        }
        let kept = stored(&sb, "other");
        if kept != i64::from(person) {
            failures.push(format!("{name}: workflow.add stored {kept} definitions"));
        }
        db(&sb)
            .execute("DELETE FROM workflow_defs WHERE id = 'other'", [])
            .unwrap();
    }
    // The same credentials as a bearer.
    for (name, token, status) in [
        ("run planner", run, 200),
        ("dead run grant", dead_run.as_str(), 401),
        ("dead work grant", dead_work.as_str(), 401),
        ("work grant", work, 200),
    ] {
        for op in DEFINITION_READS {
            let reply = sb.http_with_token(&service, token, op, definition_params(op));
            if reply.status != status {
                failures.push(format!(
                    "{name}: http {op}: {} {}",
                    reply.status, reply.body
                ));
            }
        }
        let reply = sb.http_with_token(
            &service,
            token,
            "workflow.add",
            definition_params("workflow.add"),
        );
        if reply.status != if status == 200 { 403 } else { status } || stored(&sb, "other") != 0 {
            failures.push(format!(
                "{name}: http workflow.add: {} {}",
                reply.status, reply.body
            ));
        }
    }
    // An assistant turn's process gets the MCP server only.
    let out = sb.cli_with_env(&[("PACER_ASSISTANT_GRANT", "pag_x")], &["api", "--stdio"]);
    assert_eq!(out.code, 2, "{out:?}");
    assert!(
        out.stderr
            .contains("an assistant grant only allows the MCP server"),
        "{out:?}"
    );
    // A task worktree as the process directory is an executor session.
    let worktree = sb
        .pacer_home()
        .join("worktrees/repo/t-20261215-120000-abcd");
    fs::create_dir_all(&worktree).unwrap();
    sb.set_cwd(worktree);
    for op in ["workflow.validate", "workflow.list", "workflow.add"] {
        let got = outcome(&stdio_as(&mut sb, &[], op, definition_params(op)));
        if !got.starts_with("not_allowed: ") {
            failures.push(format!("task worktree: {op}: {got:?}"));
        }
    }
    assert_eq!(stored(&sb, "other"), 0);
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

fn origins(sb: &Sandbox) -> Vec<String> {
    let db = db(sb);
    let mut rows = db
        .prepare("SELECT origin FROM workflow_runs ORDER BY rowid")
        .unwrap();
    rows.query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// A run belongs to whoever started it: the person at the app (`X-Pacer-Session` or its cookie) or
/// at a terminal, else the external participant. A bare owner bearer is not the person.
#[test]
fn a_run_records_the_caller_that_started_it() {
    let mut sb = setup();
    let service = sb.serve_ready();
    let who = callers(&sb, &service);
    let params = || json!({"workflow": "base", "repo": sb.repo(), "brief": "who"});
    let body = params();
    let bytes = body.to_string();
    let last = |sb: &Sandbox, n: usize| {
        let all = origins(sb);
        assert_eq!(all.len(), n, "{all:?}");
        all.last().unwrap().clone()
    };
    // The owner bearer started the fixture's run.
    assert_eq!(last(&sb, 1), "external:local");

    let session = "ab".repeat(32);
    fs::create_dir_all(sb.pacer_home().join("app")).unwrap();
    fs::write(
        sb.pacer_home().join("app/sessions.json"),
        json!([{"hash": format!("{:x}", Sha256::digest(session.as_bytes())), "expiresAt": 4102444800.0}])
            .to_string(),
    )
    .unwrap();
    let post = |session: &str| {
        let reply = sb.http_request(
            &service,
            "POST",
            "/v3/ops/run.start",
            &[
                ("content-type", "application/json"),
                ("x-pacer-session", session),
            ],
            Some(bytes.as_bytes()),
        );
        assert_eq!(reply.status, 200, "{}", reply.body);
    };
    post(&session);
    assert_eq!(last(&sb, 2), "human");
    // An unknown session proves nothing.
    post(&"cd".repeat(32));
    assert_eq!(last(&sb, 3), "external:local");
    assert_eq!(cookie_status(&service, &session, &bytes), 200);
    assert_eq!(last(&sb, 4), "human");

    let mut n = 4;
    for (env, want) in [
        (vec![], "external:local"),
        (vec![("CLAUDECODE", "1")], "external:claude-code"),
        (
            vec![("PACER_PLANNER_SESSION", "codex:abc")],
            "external:codex:abc",
        ),
    ] {
        let reply = stdio_as(&mut sb, &env, "run.start", body.clone());
        assert_eq!(outcome(&reply), "", "{env:?}");
        n += 1;
        assert_eq!(last(&sb, n), want, "{env:?}");
    }
    let repo = sb.repo().display().to_string();
    let args = [
        "run",
        "start",
        "base",
        "--repo",
        repo.as_str(),
        "--brief",
        "who",
    ];
    let out = sb.cli(&args);
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(last(&sb, n + 1), "external:local");
    let out = sb.cli_tty(&args, "");
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(last(&sb, n + 2), "human");

    // Nobody else starts one.
    let (task, work, run) = (who.task.as_str(), who.work.as_str(), who.run.as_str());
    for env in [
        vec![("PACER_ROLE", "executor")],
        vec![("PACER_ROLE", "executor"), ("PACER_TASK_ID", task)],
        vec![("PACER_ROLE", "orchestrator")],
        vec![("PACER_ROLE", "orchestrator"), ("PACER_RUN_GRANT", run)],
        vec![
            ("PACER_ROLE", "executor"),
            ("PACER_TASK_ID", task),
            ("PACER_WORK_GRANT", work),
        ],
        vec![("PACER_ENFORCEMENT_TOKEN", "pet_x")],
    ] {
        let got = outcome(&stdio_as(&mut sb, &env, "run.start", body.clone()));
        assert!(got.starts_with("not_allowed: "), "{env:?}: {got:?}");
    }
    for token in [work, run] {
        let reply = sb.http_with_token(&service, token, "run.start", body.clone());
        assert_eq!(reply.status, 403, "{}", reply.body);
    }
    assert_eq!(origins(&sb).len(), n + 2, "a refused caller started a run");
}

/// `run.start` with the app's cookie and same-origin headers instead of a bearer.
fn cookie_status(service: &Service, session: &str, body: &str) -> u16 {
    use std::io::{Read, Write};
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", service.port)).unwrap();
    write!(
        stream,
        "POST /v3/ops/run.start HTTP/1.1\r\nHost: 127.0.0.1:{0}\r\nOrigin: http://127.0.0.1:{0}\r\nX-Pacer-Client: app\r\nCookie: pacer_session={session}\r\nContent-Type: application/json\r\nContent-Length: {1}\r\nConnection: close\r\n\r\n{body}",
        service.port,
        body.len()
    )
    .unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    reply.split_whitespace().nth(1).unwrap().parse().unwrap()
}

/// X11: `task.answer` of a step task whose question the run holds settles the question record
/// itself, over stdio as over HTTP (`workflow_questions.rs`).
#[test]
fn task_answer_settles_a_workflow_question_over_stdio_with_the_core_off() {
    let mut sb = setup();
    let service = sb.serve_ready();
    let who = callers(&sb, &service);
    let worker = [
        ("PACER_ROLE", "executor"),
        ("PACER_TASK_ID", who.task.as_str()),
        ("PACER_WORK_GRANT", who.work.as_str()),
    ];
    let asked = stdio_as(
        &mut sb,
        &worker,
        "question.ask",
        json!({"text": "Which?", "answerType": "single", "options": [{"value": "a"}, {"value": "b"}], "blocks": "branch"}),
    );
    let question = asked["result"]["id"].clone();
    assert!(question.is_string(), "{asked}");
    let reply = sb.http_with_token(
        &service,
        &who.run,
        "question.escalate",
        json!({"id": question, "suggested": "a", "reason": "person", "expect_rev": 1}),
    );
    assert_eq!(reply.status, 200, "{}", reply.body);
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
    let task = store.read(&who.task).unwrap().unwrap();
    store
        .transition(
            &who.task,
            task["rev"].as_i64().unwrap(),
            task["createdAt"].as_f64().unwrap() + 1.0,
            pacer_store::Transition::Settle,
            |t| {
                t["state"] = json!("needs_input");
                t["harnessSession"] = json!("fixture-session");
            },
        )
        .unwrap();
    let rev = store.read(&who.task).unwrap().unwrap()["rev"].clone();
    let answer = json!({"id": who.task, "text": "a", "expect_rev": rev});
    // The worker cannot answer its own question for the person.
    let own = outcome(&stdio_as(&mut sb, &worker, "task.answer", answer.clone()));
    assert!(own.starts_with("not_allowed: "), "{own}");
    let reply = stdio_as(&mut sb, &[], "task.answer", answer);
    assert_eq!(outcome(&reply), "");
    assert_eq!(
        reply["result"]["task"]["task_id"],
        json!(who.task),
        "{reply}"
    );
    let settled = stdio_as(&mut sb, &[], "question.get", json!({"id": question}));
    assert_eq!(settled["result"]["status"], "answered", "{settled}");
    assert_eq!(settled["result"]["answeredBy"], "person", "{settled}");
}

// ---- core on ----

fn reached_the_fake_core(reply: &str) -> bool {
    reply.contains("\"core\":\"fake\"") || reply.contains("\"core\": \"fake\"")
}

/// The fake core attaches after the door answers, so the first forward is asked again for a while.
fn forwards_eventually(mut ask: impl FnMut() -> String) -> (bool, String) {
    let mut reply = String::new();
    for _ in 0..40 {
        reply = ask();
        if reached_the_fake_core(&reply) {
            return (true, reply);
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    (false, reply)
}

/// The swept operations by what the ledger says of a plain caller with the core on: `Some(true)`
/// forwards, `Some(false)` answers natively, `None` has no row yet (piece A10).
fn ledger(op: &str) -> Option<bool> {
    LEDGERS.iter().find_map(|text| {
        let doc: Value = serde_json::from_str(text).unwrap();
        let row = doc["operations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == op)?
            .clone();
        let forwards = row["status"] == "forwarded"
            || row["exception"]
                .as_str()
                .is_some_and(|reason| reason.contains("every call forwards"));
        Some(forwards)
    })
}

/// With the core on, an operation reaches the fake core for a plain caller exactly when its ledger
/// row says so, over both doors.
#[test]
fn s6_operations_forward_with_the_core_on_where_the_ledger_says() {
    let sb = setup_with(Opts::core_on());
    let service = sb.serve_ready();
    let mut rpc = hello(&sb);
    let probe = json!({"id": "a"});
    let (http, reply) = forwards_eventually(|| sb.http(&service, "run.get", probe.clone()).body);
    assert!(http, "{reply}");
    let (stdio, reply) = forwards_eventually(|| rpc.call("run.get", probe.clone()).to_string());
    assert!(stdio, "{reply}");
    let mut failures = Vec::new();
    for (op, params) in requests() {
        let Some(want) = ledger(&op) else { continue };
        let http = sb.http(&service, &op, params.clone()).body;
        let stdio = rpc.call(&op, params.clone()).to_string();
        for (door, reply) in [("http", http), ("stdio", stdio)] {
            if reached_the_fake_core(&reply) != want {
                failures.push(format!(
                    "{door} {op} {params}: want forward={want}, got {reply}"
                ));
            }
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    assert_eq!(rpc.finish(), Some(0));
}

/// The selective rows keep the inputs that forward: a definition operation from a caller that is not
/// a plain person (a task worktree as the service's directory, an ambient task id over stdio).
#[test]
fn workflow_definition_operations_of_an_agent_forward_with_the_core_on() {
    let mut sb = setup_with(Opts::core_on());
    let worktree = sb
        .pacer_home()
        .join("worktrees/repo/t-20261215-120000-abcd");
    fs::create_dir_all(&worktree).unwrap();
    sb.set_cwd(worktree);
    let service = sb.serve_ready();
    for op in ["workflow.validate", "workflow.list", "workflow.add"] {
        let params = definition_params(op);
        let (http, reply) = forwards_eventually(|| sb.http(&service, op, params.clone()).body);
        assert!(http, "http {op}: {reply}");
    }
    sb.set_cwd(sb.repo());
    sb.set_env("PACER_TASK_ID", "t-20261222-120000-abcd");
    let mut rpc = hello(&sb);
    for op in DEFINITION_READS {
        let params = definition_params(op);
        let (stdio, reply) = forwards_eventually(|| rpc.call(op, params.clone()).to_string());
        assert!(stdio, "stdio {op}: {reply}");
    }
}
