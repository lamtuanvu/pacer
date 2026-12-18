#![allow(clippy::unwrap_used, clippy::expect_used)]
//! S1.15: no S1 operation reaches the TypeScript core with it off. Every S1 operation in the op
//! catalog gets a minimal valid request and one edge request (an unknown key, which every strict
//! schema refuses) over HTTP in a core-off sandbox. None may answer `unavailable` (the code a
//! forward answers without a core) and none may write the core-skip line (the sandbox checks on
//! drop; no scenario here allows a core reach).
//!
//! Steps that still forward are listed, by owner, in [`NOT_YET`]; each is removed by the step
//! that makes it native (none is left: 15.3 made dispatch, attention, send and the doctor fix
//! native and 15.4 the notification operations). Everything else in S1 is covered, and the list
//! is checked against the catalog so it cannot name an operation that does not exist or has
//! left S1.
use pacer_acceptance::{Opts, Recipe, Rpc, Sandbox, Service};
use serde_json::{Map, Value, json};
use std::{collections::BTreeSet, fs};

const CATALOG: &str = include_str!("../../server-ops/src/op_catalog.json");
const SLICES: &str = include_str!("../../server-ops/src/op_slices.json");

/// S1 operations whose core-off answer is not native yet, with the step that owns them.
const NOT_YET: &[(&str, &str)] = &[
    // main's #1519 (src/tasks/pause.ts): pausing and resuming running work is not ported yet.
    ("work.pause", "docs/testing/m3-m0-divergences.md, M0-N2"),
    ("work.resume", "docs/testing/m3-m0-divergences.md, M0-N2"),
];

/// Native answers that carry the `unavailable` code: with no desktop client registered, a test
/// or a permission request cannot be delivered, and says so. A forward without a core answers
/// `unavailable` too, so these are matched on the message, and the sandbox's core-skip check
/// still fails any scenario that reached for the core.
const NATIVE_UNAVAILABLE: &[(&str, &str)] = &[
    ("notifications.test", "The pacer app isn't open"),
    ("notifications.request", "The pacer app isn't open"),
];

/// S1 operations that legitimately answer `unavailable` core-off because their owner is not
/// built here (none today; an entry needs the owner named).
const KNOWN_UNAVAILABLE: &[(&str, &str)] = &[];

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

