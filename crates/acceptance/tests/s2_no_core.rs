#![allow(clippy::unwrap_used, clippy::expect_used)]
//! SW2: no S2 operation (accounts, runners, executors, plugins) reaches the TypeScript core with it
//! off. Every S2 operation in the op catalog gets a minimal valid request and an edge request
//! over HTTP and stdio in a core-off sandbox. None may answer `unavailable` (the code a forward
//! answers without a core) and none may write the core-skip line (the sandbox checks on drop).
//! Inputs that refuse with a fixed text core-off are listed in `docs/testing/m3-sw2-divergences.md`.
//! With the core on, the inputs the ledger still forwards are proved to reach a fake core.
use pacer_acceptance::{Opts, Recipe, Rpc, Sandbox, Service};
use serde_json::{Map, Value, json};
use std::{collections::BTreeSet, fs};

const CATALOG: &str = include_str!("../../server-ops/src/op_catalog.json");
const SLICES: &str = include_str!("../../server-ops/src/op_slices.json");

/// S2 operations whose core-off answer is `unavailable` because their owner is not built here.
const KNOWN_UNAVAILABLE: &[(&str, &str)] = &[];

/// Native answers that carry the `unavailable` code (none in S2).
const NATIVE_UNAVAILABLE: &[(&str, &str)] = &[];

const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  claude-code: {}\n  codex: {}\nrouting:\n  - default: [codex]\n";

fn setup() -> Sandbox {
    setup_with(Opts::core_off())
}

