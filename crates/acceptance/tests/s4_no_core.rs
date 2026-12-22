#![allow(clippy::unwrap_used, clippy::expect_used)]
//! SW4: no S4 operation (agents, service, update, setup, doctor, onboarding, desktop capture and the
//! retired desktop and apps surfaces) reaches the TypeScript core with it off. Every S4 operation in
//! the op catalog (the `desktop.update.*` operations are retired in release, decision D-2, and are
//! not swept) gets a minimal valid request and an edge request over HTTP and stdio in a core-off
//! sandbox. None may answer `unavailable` (the code a forward answers without a core) except the
//! fixed refusals listed below, and none may write the core-skip line (the sandbox checks on drop).
//! Inputs that refuse with a fixed text core-off are listed in `docs/testing/m3-sw4-divergences.md`.
//! With the core on, the inputs the ledger still forwards are proved to reach a fake core.
use pacer_acceptance::{Opts, Recipe, Rpc, Sandbox, Service};
use serde_json::{Map, Value, json};
use std::{collections::BTreeSet, fs};

const CATALOG: &str = include_str!("../../server-ops/src/op_catalog.json");
const SLICES: &str = include_str!("../../server-ops/src/op_slices.json");

/// S4 operations whose core-off answer is `unavailable` because their owner is not built here.
const KNOWN_UNAVAILABLE: &[(&str, &str)] = &[];

/// Native answers that carry the `unavailable` code: (operation, message).
const NATIVE_UNAVAILABLE: &[(&str, &str)] = &[];

/// A strategy the loader accepts, with the runners an Orca task directory can name.
const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  claude-code: {}\n  codex: {}\nrouting:\n  - default: [codex]\n";

fn setup_valid(strategy: &str) -> Sandbox {
    let sb = setup();
    fs::write(sb.pacer_home().join("strategy.yaml"), strategy).unwrap();
    sb
}

fn setup() -> Sandbox {
    setup_with(Opts::core_off())
}

