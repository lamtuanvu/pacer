#![allow(clippy::unwrap_used, clippy::expect_used)]
//! S1.15: no S1 operation reaches the TypeScript core with it off. Every S1 operation in the op
//! catalog gets a minimal valid request and one edge request (an unknown key, which every strict
//! schema refuses) over HTTP in a core-off sandbox. None may answer `unavailable` (the code a
//! forward answers without a core) and none may write the core-skip line (the sandbox checks on
//! drop; no scenario here allows a core reach).
//!
//! Steps that still forward are listed, by owner, in [`NOT_YET`]; each is removed by the step
//! that makes it native (15.3 dispatch, attention, send and doctor fix; 15.4 notifications).
//! Everything else in S1 is covered, and the list is checked against the catalog so it cannot
//! name an operation that does not exist or has left S1.
use pacer_acceptance::{Opts, Recipe, Sandbox, Service};
use serde_json::{Map, Value, json};
use std::{collections::BTreeSet, fs};

const CATALOG: &str = include_str!("../../server-ops/src/op_catalog.json");
const SLICES: &str = include_str!("../../server-ops/src/op_slices.json");

/// S1 operations whose core-off answer is not native yet, with the step that owns them.
const NOT_YET: &[(&str, &str)] = &[
    // 15.4: no native handler yet (`notifications.get` and `.set` are native).
    ("notifications.ack", "15.4"),
    ("notifications.health", "15.4"),
    ("notifications.request", "15.4"),
    ("notifications.test", "15.4"),
];

/// S1 operations that legitimately answer `unavailable` core-off because their owner is not
/// built here (none today; an entry needs the owner named).
const KNOWN_UNAVAILABLE: &[(&str, &str)] = &[];

const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  claude-code: {}\n  codex: {}\nrouting:\n  - default: [codex]\n";

fn setup() -> Sandbox {
    let sb = Sandbox::new(Opts::core_off());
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
    let unavailable = code == "unavailable" || reply.status == 502 || reply.status == 503;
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

/// The catalog-driven check: a minimal valid request and an edge request for every S1 operation
/// that is not listed as not yet native.
#[test]
fn every_s1_operation_answers_with_the_core_off() {
    let mut sb = setup();
    // The snapshot pump still reads the core's parts until step 15.5.
    sb.allow_core_reach("snapshot (core parts)");
    let service = sb.serve_ready();
    let catalog: Value = serde_json::from_str(CATALOG).unwrap();
    let skipped: BTreeSet<&str> = NOT_YET
        .iter()
        .chain(KNOWN_UNAVAILABLE)
        .map(|(op, _)| *op)
        .collect();
    let mut covered = 0;
    let mut failures = Vec::new();
    for op in s1_ops() {
        if skipped.contains(op.as_str()) {
            continue;
        }
        let schema = &catalog[&op]["params"];
        for (params, what) in [
            (sample(schema), "minimal"),
            (json!({"__edge__": 1}), "edge"),
        ] {
            if let Some(failure) = not_native(&sb, &service, &op, params, what) {
                failures.push(failure);
            }
        }
        covered += 1;
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert!(covered >= 70, "only {covered} operations were exercised");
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
    let mut sb = setup();
    sb.allow_core_reach("snapshot (core parts)");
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

    // `until` past what JSON.stringify can be matched for is refused as input, not forwarded.
    let error = error_of(
        &sb,
        &service,
        "mode.hold",
        json!({"mode": "strict", "until": 1e30}),
    );
    assert_eq!(error["code"], "invalid_input", "{error}");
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

    // A strategy that does not load: every group answers with loadStrategy's text.
    fs::write(sb.pacer_home().join("strategy.yaml"), "planner: [\n").unwrap();
    for (op, params) in [
        ("routing.route", json!({})),
        ("task.retry_options", json!({"id": id})),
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
        (
            "mode.hold",
            json!({"mode": "strict", "until": 1e30}),
            "until",
        ),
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

    // No kind: the classifier plugin is not called, the kind stays unknown and says why.
    for via in ["delegate", "dispatch"] {
        let explanation = result_of(
            &sb,
            &service,
            "dispatch.explain",
            json!({"repo": repo, "goal": "fix the flaky test", "via": via}),
        );
        assert_eq!(
            explanation["kind"],
            json!({"value": null, "source": "unknown"})
        );
        assert!(
            codes(&explanation).contains(&"classifier_unavailable".to_owned()),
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

    // A decision engine that is a plugin cannot run here: the explanation says so and ranks by
    // the ladder; a preview takes the ladder as its fallback.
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
    let preview = result_of(
        &sb,
        &service,
        "dispatch.preview",
        json!({"repo": repo, "goal": "g", "kind": "debug"}),
    );
    assert_eq!(preview["fallback"]["from"], "plugin:decider", "{preview}");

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
    let mut sb = setup();
    sb.allow_core_reach("snapshot (core parts)");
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