fn s1_ops() -> Vec<String> {
    let slices: Value = serde_json::from_str(SLICES).unwrap();
    slices
        .as_object()
        .unwrap()
        .iter()
        .filter(|(_, slice)| *slice == "S1")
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

#[test]
fn the_not_yet_list_names_real_s1_operations() {
    let s1: BTreeSet<String> = s1_ops().into_iter().collect();
    let catalog: Value = serde_json::from_str(CATALOG).unwrap();
    for (op, owner) in NOT_YET.iter().chain(KNOWN_UNAVAILABLE) {
        assert!(s1.contains(*op), "{op} ({owner}) is not an S1 operation");
        assert!(catalog.get(*op).is_some(), "{op} is not in the op catalog");
    }
    assert!(s1.len() > 80, "the S1 slice looks truncated: {}", s1.len());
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

/// The catalog-driven check: a minimal valid request and an edge request for every S1 operation
/// that is not listed as not yet native.
#[test]
fn every_s1_operation_answers_with_the_core_off() {
    let sb = setup();
    let service = sb.serve_ready();
    let catalog: Value = serde_json::from_str(CATALOG).unwrap();
    let skipped: BTreeSet<&str> = NOT_YET
        .iter()
        .chain(KNOWN_UNAVAILABLE)
        .map(|(op, _)| *op)
        .collect();
    let mut covered = 0;
    let mut failures = Vec::new();
    let mut edges: Vec<(String, Value)> = Vec::new();
    for op in s1_ops() {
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
        // The edge request is a real one: never the transport's unknown-key refusal.
        let reply = sb.http(&service, &op, edge.clone());
        if schema_refused(&reply.body) {
            failures.push(format!(
                "{op}: the edge request {edge} did not reach the handler: {}",
                reply.body
            ));
        }
        edges.push((op.clone(), edge));
        covered += 1;
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert!(covered >= 70, "only {covered} operations were exercised");

    // The same edge requests over the stdio door.
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    for (op, edge) in &edges {
        let reply = rpc.call(op, edge.clone());
        let code = reply["error"]["data"]["code"].as_str().unwrap_or_default();
        let native_answer = NATIVE_UNAVAILABLE.iter().any(|(name, message)| {
            name == op && reply["error"]["message"].as_str() == Some(message)
        });
        assert!(
            native_answer || code != "unavailable",
            "{op} {edge}: {reply}"
        );
        assert!(!schema_refused(&reply.to_string()), "{op} {edge}: {reply}");
    }
    assert_eq!(rpc.finish(), Some(0));
}

/// Core-on operations that still reach the core, with the reason (the exceptions of S1.15 step 7,
/// listed in `docs/testing/s1-divergences.md`). The catalog sweep skips them; a dedicated test
/// below proves each one forwards.
const CORE_ON_EXCEPTIONS: &[(&str, &str)] = &[
    (
        "snapshot.get",
        "composes over the core's workflow parts while a workflow run is live",
    ),
    (
        "work.pause",
        "not ported yet (docs/testing/m3-m0-divergences.md, M0-N2)",
    ),
    (
        "work.resume",
        "not ported yet (docs/testing/m3-m0-divergences.md, M0-N2)",
    ),
];
// S1-X4 to S1-X7 forward only for inputs the sweep does not send (a policy plugin, a remote
// runner, a stored non-queued task, a quota-metered claude account), so the sweep stays native.

/// A failed task whose `failed:<id>` attention item the native service raises itself.
const FAILED_TASK: &str = "t-20261102-101125-16a9";
/// A second one: a dismissed item is not found by a snooze, so the sweep snoozes this one.
const SNOOZED_TASK: &str = "t-20261102-101125-16b0";

fn seed_failed_task(sb: &Sandbox) {
    let now = now_s();
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
    for id in [FAILED_TASK, SNOOZED_TASK] {
        store
            .insert(
                &json!({"id": id, "rev": 1, "state": "failed", "createdAt": now,
                    "settledAt": now, "brief": {"repo": sb.repo(), "goal": "broke"},
                    "attempts": [], "result": {"summary": "failed", "exitCode": 1}}),
                now,
            )
            .unwrap();
    }
}

fn forwarded_to_fake_core(body: &str) -> bool {
    body.contains("\"core\":\"fake\"") || body.contains("\"core\": \"fake\"")
}

/// Step 15.7: with the core on, no S1 operation reaches the core either (Q3). The same minimal
/// and edge requests as the core-off sweep, over HTTP and stdio, against the fake core: none
/// answers with the fake core's `"core":"fake"` marker.
#[test]
fn every_s1_operation_answers_natively_with_the_core_on() {
    let sb = setup_with(Opts::core_on());
    seed_failed_task(&sb);
    let service = sb.serve_ready();
    let catalog: Value = serde_json::from_str(CATALOG).unwrap();
    let exceptions: BTreeSet<&str> = CORE_ON_EXCEPTIONS.iter().map(|(op, _)| *op).collect();
    let mut failures = Vec::new();
    let mut edges: Vec<(String, Value)> = Vec::new();
    for op in s1_ops() {
        if exceptions.contains(op.as_str()) {
            continue;
        }
        let schema = &catalog[&op]["params"];
        let mut edge = edge_sample(schema);
        let mut minimal = sample(schema);
        if op.starts_with("attention.") {
            // An id no task derives is the core's (exceptions below); a seeded task item is native.
            let item = if op == "attention.snooze" {
                SNOOZED_TASK
            } else {
                FAILED_TASK
            };
            edge["id"] = json!(format!("failed:{item}"));
            minimal["id"] = json!(format!("failed:{item}"));
        }
        for (params, what) in [(minimal, "minimal"), (edge.clone(), "edge")] {
            let reply = sb.http(&service, &op, params.clone());
            if forwarded_to_fake_core(&reply.body) {
                failures.push(format!(
                    "{op} ({what}) {params} reached the core: {}",
                    reply.body
                ));
            }
        }
        edges.push((op, edge));
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert!(
        edges.len() >= 70,
        "only {} operations were exercised",
        edges.len()
    );

    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    for (op, edge) in &edges {
        let reply = rpc.call(op, edge.clone());
        assert!(
            !forwarded_to_fake_core(&reply.to_string()),
            "{op} {edge} reached the core over stdio: {reply}"
        );
    }
    assert_eq!(rpc.finish(), Some(0));
}

/// One request, over HTTP and over stdio, and whether each reached the fake core.
fn reaches_core(
    sb: &Sandbox,
    service: &Service,
    rpc: &mut Rpc,
    op: &str,
    params: &Value,
) -> (bool, bool) {
    let http = forwarded_to_fake_core(&sb.http(service, op, params.clone()).body);
    let stdio = forwarded_to_fake_core(&rpc.call(op, params.clone()).to_string());
    (http, stdio)
}

fn assert_forwards(sb: &Sandbox, service: &Service, rpc: &mut Rpc, op: &str, params: Value) {
    assert_eq!(
        reaches_core(sb, service, rpc, op, &params),
        (true, true),
        "{op} {params} should forward (http, stdio)"
    );
}

fn assert_native(sb: &Sandbox, service: &Service, rpc: &mut Rpc, op: &str, params: Value) {
    assert_eq!(
        reaches_core(sb, service, rpc, op, &params),
        (false, false),
        "{op} {params} should answer natively (http, stdio)"
    );
}

/// The operations that stay with the core while it is on really do (so the exception list cannot
/// outlive its reason): S1-X1 a plugin decision engine's preview and explain, S1-X2 an
/// attention item no task derives, S1-X3 the snapshot, S1-X8 an attention id the native raise
/// cannot find, S1-X9 a body serde_json rejects. The policy, stop, usage and runner
/// exceptions (S1-X4 to S1-X7) have their own tests below.
#[test]
fn the_core_on_exceptions_still_forward() {
    let sb = setup_with(Opts::core_on());
    seed_failed_task(&sb);
    let plugin = format!("{STRATEGY}dispatch: {{engine: 'plugin:demo'}}\n");
    fs::write(sb.pacer_home().join("strategy.yaml"), plugin).unwrap();
    let service = sb.serve_ready();
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let repo = sb.repo().display().to_string();
    for (op, params) in [
        (
            "dispatch.preview",
            json!({"repo": repo, "goal": "g", "kind": "tests"}),
        ),
        (
            "dispatch.explain",
            json!({"repo": repo, "goal": "g", "kind": "tests", "via": "dispatch"}),
        ),
        ("attention.dismiss", json!({"id": "step_failed:run-1:s1"})),
        (
            "attention.snooze",
            json!({"id": "run_review:run-1", "for": "1h"}),
        ),
        ("attention.dismiss", json!({"id": ""})),
        ("attention.dismiss", json!({"id": "bogus"})),
    ] {
        assert_forwards(&sb, &service, &mut rpc, op, params);
    }
    // The machine, setup and update items are the core's too; a task item answers natively.
    for id in ["setup:usage", "machine:m-1", "update:1.0.0"] {
        assert_forwards(
            &sb,
            &service,
            &mut rpc,
            "attention.dismiss",
            json!({"id": id}),
        );
    }
    assert_native(
        &sb,
        &service,
        &mut rpc,
        "attention.dismiss",
        json!({"id": "failed:t-20261102-101125-16a9"}),
    );
    // S1-X8: an id the native raise cannot find goes to the core (it may raise it itself), for a
    // task kind too; nothing is written natively first.
    for op_params in [
        (
            "attention.dismiss",
            json!({"id": "failed:t-20261102-999999-ffff"}),
        ),
        (
            "attention.snooze",
            json!({"id": "stuck:t-20261102-999999-ffff", "for": "4h"}),
        ),
        (
            "attention.dismiss",
            json!({"id": "question:q_nosuchquestion"}),
        ),
    ] {
        assert_forwards(&sb, &service, &mut rpc, op_params.0, op_params.1);
    }
    assert_eq!(rpc.finish(), Some(0));
}

fn delegations(repo: &str) -> Vec<(&'static str, Value)> {
    let catalog: Value = serde_json::from_str(CATALOG).unwrap();
    let mut out = Vec::new();
    for op in [
        "task.delegate",
        "task.retry",
        "task.retry_all",
        "doctor.fix.delegate",
        "dispatch.submit",
        "dispatch.child",
        "dispatch.retry",
        "task.review",
        "dispatch.review",
        "task.answer",
        "dispatch.answer",
        "task.send",
    ] {
        let mut params = sample(&catalog[op]["params"]);
        if params.get("repo").is_some() {
            params["repo"] = json!(repo);
        }
        out.push((op, params));
    }
    out
}

/// S1-X4: with the core on a closed policy, or an enabled policy plugin, sends admission and
/// review to the core, which asks the plugin; with neither (or the grant disabled) they stay
/// native.
#[test]
fn a_policy_plugin_or_a_closed_policy_keeps_delegation_with_the_core_on() {
    let grant = "plugins:\n  installed:\n    fx-policy: {version: 1.0.0, hash: abc, capabilities: [policy], policy: true}\n";
    let closed = "plugins:\n  policy: {mode: closed}\n";
    let disabled = "plugins:\n  disabled: [fx-policy]\n  installed:\n    fx-policy: {version: 1.0.0, hash: abc, capabilities: [policy], policy: true}\n";
    for (extra, forwards) in [
        (grant, true),
        (closed, true),
        (disabled, false),
        ("", false),
    ] {
        let sb = setup_with(Opts::core_on());
        fs::write(
            sb.pacer_home().join("strategy.yaml"),
            format!("{STRATEGY}{extra}"),
        )
        .unwrap();
        let service = sb.serve_ready();
        let mut rpc = sb.stdio();
        rpc.call("hello", json!({"protocol": 3}));
        let repo = sb.repo().display().to_string();
        for (op, params) in delegations(&repo) {
            let (http, stdio) = reaches_core(&sb, &service, &mut rpc, op, &params);
            assert_eq!(
                (http, stdio),
                (forwards, forwards),
                "{op} with `{extra}` (http, stdio)"
            );
        }
        assert_eq!(rpc.finish(), Some(0));
    }
}

/// S1-X10: a `task.delegate` that carries a `messaging` override goes to the core, which stores it.
#[test]
fn a_messaging_override_keeps_task_delegate_with_the_core_on() {
    let sb = setup_with(Opts::core_on());
    let service = sb.serve_ready();
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let repo = sb.repo().display().to_string();
    assert_forwards(
        &sb,
        &service,
        &mut rpc,
        "task.delegate",
        json!({"repo": repo, "goal": "g", "messaging": {"rules": []}}),
    );
    assert_native(
        &sb,
        &service,
        &mut rpc,
        "task.delegate",
        json!({"repo": repo, "goal": "g"}),
    );
    assert_eq!(rpc.finish(), Some(0));
}

/// S1-X7: a runner admission excludes (a remote host) forwards when it is named or routing could
/// pick it; a built-in runner named explicitly stays native.
#[test]
fn an_excluded_runner_keeps_delegation_with_the_core_on() {
    let sb = setup_with(Opts::core_on());
    let strategy = STRATEGY.replace(
        "runners:\n  claude-code: {}\n  codex: {}\n",
        "runners:\n  claude-code: {}\n  codex: {}\n  codex@box: {}\nhosts:\n  box: {ssh: example-host}\n",
    );
    fs::write(sb.pacer_home().join("strategy.yaml"), strategy).unwrap();
    let service = sb.serve_ready();
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let repo = sb.repo().display().to_string();
    let named = |executor: &str| {
        let mut params = delegations(&repo)
            .into_iter()
            .find(|(op, _)| *op == "task.delegate")
            .unwrap()
            .1;
        params["executor"] = json!(executor);
        params
    };
    assert_forwards(&sb, &service, &mut rpc, "task.delegate", named("codex@box"));
    assert_native(&sb, &service, &mut rpc, "task.delegate", named("codex"));
    // A review that starts the work again may land on the remote runner; accepting cannot.
    let review = |verdict: &str, executor: &str| {
        json!({"id": "t-20261215-129999-zzzz", "verdict": verdict, "executor": executor,
            "note": "again", "expect_rev": 1})
    };
    for verdict in ["retry", "send_back"] {
        assert_forwards(
            &sb,
            &service,
            &mut rpc,
            "task.review",
            review(verdict, "codex@box"),
        );
    }
    assert_native(
        &sb,
        &service,
        &mut rpc,
        "task.review",
        review("accept", "codex@box"),
    );
    // Nothing named: routing may pick the remote runner, so the core decides.
    let mut catalog_params = delegations(&repo);
    catalog_params.retain(|(op, _)| ["task.delegate", "dispatch.submit"].contains(op));
    for (op, params) in catalog_params {
        assert_forwards(&sb, &service, &mut rpc, op, params);
    }
    assert_eq!(rpc.finish(), Some(0));
}

/// S1-X5: with the core on only the core's supervisor carries out a stop of a task that is not
/// queued; a queued, absent or already finished-by-store task answers natively.
#[test]
fn stopping_a_task_that_is_not_queued_keeps_with_the_core_on() {
    let sb = setup_with(Opts::core_on());
    let now = now_s();
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
    for (id, state) in [
        ("t-20261215-120000-aaaa", "queued"),
        ("t-20261215-120004-eeee", "queued"),
        ("t-20261215-120001-bbbb", "running"),
        ("t-20261215-120002-cccc", "needs_input"),
        ("t-20261215-120003-dddd", "done"),
    ] {
        store
            .insert(
                &json!({"id": id, "rev": 1, "state": state, "createdAt": now,
                    "brief": {"repo": sb.repo(), "goal": "work"}, "attempts": []}),
                now,
            )
            .unwrap();
    }
    drop(store);
    let service = sb.serve_ready();
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    for id in [
        "t-20261215-120001-bbbb",
        "t-20261215-120002-cccc",
        "t-20261215-120003-dddd",
    ] {
        assert_forwards(&sb, &service, &mut rpc, "task.stop", json!({"id": id}));
    }
    assert_native(
        &sb,
        &service,
        &mut rpc,
        "task.stop",
        json!({"id": "t-20261215-129999-zzzz"}),
    );
    // A queued task stops natively (each door stops its own, since a stop changes the state).
    let http = sb.http(
        &service,
        "task.stop",
        json!({"id": "t-20261215-120000-aaaa"}),
    );
    assert!(!forwarded_to_fake_core(&http.body), "{}", http.body);
    let stdio = rpc.call("task.stop", json!({"id": "t-20261215-120004-eeee"}));
    assert!(!forwarded_to_fake_core(&stdio.to_string()), "{stdio}");
    assert_eq!(rpc.finish(), Some(0));
}

/// S1-X5 for work: `dispatch.stop` of a subtree with a live node that is not queued goes to the
/// core's supervisor; a subtree of queued or settled nodes stops natively.
#[test]
fn stopping_work_with_a_running_node_keeps_with_the_core_on() {
    let sb = setup_with(Opts::core_on());
    let now = now_s();
    let mut state = pacer_lifecycle::AdmissionState::open(sb.pacer_home()).unwrap();
    let store = &mut state.tasks;
    let nodes = [
        ("t-20261215-130000-aaaa", None, "queued"),
        (
            "t-20261215-130001-bbbb",
            Some("t-20261215-130000-aaaa"),
            "queued",
        ),
        ("t-20261215-130002-cccc", None, "queued"),
        (
            "t-20261215-130003-dddd",
            Some("t-20261215-130002-cccc"),
            "running",
        ),
        ("t-20261215-130004-eeee", None, "queued"),
        (
            "t-20261215-130005-ffff",
            Some("t-20261215-130004-eeee"),
            "done",
        ),
    ];
    for (id, _, state) in nodes {
        store
            .insert(
                &json!({"id": id, "rev": 1, "state": state, "createdAt": now,
                    "brief": {"repo": sb.repo(), "goal": "work"}, "attempts": []}),
                now,
            )
            .unwrap();
    }
    for (id, parent, _) in nodes {
        store
            .connection()
            .unwrap()
            .execute(
                "INSERT INTO work_nodes(task_id,parent_id,root_id,depth,options,dependencies) VALUES(?,?,?,?,?, '[]')",
                rusqlite::params![
                    id,
                    parent,
                    parent.unwrap_or(id),
                    i64::from(parent.is_some()),
                    json!({"allowDelegation": true}).to_string()
                ],
            )
            .unwrap();
    }
    drop(state);
    let service = sb.serve_ready();
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    // The root is queued, a child is running.
    assert_forwards(
        &sb,
        &service,
        &mut rpc,
        "dispatch.stop",
        json!({"id": "t-20261215-130002-cccc"}),
    );
    // Only queued nodes, and a queued root with a settled child: native.
    let http = sb.http(
        &service,
        "dispatch.stop",
        json!({"id": "t-20261215-130000-aaaa"}),
    );
    assert!(!forwarded_to_fake_core(&http.body), "{}", http.body);
    let stdio = rpc.call("dispatch.stop", json!({"id": "t-20261215-130004-eeee"}));
    assert!(!forwarded_to_fake_core(&stdio.to_string()), "{stdio}");
    assert_eq!(rpc.finish(), Some(0));
}

/// A home that never held a workflow has no `workflow_steps` table; a native `task.answer` that
/// retries must not trip over it (S1-X11 covers the homes that do).
#[test]
fn answering_in_a_home_without_the_workflow_schema_answers_natively() {
    let sb = setup_with(Opts::core_on());
    let now = now_s();
    pacer_store::TaskStore::open(sb.pacer_home())
        .unwrap()
        .insert(
            &json!({"id": FAILED_TASK, "rev": 1, "state": "needs_input", "createdAt": now,
                "brief": {"repo": sb.repo(), "goal": "asks"}, "title": "asks", "attempts": [], "executor": "codex",
                "question": {"text": "which flag?", "askedAt": now}}),
            now,
        )
        .unwrap();
    let service = sb.serve_ready();
    let reply = sb.http(
        &service,
        "task.answer",
        json!({"id": FAILED_TASK, "text": "use the other flag"}),
    );
    assert!(!forwarded_to_fake_core(&reply.body), "{}", reply.body);
    assert!(
        !reply.body.contains("no such table"),
        "workflow schema leaked: {}",
        reply.body
    );
    assert!(reply.json().get("result").is_some(), "{}", reply.body);
}

/// S1-X11: `task.answer` of a task a workflow step owns settles the linked question in the core.
#[test]
fn answering_a_workflow_step_task_keeps_with_the_core_on() {
    let sb = setup_with(Opts::core_on());
    seed_failed_task(&sb);
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
    let db = store.connection().unwrap();
    db.execute_batch(
        "CREATE TABLE workflow_steps(run_id TEXT,step_id TEXT,attempt INTEGER,branch TEXT,task_id TEXT,status TEXT,result TEXT,error TEXT,started_at REAL,ended_at REAL,advanced_at REAL,trigger TEXT);",
    )
    .unwrap();
    db.execute(
        "INSERT INTO workflow_steps(run_id,step_id,attempt,task_id,status) VALUES('r','s',1,?, 'failed')",
        [FAILED_TASK],
    )
    .unwrap();
    drop(store);
    let service = sb.serve_ready();
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    assert_forwards(
        &sb,
        &service,
        &mut rpc,
        "task.answer",
        json!({"id": FAILED_TASK, "text": "yes"}),
    );
    assert_native(
        &sb,
        &service,
        &mut rpc,
        "task.answer",
        json!({"id": SNOOZED_TASK, "text": "yes"}),
    );
    assert_eq!(rpc.finish(), Some(0));
}

/// S1-X12: with the core on, `task.clean` forwards while a settled task ran on a remote host
/// (only the core cleans a remote worktree); with no such task it answers natively. S1-X13, the
/// planner install of `config.set`, is covered by `cli_housekeeping`
/// (`config_set_planner_is_forwarded_with_the_core_on`).
#[test]
fn cleaning_a_remote_worktree_keeps_with_the_core_on() {
    let now = now_s();
    // No remote work: native over both doors.
    let sb = setup_with(Opts::core_on());
    let service = sb.serve_ready();
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    assert_native(
        &sb,
        &service,
        &mut rpc,
        "task.clean",
        json!({"dry_run": true}),
    );
    assert_eq!(rpc.finish(), Some(0));
    drop(service);
    // A settled task with `run.host`: forwarded over both doors.
    let sb = setup_with(Opts::core_on());
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
    store
        .insert(
            &json!({"id": "t-20261215-140000-aaaa", "rev": 1, "state": "done", "createdAt": now,
                "settledAt": now, "brief": {"repo": sb.repo(), "goal": "remote"}, "attempts": [],
                "run": {"host": "box", "remoteWorktree": "~/wt"}}),
            now,
        )
        .unwrap();
    drop(store);
    let service = sb.serve_ready();
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    assert_forwards(
        &sb,
        &service,
        &mut rpc,
        "task.clean",
        json!({"dry_run": true}),
    );
    assert_eq!(rpc.finish(), Some(0));
}

/// S1-X6: the Claude usage probe arrives with the agent harness (S2), so with the core on a
/// quota-metered claude account's check goes to the core; other accounts answer natively.
#[test]
fn the_claude_usage_probe_keeps_with_the_core_on() {
    let sb = setup_with(Opts::core_on());
    let strategy = STRATEGY.replace(
        "claude: {kind: claude, usage: unmetered, usage_source: unmetered}",
        "claude: {kind: claude, usage: quota}",
    );
    fs::write(sb.pacer_home().join("strategy.yaml"), strategy).unwrap();
    let service = sb.serve_ready();
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    assert_forwards(
        &sb,
        &service,
        &mut rpc,
        "account.usage.check",
        json!({"account": "claude", "consent": true}),
    );
    // Without the consent the refusal is the same on both sides, so it stays native.
    assert_native(
        &sb,
        &service,
        &mut rpc,
        "account.usage.check",
        json!({"account": "claude"}),
    );
    assert_native(
        &sb,
        &service,
        &mut rpc,
        "account.usage.check",
        json!({"account": "codex"}),
    );
    assert_eq!(rpc.finish(), Some(0));
}

/// Every operation still listed as not yet native really still forwards; the list shrinks only
/// when its owner makes the operation native (and removes the entry).
#[test]
fn the_not_yet_operations_still_forward() {
    let mut sb = setup();
    for (op, _) in NOT_YET {
        sb.allow_core_reach(op);
    }
    let service = sb.serve_ready();
    let catalog: Value = serde_json::from_str(CATALOG).unwrap();
    for (op, owner) in NOT_YET {
        let reply = sb.http(&service, op, sample(&catalog[*op]["params"]));
        let body: Value = serde_json::from_str(&reply.body).unwrap_or(Value::Null);
        let code = body["error"]["code"].as_str().unwrap_or_default();
        assert!(
            code == "unavailable" || reply.status == 502 || reply.status == 503,
            "{op} ({owner}) answers natively now; remove it from NOT_YET: {} {}",
            reply.status,
            reply.body
        );
    }
}

fn error_of(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let reply = sb.http(service, op, params);
    assert!(reply.status >= 400, "{op} should fail: {}", reply.body);
    reply.json()["error"].clone()
}

fn result_of(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let reply = sb.http(service, op, params);
    assert_eq!(reply.status, 200, "{op}: {}", reply.body);
    reply.json()["result"].clone()
}

/// Step 15.2 edge inputs, each of which the area predicates used to forward to the core.
#[test]
fn the_sweep_a_edge_inputs_answer_natively() {
    let sb = setup();
    let service = sb.serve_ready();

    // A task to ask retry options of while the strategy is still good.
    let task = result_of(
        &sb,
        &service,
        "task.delegate",
        json!({"goal": "note", "repo": sb.repo().display().to_string(), "difficulty": "simple", "force": true}),
    );
    let id = task["task_id"].as_str().unwrap().to_owned();

    // A relative repo that is not registered: the registry's refusal, naming the repo.
    let error = error_of(
        &sb,
        &service,
        "routing.route",
        json!({"repo": "no-such-repo"}),
    );
    assert_eq!(error["code"], "invalid_input", "{error}");
    assert_eq!(
        error["message"], "repo must be an absolute path or a registered repo key",
        "{error}"
    );
    assert!(
        error["hint"].as_str().unwrap().contains("no-such-repo"),
        "{error}"
    );

    // Any finite future `until` is accepted, as TypeScript does, and the file spells it as
    // JSON.stringify does (exponent form from 1e21 on).
    let held = result_of(
        &sb,
        &service,
        "mode.hold",
        json!({"mode": "strict", "until": 1e30}),
    );
    assert_eq!(held["until"].as_f64(), Some(1e30), "{held}");
    assert_eq!(
        fs::read_to_string(sb.pacer_home().join("state/mode-hold.json")).unwrap(),
        r#"{"mode":"strict","until":1e+30}"#
    );
    let held = result_of(
        &sb,
        &service,
        "mode.hold",
        json!({"mode": "strict", "until": 4_102_444_800_u64}),
    );
    assert_eq!(held["until"], 4_102_444_800_u64, "{held}");
    result_of(&sb, &service, "mode.release", json!({}));

    // Insights echoes numbers past 1e15 the way JSON.stringify writes them.
    let summary = result_of(
        &sb,
        &service,
        "insights.summary",
        json!({"from": 1e15, "to": 1e15 + 86_400.0}),
    );
    assert_eq!(summary["from"].to_string(), "1000000000000000", "{summary}");

    // A job file the registry cannot read as a job is not a job it holds.
    let jobs = sb.pacer_home().join("state/jobs");
    fs::create_dir_all(&jobs).unwrap();
    fs::write(jobs.join("foreign.json"), "{not json").unwrap();
    for op in ["job.get", "job.cancel"] {
        let error = error_of(&sb, &service, op, json!({"id": "foreign"}));
        assert_eq!(error["code"], "invalid_input", "{op}: {error}");
        assert_eq!(error["message"], "unknown job foreign", "{op}: {error}");
    }
    assert_eq!(result_of(&sb, &service, "job.list", json!({})), json!([]));

    // A name only Object.prototype resolves is an unknown account.
    let error = error_of(
        &sb,
        &service,
        "limits.refresh",
        json!({"account": "constructor"}),
    );
    assert_eq!(error["code"], "invalid_input", "{error}");
    assert_eq!(error["message"], "Unknown account constructor", "{error}");

    // A strategy that does not load: every group answers with loadStrategy's text, except
    // `task.retry_options`, which offers no options (as `optionsFor` does).
    fs::write(sb.pacer_home().join("strategy.yaml"), "planner: [\n").unwrap();
    assert_eq!(
        result_of(&sb, &service, "task.retry_options", json!({"id": id})),
        json!([])
    );
    for (op, params) in [
        ("routing.route", json!({})),
        ("mode.hold", json!({"mode": "strict"})),
        ("limits.refresh", json!({})),
        ("account.usage.check", json!({"account": "claude"})),
    ] {
        let error = error_of(&sb, &service, op, params);
        assert_ne!(error["code"], "unavailable", "{op}: {error}");
        assert!(
            error["message"].as_str().unwrap().contains("strategy"),
            "{op}: {error}"
        );
    }
}

/// The stdio door shares the forward decision: the same inputs answer natively there.
#[test]
fn the_sweep_a_edge_inputs_answer_natively_over_stdio() {
    let sb = setup();
    fs::write(sb.pacer_home().join("strategy.yaml"), "planner: [\n").unwrap();
    let jobs = sb.pacer_home().join("state/jobs");
    fs::create_dir_all(&jobs).unwrap();
    fs::write(jobs.join("foreign.json"), "{not json").unwrap();
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    for (op, params, text) in [
        ("routing.route", json!({}), "strategy"),
        ("mode.hold", json!({"mode": "strict"}), "strategy"),
        ("limits.refresh", json!({}), "strategy"),
        ("job.get", json!({"id": "foreign"}), "unknown job foreign"),
    ] {
        let reply = rpc.call(op, params);
        let error = &reply["error"];
        assert!(error.is_object(), "{op}: {reply}");
        assert_ne!(error["code"], "unavailable", "{op}: {reply}");
        assert!(
            error["message"].as_str().unwrap().contains(text),
            "{op}: {reply}"
        );
    }
    assert_eq!(rpc.finish(), Some(0));
}

fn codes(explanation: &Value) -> Vec<String> {
    explanation["uncertainty"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|u| u["code"].as_str().map(str::to_owned))
        .collect()
}

/// Step 15.3 edge inputs of the previews, each of which the preview predicate used to forward.
#[test]
fn the_sweep_b_previews_answer_natively() {
    let sb = setup();
    let service = sb.serve_ready();
    let repo = sb.repo().display().to_string();

    // Input the schema refuses answers its issues, as the operation registry joins them.
    for op in ["dispatch.preview", "dispatch.explain"] {
        let error = error_of(&sb, &service, op, json!({"repo": 5, "extra": true}));
        assert_eq!(error["code"], "invalid_input", "{op}: {error}");
        let message = error["message"].as_str().unwrap();
        assert!(
            message.contains("repo: Invalid input: expected string, received number")
                && message.contains("goal: Invalid input: expected string, received undefined")
                && message.contains("params: Unrecognized key: \"extra\""),
            "{op}: {message}"
        );
    }
    let error = error_of(
        &sb,
        &service,
        "dispatch.explain",
        json!({"repo": repo, "goal": "g", "via": "other", "requirements": {"context": 0}}),
    );
    let message = error["message"].as_str().unwrap();
    assert!(
        message.contains("requirements.context: Too small: expected number to be >0")
            && message.contains("via: Invalid option: expected one of \"dispatch\"|\"delegate\""),
        "{message}"
    );

    // No kind: the rules classifier detects it from the goal.
    for via in ["delegate", "dispatch"] {
        let explanation = result_of(
            &sb,
            &service,
            "dispatch.explain",
            json!({"repo": repo, "goal": "fix the flaky parser", "via": via}),
        );
        assert_eq!(
            explanation["kind"],
            json!({"value": "debug", "source": "detected"})
        );
        assert!(
            !codes(&explanation).contains(&"classifier_unavailable".to_owned()),
            "{explanation}"
        );
    }
    let given = result_of(
        &sb,
        &service,
        "dispatch.explain",
        json!({"repo": repo, "goal": "fix the flaky test", "kind": "debug"}),
    );
    assert_eq!(given["kind"]["source"], "given", "{given}");
    assert!(
        !codes(&given).contains(&"classifier_unavailable".to_owned()),
        "{given}"
    );

    // A conversation's ranking and an unknown kind answer natively.
    result_of(
        &sb,
        &service,
        "dispatch.explain",
        json!({"repo": repo, "goal": "g", "kind": "debug", "interactionMode": "conversation"}),
    );
    let error = error_of(
        &sb,
        &service,
        "dispatch.explain",
        json!({"repo": repo, "goal": "g", "kind": "nope"}),
    );
    assert_eq!(error["message"], "Unknown kind \"nope\"", "{error}");

    // A decision engine that is a plugin which is not running: the explanation says so and ranks
    // by the ladder; a preview whose plugin cannot answer falls back to the ladder
    // (`tests/plugin_engine.rs` runs a real engine).
    let plugin =
        STRATEGY.to_owned() + "dispatch:\n  engine: plugin:decider\n  engineFallback: ladder\n";
    fs::write(sb.pacer_home().join("strategy.yaml"), &plugin).unwrap();
    let explanation = result_of(
        &sb,
        &service,
        "dispatch.explain",
        json!({"repo": repo, "goal": "g", "kind": "debug", "via": "dispatch"}),
    );
    assert!(
        codes(&explanation).contains(&"engine_not_running".to_owned()),
        "{explanation}"
    );
    let fell = result_of(
        &sb,
        &service,
        "dispatch.preview",
        json!({"repo": repo, "goal": "g", "kind": "debug"}),
    );
    assert_eq!(fell["engine"]["id"], "ladder", "{fell}");
    assert_eq!(
        fell["fallback"],
        json!({"from": "plugin:decider", "reason": "invalid"}),
        "{fell}"
    );

    // A strategy that does not load answers with the loader's text.
    fs::write(sb.pacer_home().join("strategy.yaml"), "planner: [\n").unwrap();
    for op in ["dispatch.preview", "dispatch.explain"] {
        let error = error_of(
            &sb,
            &service,
            op,
            json!({"repo": repo, "goal": "g", "kind": "debug"}),
        );
        assert_ne!(error["code"], "unavailable", "{op}: {error}");
        assert!(
            error["message"].as_str().unwrap().contains("strategy"),
            "{op}: {error}"
        );
    }
}

/// Step 15.3 inputs of the enforcement consent, the attention actions and the doctor fix.
#[test]
fn the_sweep_b_state_edge_inputs_answer_natively() {
    let sb = setup();
    let service = sb.serve_ready();

    // A schedule file TypeScript reads as empty (bad JSON, or a consent it spreads) is rewritten.
    let state = sb.pacer_home().join("state");
    fs::create_dir_all(&state).unwrap();
    for stored in [
        "{not json",
        r#"{"consent":"ab","attempts":null}"#,
        r#"{"consent":7}"#,
    ] {
        fs::write(state.join("certification-schedule.json"), stored).unwrap();
        let reply = result_of(
            &sb,
            &service,
            "dispatch.enforcement.consent",
            json!({"account": "codex", "granted": true}),
        );
        assert_eq!(reply, json!({"account": "codex", "consent": "granted"}));
    }
    let written = fs::read_to_string(state.join("certification-schedule.json")).unwrap();
    assert_eq!(written, r#"{"consent":{"codex":"granted"},"attempts":{}}"#);

    // The attention actions answer for workflow kinds and unknown items without a core.
    for (op, params) in [
        ("attention.dismiss", json!({"id": "orchestrator_failed:r1"})),
        ("attention.dismiss", json!({"id": "publish_hold:r1"})),
        (
            "attention.snooze",
            json!({"id": "budget_run:r1", "for": "1h"}),
        ),
        ("attention.dismiss", json!({"id": "nothing:here"})),
    ] {
        let error = error_of(&sb, &service, op, params.clone());
        assert_eq!(error["code"], "unknown_task", "{op}: {error}");
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .starts_with("unknown attention item"),
            "{op}: {error}"
        );
    }

    // A run's review gate stays until the work is decided, whoever asks.
    let error = error_of(
        &sb,
        &service,
        "attention.dismiss",
        json!({"id": "run_review:r1"}),
    );
    assert_eq!(error["code"], "not_allowed", "{error}");

    // An unknown work item for the waive and the stop answers as TypeScript's registry does.
    for (op, params) in [
        (
            "dispatch.dependencies.waive",
            json!({"id": "w_1", "dependency": "w_2", "reason": "ok", "expect_rev": 1}),
        ),
        ("dispatch.stop", json!({"id": "w_1"})),
        ("dispatch.review", json!({"id": "w_1", "accepted": true})),
        ("task.send", json!({"id": "t_nothere", "text": "hi"})),
    ] {
        let error = error_of(&sb, &service, op, params);
        assert_ne!(error["code"], "unavailable", "{op}: {error}");
    }
}

/// The stdio door shares the decisions: previews and the waive answer natively there too.
#[test]
fn the_sweep_b_inputs_answer_natively_over_stdio() {
    let sb = setup();
    let repo = sb.repo().display().to_string();
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let reply = rpc.call("dispatch.explain", json!({"repo": repo, "goal": "g"}));
    assert_eq!(reply["result"]["kind"]["source"], "unknown", "{reply}");
    let reply = rpc.call("dispatch.preview", json!({"goal": "g"}));
    assert_eq!(reply["error"]["data"]["code"], "invalid_input", "{reply}");
    assert!(
        reply["error"]["message"]
            .as_str()
            .unwrap()
            .contains("repo: Invalid input"),
        "{reply}"
    );
    for (op, params) in [
        ("attention.dismiss", json!({"id": "step_failed:r1"})),
        ("dispatch.stop", json!({"id": "w_1"})),
        ("task.send", json!({"id": "t_nothere", "text": "hi"})),
        (
            "dispatch.enforcement.consent",
            json!({"account": "codex", "granted": false}),
        ),
    ] {
        let reply = rpc.call(op, params);
        assert_ne!(
            reply["error"]["data"]["code"], "unavailable",
            "{op}: {reply}"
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

/// `doctor.fix.delegate` over stdio with a fresh stored report: the refusals are native replies.
#[test]
fn doctor_fix_delegate_answers_natively_over_stdio() {
    let sb = setup();
    let diagnostics = sb.pacer_home().join("diagnostics");
    fs::create_dir_all(&diagnostics).unwrap();
    let report = json!({"checkedAt": now_s(), "checks": [
        {"name": "service", "level": "ok", "detail": "fine"},
    ]});
    fs::write(diagnostics.join("doctor-latest.json"), report.to_string()).unwrap();
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let reply = rpc.call(
        "doctor.fix.delegate",
        json!({"check": "no-such-check", "scope": "fix"}),
    );
    assert_eq!(reply["error"]["data"]["code"], "not_found", "{reply}");
    assert!(
        reply["error"]["message"]
            .as_str()
            .unwrap()
            .contains("No diagnostics check has that name"),
        "{reply}"
    );
    let reply = rpc.call(
        "doctor.fix.delegate",
        json!({"check": "service", "scope": "fix"}),
    );
    assert_eq!(reply["error"]["data"]["code"], "conflict", "{reply}");
    assert_eq!(rpc.finish(), Some(0));
}

/// A running interactive task: `task.send` types into its session host, and a task with no
/// terminal is refused with the TypeScript text and hint.
#[cfg(unix)]
#[test]
fn task_send_reaches_a_running_interactive_task_core_off() {
    use std::time::Duration;
    let mut sb = setup();
    let run = sb.scratch("lane");
    let capture = run.join("captured-input");
    sb.stub_script(
        "send-input",
        "#!/bin/sh\nwhile IFS= read -r line; do printf '%s\\n' \"$line\" >> \"$CAPTURE\"; done\n",
    );
    sb.set_env("CAPTURE", capture.to_str().unwrap());
    fs::write(
        run.join("session.json"),
        json!({"argv": [sb.stubs_dir().join("send-input")], "cwd": sb.repo(),
            "interactive": true, "pacerHome": sb.pacer_home()})
        .to_string(),
    )
    .unwrap();
    fs::write(run.join("interactive.json"), "{}").unwrap();
    let host = sb.session(&run);
    assert!(sb.wait_until(Duration::from_secs(6), || {
        run.join("session.sock").exists() || run.join("session.sock.path").exists()
    }));
    let (live, bare) = ("t-20261215-100000-abcd", "t-20261215-100001-abcd");
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
    for (id, run_part) in [
        (live, json!({"dir": run, "pid": host.pid()})),
        (bare, Value::Null),
    ] {
        let mut task = json!({"id": id, "rev": 1, "state": "running", "createdAt": 1.0,
            "brief": {"repo": sb.repo(), "goal": "interactive"}, "attempts": []});
        if !run_part.is_null() {
            task["run"] = run_part;
        }
        store.insert(&task, 1.0).unwrap();
    }
    let service = sb.serve_ready();
    let sent = result_of(
        &sb,
        &service,
        "task.send",
        json!({"id": live, "text": "hello from send"}),
    );
    assert_eq!(sent["id"], live, "{sent}");
    assert!(sb.wait_until(Duration::from_secs(3), || {
        fs::read_to_string(&capture)
            .unwrap_or_default()
            .contains("hello from send")
    }));
    let error = error_of(
        &sb,
        &service,
        "task.send",
        json!({"id": bare, "text": "hello"}),
    );
    assert_eq!(error["code"], "unavailable", "{error}");
    assert_eq!(
        error["message"], "this task has no live terminal to send into",
        "{error}"
    );
    assert!(
        error["hint"]
            .as_str()
            .unwrap()
            .starts_with("only an interactive lane"),
        "{error}"
    );
}

/// The attention store cases TypeScript distinguishes: an array root succeeds without a write,
/// a primitive root is an internal error, and neither answers `unavailable`.
#[test]
fn attention_store_cases_answer_natively() {
    let sb = setup();
    let service = sb.serve_ready();
    let task = "t-20261215-110000-abcd";
    pacer_store::TaskStore::open(sb.pacer_home())
        .unwrap()
        .insert(
            &json!({"id": task, "rev": 1, "state": "failed", "createdAt": now_s(),
                "settledAt": now_s(), "brief": {"repo": sb.repo(), "goal": "broke"},
                "attempts": [], "result": {"summary": "failed", "exitCode": 1}}),
            now_s(),
        )
        .unwrap();
    let state = sb.pacer_home().join("state");
    fs::create_dir_all(&state).unwrap();
    let id = format!("failed:{task}");
    for (stored, code) in [("[]", None), ("5", Some("internal")), ("{\"x\":[]}", None)] {
        fs::write(state.join("attention.json"), stored).unwrap();
        let reply = sb.http(&service, "attention.snooze", json!({"id": id, "for": "1h"}));
        let body = reply.json();
        match code {
            Some(code) => assert_eq!(body["error"]["code"], code, "{stored}: {}", reply.body),
            None => assert!(
                body.get("result").is_some() || body["error"]["code"] == "unknown_task",
                "{stored}: {}",
                reply.body
            ),
        }
        assert_ne!(
            body["error"]["code"], "unavailable",
            "{stored}: {}",
            reply.body
        );
    }
}

/// `dispatch.stop` and `dispatch.review` under a work grant answer natively, scoped to the
/// grant's subtree.
#[cfg(feature = "test-seams")]
#[test]
fn stop_and_review_under_a_work_grant_answer_natively() {
    let mut sb = setup();
    let tid = "t-20261215-120000-abcd";
    let other = "t-20261215-120001-abcd";
    let now = now_s();
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
    for id in [tid, other] {
        store
            .insert(
                &json!({"id": id, "rev": 1, "state": "running", "createdAt": now,
                    "brief": {"repo": sb.repo(), "goal": "work"}, "attempts": [],
                    "worktree": sb.repo(), "executor": "codex"}),
                now,
            )
            .unwrap();
    }
    let mut state = pacer_lifecycle::AdmissionState::open(sb.pacer_home()).unwrap();
    for id in [tid, other] {
        state
            .tasks
            .connection()
            .unwrap()
            .execute(
                "INSERT INTO work_nodes(task_id,parent_id,root_id,depth,options,dependencies) VALUES(?,NULL,?,0,?, '[]')",
                rusqlite::params![id, id, json!({"allowDelegation": true}).to_string()],
            )
            .unwrap();
    }
    let token =
        pacer_lifecycle::work_grants::issue_work_grant(store.connection().unwrap(), tid, 1, now)
            .unwrap();
    sb.set_env("PACER_WORK_GRANT", &token);
    sb.set_env("PACER_ROLE", "executor");
    sb.set_env("PACER_TASK_ID", tid);
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    for (op, params) in [
        ("dispatch.stop", json!({"id": other})),
        ("dispatch.review", json!({"id": other, "accepted": true})),
        ("dispatch.stop", json!({"id": "t-20261215-129999-abcd"})),
        ("dispatch.review", json!({"id": tid, "accepted": true})),
    ] {
        let reply = rpc.call(op, params.clone());
        let error = &reply["error"];
        assert!(error.is_object(), "{op} {params}: {reply}");
        assert_ne!(
            error["data"]["code"], "unavailable",
            "{op} {params}: {reply}"
        );
    }
    let reply = rpc.call("dispatch.stop", json!({"id": tid}));
    assert!(reply["result"].is_object(), "{reply}");
    assert_eq!(rpc.finish(), Some(0));
}

/// A desktop client of the sandbox's registry, as the macOS app registers it.
fn register_desktop(sb: &Sandbox, service: &Service, notifier: bool) -> String {
    let reply = result_of(
        sb,
        service,
        "client.register",
        json!({"kind": "desktop", "version": "1", "notifier": notifier}),
    );
    reply["client_id"].as_str().unwrap().to_owned()
}

fn health_file(sb: &Sandbox) -> Value {
    let raw = fs::read(sb.pacer_home().join("state/notification-health.json")).unwrap();
    serde_json::from_slice(&raw).unwrap()
}

/// Step 15.4: the four notification operations over HTTP with the core off. The service posts
/// nothing itself (the desktop client does), so no notifier runs: the outbox line and the
/// health record are the whole effect, and both live in the sandbox's pacer home.
#[test]
fn the_notification_operations_answer_natively() {
    let sb = setup();
    let service = sb.serve_ready();

    // No desktop yet: the test and the request cannot be delivered, the check says why.
    for (op, params) in [
        ("notifications.test", json!({})),
        ("notifications.request", json!({"wait_s": 0})),
    ] {
        let error = error_of(&sb, &service, op, params);
        assert_eq!(error["code"], "unavailable", "{op}: {error}");
        assert_eq!(
            error["message"], "The pacer app isn't open",
            "{op}: {error}"
        );
        assert_eq!(
            error["hint"], "Open the pacer app, then retry.",
            "{op}: {error}"
        );
    }
    let check = result_of(&sb, &service, "notifications.health", json!({}));
    assert_eq!(check["name"], "Notifications", "{check}");
    assert_eq!(check["level"], "info", "{check}");
    assert_eq!(
        check["detail"], "The pacer app isn't open; banners come from the system fallback",
        "{check}"
    );
    let error = error_of(
        &sb,
        &service,
        "notifications.ack",
        json!({"client_id": "nobody", "key": "k", "delivered": true}),
    );
    assert_eq!(error["code"], "not_allowed", "{error}");
    assert_eq!(
        error["message"], "notifications.ack requires a live desktop client",
        "{error}"
    );

    // A desktop that is not a notifier is blocked, not closed.
    let quiet = register_desktop(&sb, &service, false);
    let error = error_of(&sb, &service, "notifications.test", json!({}));
    assert_eq!(
        error["message"], "macOS blocks pacer notifications",
        "{error}"
    );

    // A notifier: the pending handle is written, one notify entity reaches the outbox.
    let desktop = register_desktop(&sb, &service, true);
    let sent = result_of(&sb, &service, "notifications.test", json!({}));
    let key = sent["key"].as_str().unwrap().to_owned();
    assert!(key.starts_with("test:"), "{sent}");
    assert_eq!(sent["client_id"], desktop.as_str(), "{sent}");
    let record = health_file(&sb);
    assert_eq!(record["key"], key.as_str(), "{record}");
    assert_eq!(record["client_id"], desktop.as_str(), "{record}");
    assert_eq!(record["sent_at"], sent["sent_at"], "{record}");
    let outbox = fs::read_to_string(sb.pacer_home().join("link/outbox.jsonl")).unwrap();
    let line = outbox
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .find(|l| l["envelope"]["data"]["id"] == key.as_str())
        .unwrap_or_else(|| panic!("no notify entity in the outbox: {outbox}"));
    assert_eq!(line["envelope"]["data"]["kind"], "notify", "{line}");
    assert_eq!(
        line["envelope"]["data"]["value"]["recipients"],
        json!([desktop]),
        "{line}"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(sb.pacer_home().join("state/notification-health.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    // Edge acks: a bad shape, a desktop the test did not target, a stale key.
    let error = error_of(&sb, &service, "notifications.ack", json!({"delivered": 1}));
    assert_eq!(error["code"], "invalid_input", "{error}");
    let message = error["message"].as_str().unwrap();
    assert!(
        message.contains("client_id: Invalid input: expected string, received undefined")
            && message.contains("delivered: Invalid input: expected boolean, received number"),
        "{message}"
    );
    let error = error_of(
        &sb,
        &service,
        "notifications.ack",
        json!({"client_id": quiet, "key": key, "delivered": true}),
    );
    assert_eq!(
        error["message"], "notifications.ack client mismatch",
        "{error}"
    );
    result_of(
        &sb,
        &service,
        "notifications.ack",
        json!({"client_id": desktop, "key": "stale", "delivered": false, "error": "no \u{7}banner"}),
    );
    let record = health_file(&sb);
    assert_eq!(record["last_error"]["message"], "no banner", "{record}");
    assert!(record.get("acked_at").is_none(), "{record}");

    // The real ack, then the check sees a tested desktop once it reports its permission.
    let ok = result_of(
        &sb,
        &service,
        "notifications.ack",
        json!({"client_id": desktop, "key": key, "delivered": true}),
    );
    assert_eq!(ok, json!({"ok": true}));
    let record = health_file(&sb);
    assert_eq!(record["delivered"], true, "{record}");
    assert!(record["acked_at"].is_number(), "{record}");
    result_of(
        &sb,
        &service,
        "client.heartbeat",
        json!({"client_id": desktop, "notification_permission": "authorized", "notification_alerts": "banner"}),
    );
    let check = result_of(&sb, &service, "notifications.health", json!({}));
    assert_eq!(check["level"], "ok", "{check}");
    assert_eq!(
        check["detail"], "Banners allowed \u{b7} test delivered",
        "{check}"
    );
    assert_eq!(check["evidence"], "tested", "{check}");
    let answered = result_of(&sb, &service, "notifications.request", json!({"wait_s": 1}));
    assert_eq!(
        answered,
        json!({"client_id": desktop, "permission": "authorized"})
    );

    // Edge requests: a fraction, a negative, past the cap.
    for (wait, text) in [
        (
            json!(1.5),
            "wait_s: Invalid input: expected int, received number",
        ),
        (json!(-1), "wait_s: Too small: expected number to be >=0"),
        (json!(26), "wait_s: Too big: expected number to be <=25"),
    ] {
        let error = error_of(
            &sb,
            &service,
            "notifications.request",
            json!({"wait_s": wait}),
        );
        assert_eq!(error["message"], text, "{error}");
    }
}

/// The stdio door answers the same operations with the core off.
#[test]
fn the_notification_operations_answer_natively_over_stdio() {
    let sb = setup();
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let reply = rpc.call("notifications.test", json!({}));
    assert_eq!(reply["error"]["data"]["code"], "unavailable", "{reply}");
    assert_eq!(
        reply["error"]["message"], "The pacer app isn't open",
        "{reply}"
    );
    let reply = rpc.call("notifications.health", json!({}));
    assert_eq!(reply["result"]["name"], "Notifications", "{reply}");
    assert_eq!(reply["result"]["level"], "info", "{reply}");
    let registered = rpc.call(
        "client.register",
        json!({"kind": "desktop", "version": "1", "notifier": true}),
    );
    let desktop = registered["result"]["client_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let sent = rpc.call("notifications.test", json!({}));
    let key = sent["result"]["key"].as_str().unwrap().to_owned();
    assert_eq!(sent["result"]["client_id"], desktop.as_str(), "{sent}");
    let reply = rpc.call(
        "notifications.ack",
        json!({"client_id": desktop, "key": key, "delivered": true}),
    );
    assert_eq!(reply["result"], json!({"ok": true}), "{reply}");
    let reply = rpc.call(
        "notifications.ack",
        json!({"client_id": "", "key": "k", "delivered": true}),
    );
    assert_eq!(reply["error"]["data"]["code"], "invalid_input", "{reply}");
    assert_eq!(
        reply["error"]["message"], "client_id: Too small: expected string to have >=1 characters",
        "{reply}"
    );
    let reply = rpc.call("notifications.request", json!({"wait_s": 0}));
    assert_eq!(reply["result"], json!({"client_id": desktop}), "{reply}");
    let record: Value = serde_json::from_slice(
        &fs::read(sb.pacer_home().join("state/notification-health.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        (record["key"].as_str(), record["delivered"].as_bool()),
        (Some(key.as_str()), Some(true))
    );
    assert_eq!(rpc.finish(), Some(0));
}

/// S1-X9: with the core on a body serde_json rejects but `JSON.parse` reads (a lone surrogate
/// escape, an exponent past the f64 range) goes to the core for the delegation and dispatch
/// lifecycle operations; with the core off it is answered natively as "body is not JSON".
#[test]
fn a_body_serde_rejects_reaches_the_core_with_the_core_on() {
    let on = setup_with(Opts::core_on());
    let service = on.serve_ready();
    // The core child may still be starting: wait until a forwarded request reaches it.
    assert!(
        on.wait_until(std::time::Duration::from_secs(30), || {
            forwarded_to_fake_core(
                &on.http(&service, "attention.dismiss", json!({"id": "setup:usage"}))
                    .body,
            )
        }),
        "the fake core never answered"
    );
    let bodies: [(&str, &[u8]); 4] = [
        ("dispatch.submit", br#"{"goal":"\ud83d","repo":""}"#),
        ("dispatch.wait", br#"{"id":"missing","timeout_s":1e400}"#),
        ("task.delegate", br#"{"goal":"\udfff","repo":"/r"}"#),
        ("task.retry", br#"{"id":"t","expect_rev":1e400}"#),
    ];
    for (op, body) in bodies {
        let reply = on.http_request(
            &service,
            "POST",
            &format!("/v3/ops/{op}"),
            &[("content-type", "application/json")],
            Some(body),
        );
        assert!(forwarded_to_fake_core(&reply.body), "{op}: {}", reply.body);
    }
    let off = setup();
    let service = off.serve_ready();
    for (op, body) in bodies {
        let reply = off.http_request(
            &service,
            "POST",
            &format!("/v3/ops/{op}"),
            &[("content-type", "application/json")],
            Some(body),
        );
        assert_eq!(reply.status, 400, "{op}: {}", reply.body);
        assert!(
            reply.body.contains("body is not JSON"),
            "{op}: {}",
            reply.body
        );
    }
}

/// S1.15.9e: `task.ask` is how an executor asks its planner a question. With the core off an
/// executor session (`PACER_ROLE=executor`, its own `PACER_TASK_ID`) records the question on its
/// running task and the service answers it: a second question while one is open, another
/// task's id, a settled task and an over-long text are refused as TypeScript refuses them, and
/// the person's answer then reaches the task.
#[test]
fn task_ask_from_an_executor_session_records_the_question_and_the_answer_resumes_it() {
    let mut sb = setup();
    let (asking, settled, other, waiting) = (
        "t-20261216-100000-a001",
        "t-20261216-100001-a002",
        "t-20261216-100002-a003",
        "t-20261216-100003-a004",
    );
    let now = now_s();
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
    for (id, state) in [
        (asking, "running"),
        (settled, "done"),
        (other, "running"),
        (waiting, "needs_input"),
    ] {
        let mut task = json!({"id": id, "rev": 1, "state": state, "createdAt": now,
            "brief": {"repo": sb.repo(), "goal": "ask me"}, "attempts": []});
        if state == "done" {
            task["settledAt"] = json!(now);
        }
        if state == "needs_input" {
            task["harnessSession"] = json!("session-1");
            task["question"] = json!({"text": "which one?", "at": now});
        }
        store.insert(&task, now).unwrap();
    }
    drop(store);
    let service = sb.serve_ready();

    fn session(sb: &mut Sandbox, own: &str) -> Rpc {
        sb.set_env("PACER_ROLE", "executor");
        sb.set_env("PACER_TASK_ID", own);
        let mut rpc = sb.stdio();
        let hello = rpc.call("hello", json!({"protocol": 3}));
        assert!(hello["result"].is_object(), "{hello}");
        rpc
    }
    let code_of = |reply: &Value| reply["error"]["data"]["code"].clone();
    let mut rpc = session(&mut sb, asking);

    // Refusals: another task's id, an over-long question, then a valid one.
    let reply = rpc.call("task.ask", json!({"id": other, "text": "not mine"}));
    assert_eq!(code_of(&reply), "not_allowed", "{reply}");
    assert_eq!(
        reply["error"]["message"], "pacer ask works only inside a delegated task",
        "{reply}"
    );
    let reply = rpc.call("task.ask", json!({"id": asking, "text": "q".repeat(1001)}));
    assert_eq!(code_of(&reply), "invalid_input", "{reply}");
    let reply = rpc.call("task.ask", json!({"id": asking, "text": "A or B?"}));
    assert_eq!(reply["result"]["id"], asking, "{reply}");
    assert_eq!(reply["result"]["question"]["text"], "A or B?", "{reply}");
    // One question at a time.
    let reply = rpc.call("task.ask", json!({"id": asking, "text": "again"}));
    assert_eq!(code_of(&reply), "conflict", "{reply}");
    assert_eq!(
        reply["error"]["message"], "already asked; stop and wait for the answer",
        "{reply}"
    );
    assert_eq!(rpc.finish(), Some(0));

    // The question is on the stored record, and the person reads it through the service.
    let stored = pacer_store::TaskStore::open(sb.pacer_home())
        .unwrap()
        .read(asking)
        .unwrap()
        .unwrap();
    assert_eq!(stored["question"]["text"], "A or B?", "{stored}");
    assert_eq!(stored["state"], "running", "{stored}");
    let read = result_of(&sb, &service, "task.get", json!({"id": asking}));
    assert_eq!(read["question"]["text"], "A or B?", "{read}");

    // A settled task cannot ask.
    let mut rpc = session(&mut sb, settled);
    let reply = rpc.call("task.ask", json!({"id": settled, "text": "late"}));
    assert_eq!(code_of(&reply), "conflict", "{reply}");
    assert_eq!(reply["error"]["message"], "task is not running", "{reply}");
    assert_eq!(rpc.finish(), Some(0));

    // The person's answer resumes the task that asked and stopped.
    let answered = result_of(
        &sb,
        &service,
        "task.answer",
        json!({"id": waiting, "text": "the first"}),
    );
    assert_eq!(answered["task"]["task_id"], waiting, "{answered}");
    assert_eq!(answered["retry"]["state"], "queued", "{answered}");
    assert_eq!(
        answered["task"]["question"]["answer"], "the first",
        "{answered}"
    );
}