fn setup_with(opts: Opts) -> Sandbox {
    let mut sb = Sandbox::new(opts);
    fs::create_dir_all(sb.pacer_home()).unwrap();
    for agent in ["claude", "codex", "grok", "cursor", "agy", "opencode"] {
        sb.stub(agent, Recipe::Ok);
    }
    fs::write(sb.home().join(".claude.json"), r#"{"oauthAccount":{}}"#).unwrap();
    fs::create_dir_all(sb.home().join(".codex")).unwrap();
    fs::write(sb.home().join(".codex/auth.json"), "{}").unwrap();
    // Nothing the sweep sends may reach a real feed, install or service manager: the release feed
    // is an empty directory, `update.apply` refuses to replace the running development binary
    // (after the install-method and caller checks, so the native apply path runs up to there)
    // and `service.install` refuses a development build.
    let feed = sb.scratch("release-feed");
    sb.set_env("PACER_RELEASE_BASE", feed.to_str().unwrap());
    sb
}

/// A value the schema accepts, as small as possible (`anyOf`/`oneOf` take the first branch).
fn sample(schema: &Value) -> Value {
    if let Some(c) = schema.get("const") {
        return c.clone();
    }
    if let Some(first) = schema["enum"].as_array().and_then(|e| e.first()) {
        return first.clone();
    }
    for key in ["anyOf", "oneOf"] {
        if let Some(first) = schema[key].as_array().and_then(|b| b.first()) {
            return sample(first);
        }
    }
    match schema["type"].as_str() {
        Some("object") => {
            let mut out = Map::new();
            for name in schema["required"].as_array().into_iter().flatten() {
                let name = name.as_str().unwrap();
                out.insert(name.into(), sample(&schema["properties"][name]));
            }
            Value::Object(out)
        }
        Some("array") => {
            let n = schema["minItems"].as_u64().unwrap_or(0) as usize;
            Value::Array((0..n).map(|_| sample(&schema["items"])).collect())
        }
        Some("string") => {
            let n = schema["minLength"].as_u64().unwrap_or(1).max(1) as usize;
            json!("a".repeat(n))
        }
        Some("integer") | Some("number") => json!(schema["minimum"].as_f64().unwrap_or(1.0) as i64),
        Some("boolean") => json!(false),
        _ => json!({}),
    }
}

/// The S4 operations the sweep covers: the slice minus the retired `desktop.update.*`.
fn s4_ops() -> Vec<String> {
    let slices: Value = serde_json::from_str(SLICES).unwrap();
    slices
        .as_object()
        .unwrap()
        .iter()
        .filter(|(op, slice)| *slice == "S4" && !op.starts_with("desktop.update."))
        .map(|(op, _)| op.clone())
        .collect()
}

/// Why `op` did not answer natively, if it did not.
fn not_native(
    sb: &Sandbox,
    service: &Service,
    op: &str,
    params: Value,
    what: &str,
) -> Option<String> {
    let reply = sb.http(service, op, params.clone());
    let body: Value = serde_json::from_str(&reply.body).unwrap_or(Value::Null);
    let code = body["error"]["code"].as_str().unwrap_or_default();
    let native_answer = NATIVE_UNAVAILABLE
        .iter()
        .any(|(name, message)| *name == op && body["error"]["message"].as_str() == Some(message));
    // `unknown_op` is an operation no registry serves: never a native answer.
    let unavailable = !native_answer
        && (code == "unavailable"
            || code == "unknown_op"
            || reply.status == 502
            || reply.status == 503);
    let empty = reply.status == 200 && body.get("result").is_none();
    (unavailable || empty).then(|| {
        format!(
            "{op} ({what}) did not answer natively with params {params}: {} {}",
            reply.status, reply.body
        )
    })
}

/// A schema-valid request built from edge values instead of minimal ones: every free string is an
/// identifier no store holds, a bounded number takes its maximum and a flag is set. Unlike an
/// unknown key, which a strict schema refuses before any handler runs, this reaches the handler
/// of every operation (an unknown id, name or repo, an out-of-the-way number).
fn edge_sample(schema: &Value) -> Value {
    if let Some(c) = schema.get("const") {
        return c.clone();
    }
    if let Some(last) = schema["enum"].as_array().and_then(|e| e.last()) {
        return last.clone();
    }
    for key in ["anyOf", "oneOf"] {
        if let Some(first) = schema[key].as_array().and_then(|b| b.first()) {
            return edge_sample(first);
        }
    }
    match schema["type"].as_str() {
        Some("object") => {
            let mut out = Map::new();
            for name in schema["required"].as_array().into_iter().flatten() {
                let name = name.as_str().unwrap();
                out.insert(name.into(), edge_sample(&schema["properties"][name]));
            }
            Value::Object(out)
        }
        Some("array") => {
            let n = schema["minItems"].as_u64().unwrap_or(0).max(1) as usize;
            Value::Array((0..n).map(|_| edge_sample(&schema["items"])).collect())
        }
        Some("string") => {
            let min = schema["minLength"].as_u64().unwrap_or(1) as usize;
            let mut text = String::from("edge-missing-0000");
            while text.len() < min {
                text.push('x');
            }
            if let Some(max) = schema["maxLength"].as_u64() {
                text.truncate(max as usize);
            }
            json!(text)
        }
        Some("integer") | Some("number") => json!(
            schema["maximum"]
                .as_f64()
                .or(schema["minimum"].as_f64())
                .unwrap_or(1.0) as i64
        ),
        Some("boolean") => json!(true),
        _ => json!({}),
    }
}

/// A reply that did not reach a handler: the transport's schema refusal of an unknown key.
fn schema_refused(body: &str) -> bool {
    body.contains("Unrecognized key") || body.contains("unknown key")
}

#[test]
fn the_unavailable_list_names_real_s4_operations() {
    let s4: BTreeSet<String> = s4_ops().into_iter().collect();
    let catalog: Value = serde_json::from_str(CATALOG).unwrap();
    for (op, owner) in KNOWN_UNAVAILABLE {
        assert!(s4.contains(*op), "{op} ({owner}) is not an S4 operation");
        assert!(catalog.get(*op).is_some(), "{op} is not in the op catalog");
    }
    assert!(s4.len() >= 30, "the S4 slice looks truncated: {}", s4.len());
}

#[test]
fn every_s4_operation_answers_with_the_core_off() {
    let sb = setup();
    let service = sb.serve_ready();
    let catalog: Value = serde_json::from_str(CATALOG).unwrap();
    let skipped: BTreeSet<&str> = KNOWN_UNAVAILABLE.iter().map(|(op, _)| *op).collect();
    let mut failures = Vec::new();
    let mut edges: Vec<(String, Value)> = Vec::new();
    for op in s4_ops() {
        if skipped.contains(op.as_str()) {
            continue;
        }
        let schema = &catalog[&op]["params"];
        let edge = edge_sample(schema);
        for (params, what) in [(sample(schema), "minimal"), (edge.clone(), "edge")] {
            if let Some(failure) = not_native(&sb, &service, &op, params, what) {
                failures.push(failure);
            }
        }
        let reply = sb.http(&service, &op, edge.clone());
        if schema_refused(&reply.body) {
            failures.push(format!(
                "{op}: the edge request {edge} did not reach the handler: {}",
                reply.body
            ));
        }
        edges.push((op, edge));
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert!(
        edges.len() >= 28,
        "only {} operations were exercised",
        edges.len()
    );

    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    for (op, edge) in &edges {
        let reply = rpc.call(op, edge.clone());
        let code = reply["error"]["data"]["code"].as_str().unwrap_or_default();
        assert!(
            code != "unavailable" && code != "unknown_op",
            "{op} {edge}: {reply}"
        );
        assert!(!schema_refused(&reply.to_string()), "{op} {edge}: {reply}");
    }
    assert_eq!(rpc.finish(), Some(0));
}

/// The inputs the predicates in `pacer-install`, `pacer-update` and `pacer-server-ops` used to hand
/// to a core that is not there: a work-grant caller, and a task worktree as the process directory
/// (SW4-1 to SW4-3). Each answers natively with the core off, over stdio and over HTTP, and none
/// writes the core-skip line.
const GRANT_OPS: &[(&str, &str)] = &[
    ("agent.preview", r#"{"agent":"claude-code"}"#),
    ("agent.connect", r#"{"agent":"claude-code","consent":true}"#),
    ("agent.undo", r#"{"agent":"claude-code"}"#),
    ("agent.disconnect", r#"{"agent":"claude-code"}"#),
    ("agent.detect", r#"{}"#),
    ("service.install", r#"{"consent":true}"#),
    ("update.apply", r#"{}"#),
    ("service.handover", r#"{}"#),
    ("service.work", r#"{}"#),
    ("service.status", r#"{}"#),
    ("update.check", r#"{}"#),
    ("onboarding.try", r#"{}"#),
    ("doctor.run", r#"{}"#),
    ("setup.check", r#"{}"#),
    ("setup.health", r#"{}"#),
    ("setup.skip", r#"{}"#),
    ("setup.init", r#"{"planner":"claude-code"}"#),
    ("desktop.reconcile.request", r#"{}"#),
    ("desktop.reconcile.cancel", r#"{}"#),
];

/// What a caller shape must get back with the core off.
#[derive(Clone, Copy)]
enum Expect {
    /// A native result.
    Result,
    /// A native refusal: the code and the start of its message.
    Refused(&'static str, &'static str),
}

fn answer_mismatch(reply: &Value, expect: Expect, what: &str) -> Option<String> {
    let code = reply["error"]["data"]["code"]
        .as_str()
        .or(reply["error"]["code"].as_str())
        .unwrap_or_default();
    match expect {
        Expect::Result => (!reply["error"].is_null() || reply["result"].is_null())
            .then(|| format!("{what}: want a result, got {reply}")),
        Expect::Refused(want, prefix) => {
            let message = reply["error"]["message"].as_str().unwrap_or_default();
            (!(code == want && message.starts_with(prefix)))
                .then(|| format!("{what}: want {want} {prefix:?}, got {reply}"))
        }
    }
}

/// Every mismatch is collected, so one run shows the whole table.
#[derive(Default)]
struct Answers(Vec<String>);
impl Answers {
    fn check(&mut self, reply: &Value, expect: Expect, what: &str) {
        self.0.extend(answer_mismatch(reply, expect, what));
    }
    fn done(self) {
        assert!(self.0.is_empty(), "\n{}", self.0.join("\n"));
    }
}

const GRANT_REFUSAL: Expect =
    Expect::Refused("not_allowed", "Operation is not allowed by this work grant");
const EXECUTOR: Expect = Expect::Refused("not_allowed", "PACER_ROLE=executor");

#[test]
fn a_work_grant_caller_is_refused_natively_with_the_core_off() {
    let mut sb = setup();
    let (tid, token) = work_grant(&sb);
    sb.set_env("PACER_WORK_GRANT", &token);
    sb.set_env("PACER_TASK_ID", &tid);
    let mut out = Answers::default();
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    for (op, params) in GRANT_OPS {
        let params: Value = serde_json::from_str(params).unwrap();
        let reply = rpc.call(op, params.clone());
        out.check(
            &reply,
            if *op == "onboarding.try" {
                EXECUTOR
            } else {
                GRANT_REFUSAL
            },
            &format!("{op} {params}"),
        );
    }
    assert_eq!(rpc.finish(), Some(0));
    out.done();
}

/// The directories a task worktree can be: pacer's own (`<home>/worktrees/<repo>/<task id>`) and an
/// Orca one (`.../orca/workspaces/<ws>/pacer-<task id>-<provider>`, the provider a runner of the
/// strategy).
fn task_worktrees(sb: &Sandbox) -> Vec<(&'static str, std::path::PathBuf)> {
    let own = sb
        .pacer_home()
        .join("worktrees/repo/t-20261215-120000-abcd");
    fs::create_dir_all(&own).unwrap();
    let orca = sb
        .scratch("orca-root")
        .join("orca/workspaces/ws/pacer-t-20261215-120000-abcd-codex");
    fs::create_dir_all(&orca).unwrap();
    vec![("own", own), ("orca", orca)]
}

/// Over stdio the caller table treats a task worktree as an executor session and refuses what is
/// closed to executors with the reference text.
fn stdio_expectation(op: &str) -> Expect {
    match op {
        "agent.connect"
        | "agent.undo"
        | "agent.disconnect"
        | "service.install"
        | "update.apply"
        | "service.handover"
        | "setup.skip"
        | "onboarding.try"
        | "desktop.reconcile.request"
        | "desktop.reconcile.cancel" => EXECUTOR,
        _ => Expect::Result,
    }
}

/// Over HTTP the service answers whoever calls (TypeScript checks the executor in its clients):
/// the answer is the operation's own, including its own refusals.
fn http_expectation(op: &str) -> Expect {
    match op {
        "agent.undo" => Expect::Refused("not_allowed", "undoing a repair requires consent"),
        "onboarding.try" => EXECUTOR,
        "service.install" => Expect::Refused("not_allowed", "Refusing development service command"),
        "update.apply" => Expect::Refused(
            "not_allowed",
            "refusing to replace the running updater executable",
        ),
        "desktop.reconcile.request" | "desktop.reconcile.cancel" => {
            Expect::Refused("not_allowed", "retired in this version")
        }
        _ => Expect::Result,
    }
}

#[test]
fn a_task_worktree_as_the_process_directory_is_answered_natively_with_the_core_off() {
    for kind in ["own", "orca"] {
        let mut sb = setup_valid(STRATEGY);
        let dirs = task_worktrees(&sb);
        let dir = dirs.iter().find(|(k, _)| *k == kind).unwrap().1.clone();
        sb.set_cwd(dir);
        let service = sb.serve_ready();
        let mut out = Answers::default();
        let mut rpc = sb.stdio();
        rpc.call("hello", json!({"protocol": 3}));
        for (op, params) in GRANT_OPS {
            let params: Value = serde_json::from_str(params).unwrap();
            let http = sb.http(&service, op, params.clone());
            let body: Value = serde_json::from_str(&http.body).unwrap_or(Value::Null);
            out.check(
                &body,
                http_expectation(op),
                &format!("{kind} http {op} {params}"),
            );
            let reply = rpc.call(op, params.clone());
            out.check(
                &reply,
                stdio_expectation(op),
                &format!("{kind} stdio {op} {params}"),
            );
        }
        assert_eq!(rpc.finish(), Some(0));
        out.done();
    }
}

/// With an install copy of the binary (never the shared build), `update.apply` passes the caller
/// and install-method checks and starts its job, the native path the sweep's development binary
/// cannot reach; the job is stopped by its own pid at the end.
#[cfg(feature = "test-seams")]
#[test]
fn update_apply_starts_its_job_from_an_install_copy_with_the_core_off() {
    let mut sb = setup();
    let install = sb.use_install_copy();
    sb.set_env("PACER_BIN", install.to_str().unwrap());
    for tool in ["launchctl", "systemctl", "codesign", "security"] {
        sb.stub_script(tool, "#!/bin/sh\nexit 97\n");
    }
    let service = sb.serve_ready();
    let reply = sb.http(&service, "update.apply", json!({}));
    assert_eq!(reply.status, 200, "{}", reply.body);
    let job = reply.json()["result"]["job"].clone();
    let id = job["id"].as_str().unwrap().to_owned();
    let file = sb
        .pacer_home()
        .join("state/jobs")
        .join(format!("{id}.json"));
    let read = || -> Value {
        fs::read(&file)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    };
    assert_eq!(read()["kind"], "update.apply");
    if let Some(pid) = read()["pid"]
        .as_i64()
        .and_then(|p| i32::try_from(p).ok())
        .filter(|p| *p > 0)
        && read()["state"] == "running"
    {
        let _ = nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(pid),
            nix::sys::signal::Signal::SIGKILL,
        );
    }
}

/// A one-shot Ollama stand-in: answers `GET /api/tags` `count` times with one model.
fn ollama_stand_in(count: usize) -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    std::thread::spawn(move || {
        for _ in 0..count {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            let body = r#"{"models":[{"name":"llama3:8b"}]}"#;
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    addr
}

/// `setup.init` asks the CLIs on `PATH` and the Ollama server at `OLLAMA_HOST` what to build a
/// starter strategy from; with the core off it answers both itself (SW4-4), over HTTP and stdio.
#[test]
fn setup_init_detects_the_local_tools_with_the_core_off() {
    for door in ["http", "stdio"] {
        let mut sb = setup();
        sb.stub("ollama", Recipe::Ok);
        sb.set_env("OLLAMA_HOST", &ollama_stand_in(1));
        let service = sb.serve_ready();
        let params = json!({"planner": "claude-code"});
        let reply = if door == "http" {
            let reply = sb.http(&service, "setup.init", params);
            assert_eq!(reply.status, 200, "{}", reply.body);
            reply.json()
        } else {
            let mut rpc = sb.stdio();
            rpc.call("hello", json!({"protocol": 3}));
            let reply = rpc.call("setup.init", params);
            assert_eq!(rpc.finish(), Some(0));
            reply
        };
        assert!(reply["result"].is_object(), "{door}: {reply}");
        let strategy = fs::read_to_string(sb.pacer_home().join("strategy.yaml")).unwrap();
        assert!(strategy.contains("ollama/llama3:8b"), "{door}: {strategy}");
    }
}

/// Strategies under which no native planner is found for the request: the canonical bundle is
/// disabled, and the strategy or plugin config cannot be read (SW4-2).
fn no_planner_strategies() -> Vec<(&'static str, String)> {
    vec![
        (
            "bundle off",
            format!("{STRATEGY}plugins:\n  disabled: [pacer-planners]\n"),
        ),
        ("unreadable", "planner: [\n".to_owned()),
    ]
}

/// With no planner to serve the agent: `agent.undo` has no record to restore (`not_found`, as the
/// reference words it), the others report the plugin unavailable.
fn no_planner_expectation(what: &str, op: &str, http: bool) -> Expect {
    let unreadable = what == "unreadable";
    if op == "agent.undo" {
        Expect::Refused("not_found", "No pacer repair is recorded for claude-code")
    } else if op == "agent.disconnect" && http && !unreadable {
        // The service process hosts the plugins, so removal by record needs no plugin and
        // nothing recorded removes nothing; a stdio process has no host (SW4-2).
        Expect::Result
    } else if op == "agent.detect" && unreadable {
        Expect::Refused("internal", "invalid strategy")
    } else if op == "agent.detect" {
        Expect::Refused("plugin_unavailable", "planner detection plugin unavailable")
    } else {
        Expect::Refused("plugin_unavailable", "planner plugin unavailable")
    }
}

#[test]
fn agent_operations_without_a_native_planner_answer_with_the_core_off() {
    for (what, strategy) in no_planner_strategies() {
        let sb = setup_valid(&strategy);
        let service = sb.serve_ready();
        let mut out = Answers::default();
        let mut rpc = sb.stdio();
        rpc.call("hello", json!({"protocol": 3}));
        for (op, params) in GRANT_OPS.iter().filter(|(op, _)| op.starts_with("agent.")) {
            let mut params: Value = serde_json::from_str(params).unwrap();
            if *op == "agent.undo" {
                // The reference refuses a missing revision before looking for a record.
                let bare = json!({"agent": "claude-code", "consent": true});
                let conflict = Expect::Refused("conflict", "The undo target changed after preview");
                let http = sb.http(&service, op, bare.clone());
                let body: Value = serde_json::from_str(&http.body).unwrap_or(Value::Null);
                out.check(
                    &body,
                    conflict,
                    &format!("{what} http {op} without a revision"),
                );
                let reply = rpc.call(op, bare);
                out.check(
                    &reply,
                    conflict,
                    &format!("{what} stdio {op} without a revision"),
                );
                // Past the consent and revision checks, so the missing record is what answers.
                params = json!({"agent": "claude-code", "consent": true, "preview_revision": "r"});
            }
            let http = sb.http(&service, op, params.clone());
            let body: Value = serde_json::from_str(&http.body).unwrap_or(Value::Null);
            out.check(
                &body,
                no_planner_expectation(what, op, true),
                &format!("{what} http {op} {params}"),
            );
            let reply = rpc.call(op, params.clone());
            out.check(
                &reply,
                no_planner_expectation(what, op, false),
                &format!("{what} stdio {op} {params}"),
            );
        }
        assert_eq!(rpc.finish(), Some(0));
        out.done();
    }
}

fn forwarded_to_fake_core(body: &str) -> bool {
    body.contains("\"core\":\"fake\"") || body.contains("\"core\": \"fake\"")
}

fn now_s() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

/// A running task in the sandbox's store and a work grant for it: (task id, token).
fn work_grant(sb: &Sandbox) -> (String, String) {
    let tid = "t-20261215-120000-abcd";
    let now = now_s();
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
    store
        .insert(
            &json!({"id": tid, "rev": 1, "state": "running", "createdAt": now,
                "brief": {"repo": sb.repo(), "goal": "work"}, "attempts": [],
                "worktree": sb.repo(), "executor": "codex"}),
            now,
        )
        .unwrap();
    let mut state = pacer_lifecycle::AdmissionState::open(sb.pacer_home()).unwrap();
    state
        .tasks
        .connection()
        .unwrap()
        .execute(
            "INSERT INTO work_nodes(task_id,parent_id,root_id,depth,options,dependencies) VALUES(?,NULL,?,0,?, '[]')",
            rusqlite::params![tid, tid, json!({"allowDelegation": true}).to_string()],
        )
        .unwrap();
    let token =
        pacer_lifecycle::work_grants::issue_work_grant(store.connection().unwrap(), tid, 1, now)
            .unwrap();
    (tid.to_owned(), token)
}

/// Core-on operations that still reach the core for some input, with the reason: the selective
/// rows of the ledger. Every other S4 operation answers natively for the sweep's requests with
/// the core on.
fn may_forward_core_on(op: &str) -> bool {
    selective_s4_ops().iter().any(|selective| selective == op)
}

/// The S4 operations whose ledger row is `selective`.
fn selective_s4_ops() -> Vec<String> {
    let s4: BTreeSet<String> = s4_ops().into_iter().collect();
    let mut out = Vec::new();
    for ledger in [
        include_str!("../../../docs/testing/m2-ledger/agent.json"),
        include_str!("../../../docs/testing/m2-ledger/apps.json"),
        include_str!("../../../docs/testing/m2-ledger/desktop.json"),
        include_str!("../../../docs/testing/m2-ledger/doctor.json"),
        include_str!("../../../docs/testing/m2-ledger/onboarding.json"),
        include_str!("../../../docs/testing/m2-ledger/service.json"),
        include_str!("../../../docs/testing/m2-ledger/setup.json"),
        include_str!("../../../docs/testing/m2-ledger/update.json"),
    ] {
        let doc: Value = serde_json::from_str(ledger).unwrap();
        for op in doc["operations"].as_array().unwrap() {
            let name = op["name"].as_str().unwrap();
            if op["status"] == "selective" && s4.contains(name) {
                out.push(name.to_owned());
            }
        }
    }
    out
}

/// With the core on, the sweep's requests reach the fake core only for operations the ledger
/// names (the selective rows); every other S4 operation is native.
#[test]
fn s4_operations_forward_with_the_core_on_only_where_the_ledger_says() {
    let sb = setup_with(Opts::core_on());
    let service = sb.serve_ready();
    let catalog: Value = serde_json::from_str(CATALOG).unwrap();
    let mut failures = Vec::new();
    let mut forwarded: BTreeSet<String> = BTreeSet::new();
    let mut edges: Vec<(String, Value)> = Vec::new();
    for op in s4_ops() {
        let schema = &catalog[&op]["params"];
        let edge = edge_sample(schema);
        for params in [sample(schema), edge.clone()] {
            if forwarded_to_fake_core(&sb.http(&service, &op, params).body) {
                forwarded.insert(op.clone());
            }
        }
        edges.push((op, edge));
    }
    for op in &forwarded {
        if !may_forward_core_on(op) {
            failures.push(format!(
                "{op} reached the core and the ledger does not say it may"
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    // The same requests over stdio agree.
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let mut over_stdio: BTreeSet<String> = BTreeSet::new();
    for (op, edge) in &edges {
        let reply = rpc.call(op, edge.clone());
        if forwarded_to_fake_core(&reply.to_string()) {
            over_stdio.insert(op.clone());
            if !may_forward_core_on(op) {
                failures.push(format!("{op} {edge} reached the core over stdio: {reply}"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert_eq!(rpc.finish(), Some(0));
}

/// A forward needs the fake core attached; a slow machine can answer the first request while it
/// is still starting, so a request that did not reach it is asked again for a few seconds.
fn forwards_eventually(mut ask: impl FnMut() -> String) -> (bool, String) {
    let mut reply = String::new();
    for _ in 0..40 {
        reply = ask();
        if forwarded_to_fake_core(&reply) {
            return (true, reply);
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    (false, reply)
}

fn assert_forwards(sb: &Sandbox, service: &Service, rpc: &mut Rpc, op: &str, params: Value) {
    let (http, http_reply) = forwards_eventually(|| sb.http(service, op, params.clone()).body);
    let (stdio, stdio_reply) = forwards_eventually(|| rpc.call(op, params.clone()).to_string());
    assert_eq!(
        (http, stdio),
        (true, true),
        "{op} {params} should forward (http, stdio): {http_reply} {stdio_reply}"
    );
}

/// The selective S4 rows whose forward the fake core cannot show on this host: the three
/// setup and doctor replies Rust composes from facts the core supplies over an effects bridge (an
/// empty fact set reads like a native one; the `setup`, `doctor` and `onboarding` suites cover
/// them), and `service.status`, which forwards only on a macOS fixture build or a platform that
/// is neither macOS nor Linux (UNVERIFIED on this Linux host).
const UNPROVEN_HERE: &[&str] = &["service.status"];

/// Every selective S4 ledger row still has an input that reaches the core while it is on, so a row
/// cannot outlive its reason (and `may_forward_core_on` cannot hide a regression). A planner the
/// service cannot serve (the canonical bundle disabled) hands the agent operations on, and a
/// process directory that is one of pacer's own task worktrees hands them, the install and the
/// update on.
#[test]
fn every_selective_s4_operation_still_forwards_with_the_core_on() {
    let mut proven: BTreeSet<String> = BTreeSet::new();
    let sb = setup_with(Opts::core_on());
    fs::write(
        sb.pacer_home().join("strategy.yaml"),
        "planner: claude-code\nplugins:\n  disabled: [pacer-planners]\n",
    )
    .unwrap();
    let service = sb.serve_ready();
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    for (op, params) in [
        ("agent.preview", json!({"agent": "claude-code"})),
        (
            "agent.connect",
            json!({"agent": "claude-code", "consent": true}),
        ),
        (
            "agent.undo",
            json!({"agent": "claude-code", "consent": true}),
        ),
        ("agent.disconnect", json!({"agent": "claude-code"})),
        ("agent.detect", json!({})),
        ("service.install", json!({"consent": true})),
    ] {
        assert_forwards(&sb, &service, &mut rpc, op, params);
        proven.insert(op.to_owned());
    }
    drop(rpc);
    drop(service);
    drop(sb);
    // A task worktree as the service's directory: the HTTP door hands the update on.
    let mut sb = setup_with(Opts::core_on());
    let worktree = task_worktrees(&sb).remove(0).1;
    sb.set_cwd(worktree);
    let service = sb.serve_ready();
    let (forwarded, reply) =
        forwards_eventually(|| sb.http(&service, "update.apply", json!({})).body);
    assert!(forwarded, "{reply}");
    proven.insert("update.apply".to_owned());
    drop(service);
    drop(sb);
    for op in UNPROVEN_HERE {
        proven.insert((*op).to_owned());
    }
    let expected: BTreeSet<String> = selective_s4_ops()
        .into_iter()
        .filter(|op| !op.starts_with("desktop.update."))
        .collect();
    assert_eq!(
        proven, expected,
        "a selective S4 row has no proven forward, or the reverse"
    );
}

/// The S4 operations the ledger now calls native answer natively for a plain caller with the core
/// on, over both doors (the apps and reconcile refusals, the setup skip, the update check and the
/// handover), so a row cannot claim more than the code does.
#[test]
fn the_native_s4_rows_do_not_forward_with_the_core_on() {
    let sb = setup_with(Opts::core_on());
    let service = sb.serve_ready();
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    // Prove the fake core is attached on both doors first, with an operation that forwards (no
    // planner serves the agent), so "not forwarded" below cannot be a core that is not there.
    let strategy = sb.pacer_home().join("strategy.yaml");
    fs::write(
        &strategy,
        format!("{STRATEGY}plugins:\n  disabled: [pacer-planners]\n"),
    )
    .unwrap();
    assert_forwards(
        &sb,
        &service,
        &mut rpc,
        "agent.preview",
        json!({"agent": "claude-code"}),
    );
    fs::remove_file(&strategy).unwrap();
    for op in [
        "apps.add",
        "apps.list",
        "apps.open",
        "apps.remove",
        "apps.update",
        "desktop.reconcile.request",
        "desktop.reconcile.cancel",
        "setup.skip",
        "update.check",
        "service.handover",
        "service.work",
        "doctor.run",
        "setup.check",
        "setup.health",
        "onboarding.try",
    ] {
        let schema = &serde_json::from_str::<Value>(CATALOG).unwrap()[op]["params"];
        assert_native(&sb, &service, &mut rpc, op, edge_sample(schema));
        assert_native(&sb, &service, &mut rpc, op, sample(schema));
    }
    assert_eq!(rpc.finish(), Some(0));
}

fn assert_native(sb: &Sandbox, service: &Service, rpc: &mut Rpc, op: &str, params: Value) {
    let http = forwarded_to_fake_core(&sb.http(service, op, params.clone()).body);
    let stdio = forwarded_to_fake_core(&rpc.call(op, params.clone()).to_string());
    assert_eq!(
        (http, stdio),
        (false, false),
        "{op} {params} should answer natively (http, stdio)"
    );
}