fn setup_with(opts: Opts) -> Sandbox {
    let sb = Sandbox::new(opts);
    fs::create_dir_all(sb.pacer_home()).unwrap();
    fs::write(sb.pacer_home().join("strategy.yaml"), STRATEGY).unwrap();
    for agent in ["claude", "codex", "grok", "cursor", "agy", "opencode"] {
        sb.stub(agent, Recipe::Ok);
    }
    fs::write(sb.home().join(".claude.json"), r#"{"oauthAccount":{}}"#).unwrap();
    fs::create_dir_all(sb.home().join(".codex")).unwrap();
    fs::write(sb.home().join(".codex/auth.json"), "{}").unwrap();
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

fn s2_ops() -> Vec<String> {
    let slices: Value = serde_json::from_str(SLICES).unwrap();
    slices
        .as_object()
        .unwrap()
        .iter()
        .filter(|(_, slice)| *slice == "S2")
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
    let unavailable =
        !native_answer && (code == "unavailable" || reply.status == 502 || reply.status == 503);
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

/// The catalog-driven check: a minimal valid request and an edge request for every S2 operation

#[test]
fn the_unavailable_list_names_real_s2_operations() {
    let s2: BTreeSet<String> = s2_ops().into_iter().collect();
    let catalog: Value = serde_json::from_str(CATALOG).unwrap();
    for (op, owner) in KNOWN_UNAVAILABLE {
        assert!(s2.contains(*op), "{op} ({owner}) is not an S2 operation");
        assert!(catalog.get(*op).is_some(), "{op} is not in the op catalog");
    }
    assert!(s2.len() >= 31, "the S2 slice looks truncated: {}", s2.len());
}

#[test]
fn every_s2_operation_answers_with_the_core_off() {
    let sb = setup();
    let service = sb.serve_ready();
    let catalog: Value = serde_json::from_str(CATALOG).unwrap();
    let skipped: BTreeSet<&str> = KNOWN_UNAVAILABLE.iter().map(|(op, _)| *op).collect();
    let mut failures = Vec::new();
    let mut edges: Vec<(String, Value)> = Vec::new();
    for op in s2_ops() {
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
        assert!(code != "unavailable", "{op} {edge}: {reply}");
        assert!(!schema_refused(&reply.to_string()), "{op} {edge}: {reply}");
    }
    assert_eq!(rpc.finish(), Some(0));
}

/// An endpoint account with a managed connection, an OpenCode provider account, an external one,
/// a runner on a host and one runner per account.
const RICH: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\n  ep:\n    kind: endpoint\n    usage: unmetered\n    connection:\n      api: openai-compatible\n      base_url: https://example.test/v1\n      key: file\n      models: [{id: m1, context: 1000, output: 100, tools: true}]\n  oc: {kind: endpoint, source: opencode, provider: acme, usage: metered}\nhosts:\n  box: {ssh: box.invalid}\nrunners:\n  claude-code: {}\n  codex: {}\n  codex@box: {}\n  \"opencode#ep\": {model: pacer-ep/m1}\n  \"opencode#oc\": {model: acme/one}\nrouting:\n  - default: [claude-code, codex]\n";

fn setup_rich(opts: Opts, strategy: &str) -> Sandbox {
    let sb = setup_with(opts);
    fs::write(sb.pacer_home().join("strategy.yaml"), strategy).unwrap();
    sb
}

fn error_code(sb: &Sandbox, service: &Service, op: &str, params: Value) -> (u16, String, String) {
    let reply = sb.http(service, op, params);
    let body: Value = serde_json::from_str(&reply.body).unwrap_or(Value::Null);
    (
        reply.status,
        body["error"]["code"].as_str().unwrap_or("").to_owned(),
        body["error"]["message"].as_str().unwrap_or("").to_owned(),
    )
}

/// The inputs the predicates in `pacer-config-ops` used to hand to a core that is not there
/// (SW2-1 to SW2-3): each answers natively, over HTTP and stdio, and none writes the core-skip line.
#[test]
fn inputs_that_forwarded_answer_natively_with_the_core_off() {
    let sb = setup_rich(Opts::core_off(), RICH);
    let service = sb.serve_ready();
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let cases: Vec<(&str, Value, &str, &str)> = vec![
        // SW2-2: an inherited object key is no runner.
        (
            "runner.check",
            json!({"id": "constructor"}),
            "unknown_executor",
            "unknown runner constructor",
        ),
        (
            "runner.check",
            json!({"id": "__proto__"}),
            "unknown_executor",
            "unknown runner __proto__",
        ),
        // SW2-3: nor a runner whose models can be listed.
        (
            "executor.models.available",
            json!({"runner": "constructor"}),
            "invalid_input",
            "unknown runner constructor",
        ),
        (
            "executor.models.available",
            json!({"runner": "toString", "refresh": true}),
            "invalid_input",
            "unknown runner toString",
        ),
    ];
    for (op, params, code, message) in cases {
        let (status, got_code, got_message) = error_code(&sb, &service, op, params.clone());
        assert_eq!(
            (got_code.as_str(), got_message.as_str()),
            (code, message),
            "{op} {params} http {status}"
        );
        let reply = rpc.call(op, params.clone());
        assert_eq!(
            reply["error"]["data"]["code"], code,
            "{op} {params}: {reply}"
        );
        assert_eq!(reply["error"]["message"], message, "{op} {params}: {reply}");
    }
    // Listings that never needed the core: an endpoint's connection, an OpenCode account with no
    // listing, an agent with no saved model list.
    for runner in ["opencode#ep", "opencode#oc", "codex", "claude-code"] {
        let reply = sb.http(
            &service,
            "executor.models.available",
            json!({"runner": runner}),
        );
        assert_eq!(reply.status, 200, "{runner}: {}", reply.body);
        assert_eq!(reply.json()["result"]["runner"], runner);
    }
    // The check job of a runner on a host is a fixed refusal (SW2-4); a configured runner starts it.
    let (status, code, message) =
        error_code(&sb, &service, "runner.check", json!({"id": "codex@box"}));
    assert_eq!((status, code.as_str()), (503, "unavailable"));
    assert!(message.contains("host runner (S2.10)"), "{message}");
    let reply = sb.http(&service, "runner.check", json!({"id": "codex"}));
    assert_eq!(reply.status, 200, "{}", reply.body);
    assert_eq!(rpc.finish(), Some(0));
}

/// A strategy the parser rejects: every S2 operation that reads it answers in the loader's words
/// instead of forwarding (SW2-1 to SW2-3), with no core-skip line.
#[test]
fn an_unreadable_strategy_is_refused_natively_with_the_core_off() {
    let sb = setup_rich(Opts::core_off(), "planner: [\n");
    let service = sb.serve_ready();
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let cases: Vec<(&str, Value)> = vec![
        (
            "runner.add",
            json!({"agent": "codex", "account": "codex", "test": false}),
        ),
        ("runner.add", json!({"agent": "codex", "account": "codex"})),
        ("runner.check", json!({"id": "codex"})),
        ("executor.models.available", json!({"runner": "codex"})),
        (
            "executor.models.available",
            json!({"runner": "constructor"}),
        ),
        ("account.set", json!({"name": "claude", "allow_paid": true})),
        ("account.test", json!({"name": "ep"})),
        ("account.models", json!({"name": "ep"})),
        ("account.remove", json!({"name": "ep"})),
        ("executor.setup.candidates", json!({})),
    ];
    for (op, params) in cases {
        let (status, code, message) = error_code(&sb, &service, op, params.clone());
        assert!(
            status >= 400 && status != 502 && status != 503,
            "{op} {params}: {status} {code} {message}"
        );
        assert!(
            code != "unavailable",
            "{op} {params}: {status} {code} {message}"
        );
        assert!(!message.is_empty(), "{op} {params}");
        let reply = rpc.call(op, params.clone());
        assert!(
            reply["error"]["data"]["code"] != "unavailable",
            "{op} {params}: {reply}"
        );
    }
    assert_eq!(rpc.finish(), Some(0));
}

/// A caller that holds a work grant reaches the setup operations natively with the core off (the
/// `setup_stays_forwarded` predicate has a core-off guard; the caller table refuses a launch an
/// executor may not make).
#[test]
fn setup_operations_under_a_work_grant_answer_natively_with_the_core_off() {
    let mut sb = setup();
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
    sb.set_env("PACER_WORK_GRANT", &token);
    sb.set_env("PACER_ROLE", "executor");
    sb.set_env("PACER_TASK_ID", tid);
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    for (op, params) in [
        ("strategy.build", json!({"request": "a new strategy"})),
        ("executor.setup.candidates", json!({})),
        ("setup.init", json!({"planner": "claude-code"})),
    ] {
        let reply = rpc.call(op, params.clone());
        assert!(
            reply["error"].is_object() || reply["result"].is_object(),
            "{op}: {reply}"
        );
        assert_ne!(
            reply["error"]["data"]["code"], "unavailable",
            "{op} {params}: {reply}"
        );
    }
    assert_eq!(rpc.finish(), Some(0));
}

fn now_s() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

fn forwarded_to_fake_core(body: &str) -> bool {
    body.contains("\"core\":\"fake\"") || body.contains("\"core\": \"fake\"")
}

/// Core-on operations that still reach the core for some input, with the reason: the selective
/// rows of the ledger and the plugin tool operations (native core-off only, ledger exceptions).
/// Every other S2 operation answers natively for the sweep's requests with the core on.
fn may_forward_core_on(op: &str) -> bool {
    let ledger = include_str!("../../../docs/testing/m2-ledger/plugin.json");
    let selective_ledgers = [
        include_str!("../../../docs/testing/m2-ledger/account.json"),
        include_str!("../../../docs/testing/m2-ledger/runner.json"),
        include_str!("../../../docs/testing/m2-ledger/executor.json"),
    ];
    let needle = format!("\"name\": \"{op}\",\n      \"status\": \"selective\"");
    selective_ledgers.iter().any(|l| l.contains(&needle))
        || (op.starts_with("plugin.")
            && ledger.contains(&format!(
                "\"name\": \"{op}\",\n      \"status\": \"native\""
            )))
}

/// With the core on, the sweep's requests reach the fake core only for operations the ledger
/// names (selective rows and the plugin tool exceptions); every other S2 operation is native.
#[test]
fn s2_operations_forward_with_the_core_on_only_where_the_ledger_says() {
    let sb = setup_with(Opts::core_on());
    let service = sb.serve_ready();
    let catalog: Value = serde_json::from_str(CATALOG).unwrap();
    let mut failures = Vec::new();
    let mut forwarded: BTreeSet<String> = BTreeSet::new();
    let mut edges: Vec<(String, Value)> = Vec::new();
    for op in s2_ops() {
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
    // The plugin tool operations are the ones the sweep proves still forward.
    for op in [
        "plugin.tool.list",
        "plugin.tool.call",
        "plugin.tool.allow",
        "plugin.command.run",
    ] {
        assert!(
            forwarded.contains(op),
            "{op} no longer forwards with the core on; drop its exception"
        );
    }
    // The same requests over stdio agree.
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    for (op, edge) in &edges {
        let reply = rpc.call(op, edge.clone());
        if forwarded_to_fake_core(&reply.to_string()) && !may_forward_core_on(op) {
            failures.push(format!("{op} {edge} reached the core over stdio: {reply}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert_eq!(rpc.finish(), Some(0));
}

fn assert_forwards(sb: &Sandbox, service: &Service, rpc: &mut Rpc, op: &str, params: Value) {
    let http = forwarded_to_fake_core(&sb.http(service, op, params.clone()).body);
    let stdio = forwarded_to_fake_core(&rpc.call(op, params.clone()).to_string());
    assert_eq!(
        (http, stdio),
        (true, true),
        "{op} {params} should forward (http, stdio)"
    );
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

/// The selective S2 inputs that still reach the core while it runs, so the ledger rows cannot
/// outlive their reason, and the neighbours that stay native.
#[test]
fn the_core_on_forwards_of_s2_still_forward() {
    let sb = setup_rich(Opts::core_on(), RICH);
    let service = sb.serve_ready();
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    // A configured runner's check job belongs to the core's job owner; an unknown one is refused here.
    assert_forwards(
        &sb,
        &service,
        &mut rpc,
        "runner.check",
        json!({"id": "codex"}),
    );
    assert_native(
        &sb,
        &service,
        &mut rpc,
        "runner.check",
        json!({"id": "nope"}),
    );
    // An add that starts a check forwards; `test: false` is native.
    let add = json!({"agent": "codex", "account": "codex", "id": "codex-two"});
    assert_forwards(&sb, &service, &mut rpc, "runner.add", add);
    assert_native(
        &sb,
        &service,
        &mut rpc,
        "runner.add",
        json!({"agent": "codex", "account": "codex", "test": false}),
    );
    // An inherited object key is only the core's to word.
    assert_forwards(
        &sb,
        &service,
        &mut rpc,
        "executor.models.available",
        json!({"runner": "constructor"}),
    );
    assert_native(
        &sb,
        &service,
        &mut rpc,
        "executor.models.available",
        json!({"runner": "opencode#ep"}),
    );
    // The headless sign-in opens the login in the core.
    assert_forwards(
        &sb,
        &service,
        &mut rpc,
        "account.signin",
        json!({"name": "claude"}),
    );
    // Plugin tools and commands (SW2-5).
    assert_forwards(&sb, &service, &mut rpc, "plugin.tool.list", json!({}));
    assert_eq!(rpc.finish(), Some(0));
}

/// SW2-3b (G-S2-4): a listing cache TypeScript would echo but the native reply cannot spell (here a
/// cache entry that is not a regular file) is a fixed refusal with the core off, not `unavailable`.
#[test]
fn an_unspellable_listing_cache_is_a_fixed_refusal_with_the_core_off() {
    use sha2::{Digest, Sha256};
    let sb = setup_rich(Opts::core_off(), RICH);
    let hash = format!("{:x}", Sha256::digest(b"codex"));
    let dir = sb.pacer_home().join("cache/available-models");
    fs::create_dir_all(&dir).unwrap();
    std::os::unix::fs::symlink("/dev/null", dir.join(format!("{hash}.json"))).unwrap();
    let service = sb.serve_ready();
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let params = json!({"runner": "codex"});
    let (status, code, message) =
        error_code(&sb, &service, "executor.models.available", params.clone());
    assert_eq!(
        (status, code.as_str(), message.as_str()),
        (
            500,
            "internal",
            "executor.models.available could not list the models of this runner"
        )
    );
    let reply = rpc.call("executor.models.available", params);
    assert_eq!(reply["error"]["data"]["code"], "internal", "{reply}");
    // A runner whose cache is fine still lists.
    let reply = sb.http(
        &service,
        "executor.models.available",
        json!({"runner": "claude-code"}),
    );
    assert_eq!(reply.status, 200, "{}", reply.body);
    assert_eq!(rpc.finish(), Some(0));
}
