#![allow(clippy::unwrap_used, clippy::expect_used)]
//! SW5: no S5 operation (sessions, terminals, messaging, clients, hosts, repositories, discovery,
//! machine identity) reaches the TypeScript core with it off. Every such operation in the op catalog
//! gets a minimal valid request and an edge request over HTTP and stdio in a core-off sandbox. None
//! may answer `unavailable` (the code a forward answers without a core), `unknown_op` or a 502/503
//! except the fixed refusals listed below, and none may write the core-skip line (the sandbox checks
//! on drop). Every operation is also asked by every caller shape, so an operation that no longer
//! forwards is not open to a caller TypeScript refuses. Differences are listed in
//! `docs/testing/m3-sw5-divergences.md`. With the core on, the operations the ledger says still
//! forward are proved to reach a fake core, and the others not to.
//!
//! `question.convert_prompt` is retired and not swept (piece A10).
use pacer_acceptance::{Opts, Recipe, Rpc, Sandbox, Service};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::fs;

const CATALOG: &str = include_str!("../../server-ops/src/op_catalog.json");
const SLICES: &str = include_str!("../../server-ops/src/op_slices.json");
const LEDGERS: &[&str] = &[
    include_str!("../../../docs/testing/m2-ledger/client.json"),
    include_str!("../../../docs/testing/m2-ledger/discovery.json"),
    include_str!("../../../docs/testing/m2-ledger/files.json"),
    include_str!("../../../docs/testing/m2-ledger/host.json"),
    include_str!("../../../docs/testing/m2-ledger/machine.json"),
    include_str!("../../../docs/testing/m2-ledger/msg.json"),
    include_str!("../../../docs/testing/m2-ledger/project.json"),
    include_str!("../../../docs/testing/m2-ledger/question.json"),
    include_str!("../../../docs/testing/m2-ledger/repo.json"),
    include_str!("../../../docs/testing/m2-ledger/session.json"),
    include_str!("../../../docs/testing/m2-ledger/strategy.json"),
    include_str!("../../../docs/testing/m2-ledger/task.json"),
    include_str!("../../../docs/testing/m2-ledger/terminal.json"),
    include_str!("../../../docs/testing/m2-ledger/tree.json"),
];

/// Native answers that carry the `unavailable` code or a 503: (operation, start of the message).
const NATIVE_UNAVAILABLE: &[(&str, &str)] = &[];

const TASK: &str = "t-20261223-120000-abcd";
const FOREIGN: &str = "t-20261223-120001-abcd";

fn setup_with(opts: Opts) -> Sandbox {
    let sb = Sandbox::new(opts);
    fs::create_dir_all(sb.pacer_home()).unwrap();
    for agent in ["claude", "codex", "grok", "cursor", "agy", "opencode"] {
        sb.stub(agent, Recipe::Ok);
    }
    for tool in [
        "gh",
        "ssh",
        "security",
        "launchctl",
        "systemctl",
        "osascript",
        "open",
        "tmux",
        "xdg-open",
    ] {
        sb.stub_script(tool, "#!/bin/sh\nexit 97\n");
    }
    sb
}

fn setup() -> Sandbox {
    setup_with(Opts::core_off())
}

/// A string of the shape the schema's pattern asks for: one no store holds.
fn shaped(pattern: &str, edge: bool) -> Option<&'static str> {
    Some(match pattern {
        p if p.contains("[1-8][0-9a-fA-F]{3}") || p.contains("{12}$") => {
            "11111111-1111-4111-8111-111111111111"
        }
        "^[0-9a-f]{64}$" => "abababababababababababababababababababababababababababababababab",
        "^[0-9a-f]{32}$" => "abababababababababababababababab",
        "^[a-z2-7]{26}$" => "abcdefghijklmnopqrstuvwxyz",
        "^q_[a-z2-7]{10}$" => "q_abcdefghij",
        "^run_[a-z2-7]{10}$" => "run_abcdefghij",
        p if p.starts_with("^(human|broker") => {
            if edge {
                "task:t-20261223-120001-abcd"
            } else {
                "human"
            }
        }
        p if p.starts_with("^t-") => FOREIGN,
        p if p.starts_with("^\\/") => "/tasks",
        _ => return None,
    })
}

/// A value the schema accepts: as small as possible, or (`edge`) built from edge values, where every
/// free string is an identifier no store holds, a bounded number takes its maximum and every
/// optional field is present. Unlike an unknown key, which a strict schema refuses before any
/// handler runs, this reaches the handler.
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
            let required = schema["required"].as_array().cloned().unwrap_or_default();
            for (name, field) in schema["properties"].as_object().into_iter().flatten() {
                if edge || required.iter().any(|r| r == name.as_str()) {
                    out.insert(name.clone(), build(field, edge));
                }
            }
            Value::Object(out)
        }
        Some("array") => {
            let n = (schema["minItems"].as_u64().unwrap_or(0) as usize).max(usize::from(edge));
            Value::Array((0..n).map(|_| build(&schema["items"], edge)).collect())
        }
        Some("string") => {
            if let Some(text) = schema["pattern"].as_str().and_then(|p| shaped(p, edge)) {
                return json!(text);
            }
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

fn s5_ops() -> Vec<String> {
    let slices: Value = serde_json::from_str(SLICES).unwrap();
    slices
        .as_object()
        .unwrap()
        .iter()
        .filter(|(op, slice)| *slice == "S5" && *op != "question.convert_prompt")
        .map(|(op, _)| op.clone())
        .collect()
}

/// A wait is bounded, so the sweep never sits on one.
fn bounded(op: &str, mut params: Value) -> Value {
    if op == "msg.wait" {
        params["timeout_s"] = json!(1);
    }
    params
}

fn requests() -> Vec<(String, Value)> {
    let catalog: Value = serde_json::from_str(CATALOG).unwrap();
    s5_ops()
        .into_iter()
        .flat_map(|op| {
            let schema = &catalog[&op]["params"];
            let (minimal, edge) = (build(schema, false), build(schema, true));
            [
                (op.clone(), bounded(&op, minimal)),
                (op.clone(), bounded(&op, edge)),
            ]
        })
        .collect()
}

fn code(reply: &Value) -> &str {
    reply["error"]["data"]["code"]
        .as_str()
        .or(reply["error"]["code"].as_str())
        .unwrap_or_default()
}

fn message(reply: &Value) -> &str {
    reply["error"]["message"].as_str().unwrap_or_default()
}

/// Why `op` did not answer natively, if it did not.
fn not_native(op: &str, params: &Value, status: u16, reply: &Value) -> Option<String> {
    let text = message(reply);
    let fixed = NATIVE_UNAVAILABLE
        .iter()
        .any(|(name, start)| *name == op && text.starts_with(start));
    let unavailable = matches!(code(reply), "unavailable" | "unknown_op") || status >= 502;
    let empty = reply["error"].is_null() && reply.get("result").is_none();
    // A transport's refusal of the request's shape says nothing about the handler.
    let refused = text.contains("Unrecognized key") || text.contains("unknown key");
    ((unavailable && !fixed) || empty || refused)
        .then(|| format!("{op} {params} did not answer natively: {status} {reply}"))
}

fn hello(sb: &Sandbox) -> Rpc {
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    rpc
}

#[test]
fn every_s5_operation_answers_with_the_core_off() {
    let sb = setup();
    let service = sb.serve_ready();
    let requests = requests();
    assert!(requests.len() >= 146, "only {} requests", requests.len());
    let mut failures = Vec::new();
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

/// Bodies the TypeScript door had to read itself: a `__proto__` key, two unknown keys, a number
/// past the safe integers, too many attachments, and text only `JSON.parse` accepts. Each is an
/// input refusal here.
#[test]
fn odd_session_bodies_are_input_refusals_with_the_core_off() {
    let sb = setup();
    let service = sb.serve_ready();
    let uuid = "11111111-1111-4111-8111-111111111111";
    let many = vec![uuid; 21];
    let create = |attachments: Value| {
        json!({"request_id": "r", "draftId": uuid, "request": "x", "repo": sb.repo(),
            "executor": "codex", "workspace": {"mode": "current", "path": sb.repo()},
            "attachments": attachments})
    };
    let cases = [
        ("session.create", create(json!(many)), "at most 20"),
        (
            "session.agent.list",
            json!({"one": 1, "two": 2}),
            "Unrecognized key",
        ),
        (
            "session.agent.end",
            json!({"task_id": TASK, "id": uuid, "expect_rev": 9007199254740993_i64}),
            "safe integer",
        ),
        (
            "session.end",
            json!({"id": TASK, "expect_rev": 1.5}),
            "expect_rev",
        ),
    ];
    let mut rpc = hello(&sb);
    for (op, params, want) in &cases {
        let http = sb.http(&service, op, params.clone()).json();
        let stdio = rpc.call(op, params.clone());
        for (door, reply) in [("http", http), ("stdio", stdio)] {
            assert_eq!(code(&reply), "invalid_input", "{door} {op}: {reply}");
            assert!(message(&reply).contains(want), "{door} {op}: {reply}");
        }
    }
    let raw = |op: &str, body: &[u8]| {
        let reply = sb.http_request(
            &service,
            "POST",
            &format!("/v3/ops/{op}"),
            &[("content-type", "application/json")],
            Some(body),
        );
        (reply.status, reply.body)
    };
    // `__proto__` is an ordinary unknown key: stripped by a loose schema, refused by a strict one.
    let (status, body) = raw("task.session", br#"{"id":"t-x","__proto__":{"a":1}}"#);
    assert_eq!(status, 404, "{body}");
    let (status, body) = raw("session.agent.list", br#"{"__proto__":{"a":1}}"#);
    assert_eq!(status, 400, "{body}");
    for op in [
        "session.agent.list",
        "task.session",
        "terminal.list",
        "session.create",
    ] {
        for bad in [
            &b"{\"a\":\"\\ud800\"}"[..],
            b"\xef\xbb\xbf{}",
            b"{\"a\":\"\xff\"}",
        ] {
            let (status, body) = raw(op, bad);
            assert_eq!(status, 400, "{op}: {body}");
            assert!(body.contains("body is not JSON"), "{op}: {body}");
        }
    }
}

// ---- callers ----

fn db(sb: &Sandbox) -> rusqlite::Connection {
    let db = rusqlite::Connection::open(sb.pacer_home().join("state/tasks.db")).unwrap();
    db.busy_timeout(std::time::Duration::from_secs(5)).unwrap();
    db
}

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

fn hash(token: &str) -> String {
    format!("{:x}", Sha256::digest(token.as_bytes()))
}

/// A live run, its running step task with a work grant, and the run's planner grant.
struct Callers {
    run_id: String,
    work: String,
    run: String,
    enforcement: String,
}

fn callers(sb: &Sandbox, service: &Service) -> Callers {
    let ok = |op: &str, params: Value| {
        let reply = sb.http(service, op, params);
        assert_eq!(reply.status, 200, "{op}: {}", reply.body);
        reply.json()["result"].clone()
    };
    let definition = json!({"id": "base", "version": 1, "entry": "q",
        "steps": {"q": {"type": "human", "decision": "must", "question": {"text": "Continue?", "kind": "yes_no"}}, "done": {"type": "end"}},
        "edges": [["q", "done"]]});
    ok("workflow.add", json!({"source": definition.to_string()}));
    let run_id = ok(
        "run.start",
        json!({"workflow": "base", "repo": sb.repo(), "brief": "wait"}),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let now = now();
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
    for id in [TASK, FOREIGN] {
        store
            .insert(
                &json!({"id": id, "rev": 1, "state": "running", "kind": "debug", "createdAt": now,
                    "brief": {"repo": sb.repo(), "goal": "work"}, "attempts": [], "worktree": sb.repo(), "executor": "codex"}),
                now,
            )
            .unwrap();
    }
    pacer_lifecycle::AdmissionState::open(sb.pacer_home()).unwrap();
    let db = db(sb);
    for (id, options) in [
        (
            TASK,
            json!({"allowDelegation": true, "delegationEnforcement": "strict"}),
        ),
        (FOREIGN, json!({"allowDelegation": true})),
    ] {
        db.execute(
            "INSERT INTO work_nodes(task_id,parent_id,root_id,depth,options,dependencies) VALUES(?1,NULL,?1,0,?2,'[]')",
            rusqlite::params![id, options.to_string()],
        )
        .unwrap();
    }
    db.execute(
        "INSERT INTO workflow_steps(run_id,step_id,attempt,branch,task_id,status,started_at) VALUES (?,'worker',1,'',?,'running',1)",
        rusqlite::params![run_id, TASK],
    )
    .unwrap();
    let work =
        pacer_lifecycle::work_grants::issue_work_grant(store.connection().unwrap(), TASK, 1, now)
            .unwrap();
    let run = format!("prg_{}", "ab".repeat(32));
    db.execute("INSERT INTO workflow_turns(id,run_id,planner,status,started_at,deadline) VALUES ('turn',?,'claude-code','running',1,9e15)", [&run_id]).unwrap();
    db.execute(
        "INSERT INTO work_grants(hash,task_id,attempt,expires,kind,conversation_id) VALUES (?,'turn',0,9e15,'run',?)",
        rusqlite::params![hash(&run), run_id],
    )
    .unwrap();
    let enforcement = format!("pet_{}", "ab".repeat(32));
    db.execute(
        "INSERT INTO enforcement_tokens(hash,task_id,attempt,expires,revoked) VALUES (?,?,1,9e15,0)",
        rusqlite::params![hash(&enforcement), TASK],
    )
    .unwrap();
    Callers {
        run_id,
        work,
        run,
        enforcement,
    }
}

/// What a work grant may do in S5 (`authorizeWorkOperation`): messages, and a question on its own
/// step. Everything else is refused, `msg.confirm` included: only the person confirms.
const WORK: &[&str] = &[
    "msg.close",
    "msg.inbox",
    "msg.log",
    "msg.policy",
    "msg.read",
    "msg.send",
    "msg.wait",
    "question.ask",
    "tree.status",
];
/// What a run grant may do in S5 (`RUN_GRANT_OPS`).
const RUN: &[&str] = &[
    "question.answer",
    "question.ask",
    "question.escalate",
    "question.get",
    "question.list",
];
/// What an executor session without a grant is refused, by its role or because the process stands in a
/// task's worktree: `assertCallerCanInvoke`, and in their handlers the terminals and, to a step's
/// worker without its credential, the questions.
const EXECUTOR_REFUSED: &[&str] = &[
    "discovery.network.set",
    "discovery.respond",
    "discovery.set",
    "files.search",
    "machine.rotate",
    "machine.set",
    "question.answer",
    "question.list",
    "session.agent.create",
    "session.agent.end",
    "session.agent.get",
    "session.agent.list",
    "session.agent.resume",
    "session.agent.retry",
    "session.create",
    "session.resume",
    "strategy.build",
    "task.hand_back",
    "task.takeover",
    "terminal.close",
    "terminal.create",
    "terminal.list",
    "terminal.rename",
];
/// Refused to the executor role here and answered by TypeScript, which checks only
/// `session.create` (SW5-3): the older, narrower native rule, kept until it is ruled on.
const EXECUTOR_ROLE_NARROWER: &[&str] = &[
    "session.attachment.prepare",
    "session.draft.create",
    "session.end",
    "session.file.read",
    "session.prepare",
];
/// Handlers that refuse an allowed caller for what it asks, as in TypeScript: (operation, text).
const HANDLER_REFUSALS: &[(&str, &str)] = &[
    ("msg.confirm", "Only the human confirms held messages"),
    ("msg.close", "Only the parent of"),
    ("msg.log", "outside your tree"),
    ("tree.status", "outside your tree"),
    ("client.control.claim", "Client control credential rejected"),
    ("question.escalate", "A run grant is required"),
];

type Env<'a> = Vec<(&'a str, &'a str)>;

fn stdio_as(sb: &mut Sandbox, env: &[(&str, &str)], asks: &[(String, Value)]) -> Vec<Value> {
    for (name, value) in env {
        sb.set_env(name, value);
    }
    let mut rpc = hello(sb);
    let replies = asks
        .iter()
        .map(|(op, params)| rpc.call(op, params.clone()))
        .collect();
    drop(rpc);
    for (name, _) in env {
        sb.unset_env(name);
    }
    replies
}

/// Whether the reply refuses the caller, rather than the request.
fn refuses_caller(op: &str, reply: &Value) -> bool {
    code(reply) == "not_allowed"
        && !HANDLER_REFUSALS
            .iter()
            .any(|(name, text)| *name == op && message(reply).contains(text))
}

/// Every caller shape against every S5 operation. The expected sides are TypeScript's
/// (`src/api/caller-policy.ts`, `authorizeWorkOperation`), so a forward that was closed did not
/// open an operation to anyone.
#[test]
fn every_s5_operation_checks_every_caller_with_the_core_off() {
    let mut sb = setup();
    let service = sb.serve_ready();
    let who = callers(&sb, &service);
    let (work, run, pet) = (who.work.clone(), who.run.clone(), who.enforcement.clone());
    let dead_work = format!("pwg_{}", "cd".repeat(32));
    let dead_run = format!("prg_{}", "cd".repeat(32));
    let asks: Vec<(String, Value)> = requests().into_iter().step_by(2).collect();
    let all: Vec<&str> = asks.iter().map(|(op, _)| op.as_str()).collect();
    let but = |allowed: &[&str]| -> Vec<&str> {
        all.iter()
            .copied()
            .filter(|op| !allowed.contains(op))
            .collect()
    };
    let role: Vec<&str> = [EXECUTOR_REFUSED, EXECUTOR_ROLE_NARROWER].concat();
    let executor = ("PACER_ROLE", "executor");
    let own = ("PACER_TASK_ID", TASK);
    // (caller, its environment, the operations it is refused)
    let table: Vec<(&str, Env, Vec<&str>)> = vec![
        ("person", vec![], vec![]),
        ("ambient task id", vec![own], vec![]),
        ("planner session", vec![("CLAUDECODE", "1")], vec![]),
        ("executor", vec![executor, own], role.clone()),
        (
            "work grant",
            vec![executor, own, ("PACER_WORK_GRANT", &work)],
            but(WORK),
        ),
        (
            "work grant alone",
            vec![("PACER_WORK_GRANT", &work)],
            but(&WORK
                .iter()
                .copied()
                .filter(|op| *op != "question.ask")
                .collect::<Vec<_>>()),
        ),
        (
            "work grant of another task",
            vec![
                executor,
                ("PACER_TASK_ID", FOREIGN),
                ("PACER_WORK_GRANT", &work),
            ],
            but(&[]),
        ),
        (
            "dead work grant",
            vec![executor, own, ("PACER_WORK_GRANT", &dead_work)],
            but(&[]),
        ),
        (
            "enforcement identity",
            vec![executor, own, ("PACER_ENFORCEMENT_TOKEN", &pet)],
            but(&["question.ask"]),
        ),
        (
            "orchestrator without a grant",
            vec![("PACER_ROLE", "orchestrator")],
            but(&[]),
        ),
        (
            "run planner",
            vec![("PACER_ROLE", "orchestrator"), ("PACER_RUN_GRANT", &run)],
            but(RUN),
        ),
        (
            "dead run grant",
            vec![
                ("PACER_ROLE", "orchestrator"),
                ("PACER_RUN_GRANT", &dead_run),
            ],
            but(&[]),
        ),
    ];
    let mut failures = Vec::new();
    let mut compare = |caller: &str, refused: &[&str], replies: &[Value]| {
        for ((op, _), reply) in asks.iter().zip(replies) {
            if refuses_caller(op, reply) != refused.contains(&op.as_str()) {
                failures.push(format!(
                    "{caller}: {op}: want refused={}, got {reply}",
                    refused.contains(&op.as_str())
                ));
            }
        }
    };
    for (caller, env, refused) in &table {
        let replies = stdio_as(&mut sb, env, &asks);
        compare(caller, refused, &replies);
    }
    // The same credentials as a bearer. A dead one is a 401, before the operation is looked at.
    for (caller, token, refused) in [
        ("http work grant", &work, but(WORK)),
        ("http run planner", &run, but(RUN)),
        ("http enforcement identity", &pet, but(&["question.ask"])),
    ] {
        let replies: Vec<Value> = asks
            .iter()
            .map(|(op, params)| {
                let reply = sb.http_with_token(&service, token, op, params.clone());
                // The door turns an enforcement identity away in plain text.
                serde_json::from_str(&reply.body).unwrap_or_else(|_| {
                    assert_eq!(reply.status, 403, "{op}: {}", reply.body);
                    json!({"error": {"code": "not_allowed", "message": reply.body}})
                })
            })
            .collect();
        compare(caller, &refused, &replies);
    }
    let mut dead = Vec::new();
    for token in [&dead_work, &dead_run] {
        for (op, params) in &asks {
            let reply = sb.http_with_token(&service, token, op, params.clone());
            // The host effects check the grant themselves first, as TypeScript's 403.
            let host = matches!(
                op.as_str(),
                "host.check" | "host.clean" | "host.repo.setup" | "host.terminal"
            ) && token.starts_with("pwg_");
            if reply.status != if host { 403 } else { 401 } {
                failures.push(format!(
                    "dead bearer: {op}: {} {}",
                    reply.status, reply.body
                ));
            }
        }
    }
    // An assistant turn's process gets the MCP server only.
    let out = sb.cli_with_env(&[("PACER_ASSISTANT_GRANT", "pag_x")], &["api", "--stdio"]);
    assert_eq!(out.code, 2, "{out:?}");
    // A task worktree as the process directory is an executor session.
    let worktree = sb
        .pacer_home()
        .join("worktrees/repo/t-20261215-120000-abcd");
    fs::create_dir_all(&worktree).unwrap();
    sb.set_cwd(worktree);
    let replies = stdio_as(&mut sb, &[own], &asks);
    failures.append(&mut dead);
    for ((op, _), reply) in asks.iter().zip(&replies) {
        if refuses_caller(op, reply) != EXECUTOR_REFUSED.contains(&op.as_str()) {
            failures.push(format!("task worktree: {op}: {reply}"));
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

/// The operations a live grant covers, on the grant's own task and run: one the door cannot run
/// would answer 503 here. With identifiers outside the grant the target check refuses first.
#[test]
fn what_a_grant_covers_is_answered_with_the_core_off() {
    let sb = setup();
    let service = sb.serve_ready();
    let who = callers(&sb, &service);
    let asked = sb.http_with_token(
        &service,
        &who.work,
        "question.ask",
        json!({"text": "Which?", "answerType": "single", "options": [{"value": "a"}, {"value": "b"}], "blocks": "branch"}),
    );
    assert_eq!(asked.status, 200, "{}", asked.body);
    let question = asked.json()["result"]["id"].clone();
    let me = format!("task:{TASK}");
    let work = [
        ("msg.inbox", json!({}), 200),
        ("msg.log", json!({"task": TASK}), 200),
        ("msg.policy", json!({}), 200),
        (
            "msg.policy",
            json!({"check": {"from": me, "to": "human", "kind": "message"}}),
            200,
        ),
        ("msg.read", json!({"ids": ["none"]}), 200),
        (
            "msg.send",
            json!({"to": "human", "kind": "message", "body": "hello"}),
            200,
        ),
        ("msg.wait", json!({"timeout_s": 1}), 200),
        ("tree.status", json!({"task": TASK}), 200),
        // A task cannot close itself; the refusal is the handler's.
        ("msg.close", json!({"task": TASK}), 403),
    ];
    let run = [
        ("question.list", json!({}), 200),
        ("question.list", json!({"run": who.run_id}), 200),
        ("question.get", json!({"id": question}), 200),
        (
            "question.escalate",
            json!({"id": question, "suggested": "a", "reason": "person", "expect_rev": 1}),
            200,
        ),
        (
            "question.answer",
            json!({"id": question, "answer": "a", "expect_rev": 9}),
            409,
        ),
        (
            "question.ask",
            json!({"text": "More?", "answerType": "text", "blocks": "nothing", "stepId": "worker"}),
            200,
        ),
    ];
    let asks = work
        .iter()
        .map(|ask| (&who.work, ask))
        .chain(run.iter().map(|ask| (&who.run, ask)));
    let mut failures = Vec::new();
    for (token, (op, params, status)) in asks {
        let reply = sb.http_with_token(&service, token, op, params.clone());
        let body: Value = serde_json::from_str(&reply.body).unwrap_or(Value::Null);
        failures.extend(not_native(op, params, reply.status, &body));
        if reply.status != *status {
            failures.push(format!(
                "{op} {params}: want {status}, got {} {}",
                reply.status, reply.body
            ));
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

/// Every job kind an operation starts has a handler of its own: a kind nobody registered is an
/// `unknown job kind`, and no kind answers a placeholder.
#[test]
fn every_job_an_s5_operation_starts_runs_natively() {
    let mut opts = Opts::core_off();
    opts.strategy_yaml = Some("planner: codex\naccounts:\n  codex: {kind: codex}\nhosts:\n  box:\n    ssh: box.invalid\n    repos:\n      github.com/o/r: /srv/r\nrunners:\n  codex: {}\nrouting:\n  - default: [codex]\n".into());
    let sb = setup_with(opts);
    for (key, value) in [
        ("remote.origin.url", "https://github.com/o/r.git"),
        ("user.name", "Fixture"),
        ("user.email", "fixture@example.test"),
    ] {
        let set = std::process::Command::new("git")
            .args(["config", key, value])
            .current_dir(sb.repo())
            .status()
            .unwrap();
        assert!(set.success());
    }
    let service = sb.serve_ready();
    let added = sb.http(&service, "repo.add", json!({"path": sb.repo()}));
    assert_eq!(added.status, 200, "{}", added.body);
    for (op, params, kind) in [
        ("host.check", json!({"alias": "box"}), "host.check"),
        ("host.clean", json!({"alias": "box"}), "host.clean"),
        (
            "host.repo.setup",
            json!({"alias": "box", "key": "github.com/o/r", "consent": true}),
            "host.repo.setup",
        ),
    ] {
        let reply = sb.http(&service, op, params);
        assert_eq!(reply.status, 200, "{op}: {}", reply.body);
        let job = reply.json()["result"]["job"].clone();
        assert_eq!(job["kind"], kind, "{op}: {job}");
        // The stub ssh fails, so the job ends; what matters is that its handler ran.
        let id = job["id"].as_str().unwrap().to_owned();
        assert!(
            sb.wait_until(std::time::Duration::from_secs(30), || {
                let job = sb.http(&service, "job.get", json!({"id": id})).json();
                job["result"]["state"] != "running"
            }),
            "{op} never ended"
        );
    }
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

/// Whether the ledger says a plain caller's minimal request forwards with the core on.
fn ledger(op: &str) -> Option<bool> {
    LEDGERS.iter().find_map(|text| {
        let doc: Value = serde_json::from_str(text).unwrap();
        let row = doc["operations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == op)?
            .clone();
        Some(
            row["status"] == "forwarded"
                || row["exception"]
                    .as_str()
                    .is_some_and(|reason| reason.contains("while the core is on every call")),
        )
    })
}

/// With the core on, an operation reaches the fake core for a plain caller exactly when its ledger
/// row says so, over both doors.
#[test]
fn s5_operations_forward_with_the_core_on_where_the_ledger_says() {
    let sb = setup_with(Opts::core_on());
    let service = sb.serve_ready();
    let mut rpc = hello(&sb);
    let probe = json!({"id": "q_abcdefghij"});
    let (http, reply) =
        forwards_eventually(|| sb.http(&service, "question.get", probe.clone()).body);
    assert!(http, "{reply}");
    let (stdio, reply) =
        forwards_eventually(|| rpc.call("question.get", probe.clone()).to_string());
    assert!(stdio, "{reply}");
    let mut failures = Vec::new();
    for (op, params) in requests().into_iter().step_by(2) {
        let Some(want) = ledger(&op) else {
            failures.push(format!("{op} has no ledger row"));
            continue;
        };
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
