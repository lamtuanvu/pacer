//! Golden test for the front-door forward decision.
//!
//! Records, for every native v3 operation over a fixed set of representative
//! contexts and params, whether the request stays forwarded to the TypeScript
//! core, using the ORIGINAL serve chain exactly as it stood on origin (the
//! `stays_forwarded_origin` replica below derived line-for-line from
//! `serve/mod.rs`). The decision is written to `crates/server/golden_forward.json`.
//!
//! After the per-area router split, the HTTP and stdio doors both call
//! `crate::native::forward::stays_forwarded`; the `forward_matches_golden`
//! test asserts that shared function reproduces the origin decisions, so a lane
//! can no longer drift the two doors or change a decision silently.

use super::registry;
use pacer_foundation::Ctx;
use serde_json::{json, Value};
use std::path::PathBuf;

fn home() -> PathBuf {
    std::env::temp_dir().join(format!("pacer_forward_golden_{}", std::process::id()))
}

fn make_ctx(env: &[(&str, &str)], now: f64) -> Ctx {
    std::fs::create_dir_all(home()).ok();
    let env = env
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    pacer_foundation::Ctx::with("/nonexistent".into(), home(), env, now)
}

/// Representative contexts: an unprivileged caller, work-grant and
/// enforcement identities, an executor session, and a far-future timestamp.
const CONTEXTS: &[(&str, &[(&str, &str)], f64)] = &[
    ("base", &[], 1000.0),
    ("work-grant", &[("PACER_WORK_GRANT", "grant-1")], 1000.0),
    ("enforcement", &[("PACER_ENFORCEMENT_TOKEN", "tok")], 1000.0),
    ("executor", &[("PACER_ROLE", "executor")], 1000.0),
    ("late", &[], 2_000_000_000.0),
];

/// Representative request params for ops whose predicate inspects params;
/// anything else uses `{}`.
fn representative_params(op: &str) -> Value {
    match op {
        "config.set" => json!({"planner": "typed"}),
        "repo.remove" => json!({"ids": ["r"]}),
        "task.dismiss" => json!({"ids": ["t"]}),
        "msg.send" => json!({"kind": "answer", "reply_to": "m"}),
        "mode.hold" => json!({"planner": "typed"}),
        "runner.set" => json!({"id": "r", "model": "m"}),
        "routing.route" => json!({"goal": "g"}),
        _ => json!({}),
    }
}

/// The original serve chain (origin `serve/mod.rs` lines 197-224), evaluated
/// with a single fixed `ctx`, exactly as the HTTP door did.
fn stays_forwarded_origin(ctx: &Ctx, op: &str, params: &Value) -> bool {
    (op == "config.set" && crate::native::config_set_stays_forwarded(ctx, params))
        || crate::native::status_residue_stays_forwarded(ctx, op, params)
        || (op == "repo.remove" && crate::native::repo_remove_stays_forwarded(ctx, params))
        || crate::native::project_messaging_stays_forwarded(ctx, op, params)
        || crate::native::msg_stays_forwarded(op, ctx)
        || crate::native::workflow_hold_stays_forwarded(ctx, op, params)
        || crate::native::msg_answer_stays_forwarded(op, ctx, params)
        || crate::native::repo_registry_stays_forwarded(ctx, op, params)
        || crate::native::discovery_stays_forwarded(ctx, op, params)
        || crate::native::desktop_reconcile_stays_forwarded(op)
        || crate::native::assistant_stays_forwarded(ctx, op, params)
        || crate::native::dependencies_waive_stays_forwarded(op, params)
        || crate::native::insights_stays_forwarded(op, params)
        || crate::native::planning_stays_forwarded(ctx, op, params)
        || crate::native::dispatch_lifecycle_stays_forwarded(ctx, op, params)
        || crate::native::job_strategy_setup_stays_forwarded(ctx, op, params)
        || crate::native::runner_attention_stays_forwarded(ctx, op, params)
        || crate::native::service_agent_stays_forwarded(ctx, op, params)
        || crate::native::account_stays_forwarded(ctx, op, params)
        || crate::native::host_stays_forwarded(ctx, op, params)
        || crate::native::strategy_settings_stays_forwarded(ctx, op, params)
        || crate::native::dispatch_preview_stays_forwarded(ctx, op, params)
        || crate::native::dispatch_enforcement_stays_forwarded(ctx, op, params)
        || crate::native::session_lifecycle_stays_forwarded(ctx, op, params)
        || crate::native::client_stays_forwarded(ctx, op)
        || crate::native::terminal_stays_forwarded(ctx, op, params)
}

fn ops() -> Vec<String> {
    registry("").names().into_iter().map(str::to_owned).collect()
}

/// Builds the golden map: op -> context -> ("empty"|"representative") -> bool.
fn build_golden() -> serde_json::Map<String, Value> {
    let mut all = serde_json::Map::new();
    for op in ops() {
        let mut by_ctx = serde_json::Map::new();
        for (ctx_name, env, now) in CONTEXTS {
            let ctx = make_ctx(env, *now);
            let empty = stays_forwarded_origin(&ctx, &op, &json!({}));
            let rep = representative_params(&op);
            let rep_same = rep == json!({});
            let repv = if rep_same {
                empty
            } else {
                stays_forwarded_origin(&ctx, &op, &rep)
            };
            by_ctx.insert(
                (*ctx_name).to_owned(),
                json!({"empty": empty, "representative": repv}),
            );
        }
        all.insert(op, Value::Object(by_ctx));
    }
    all
}

/// Regenerates `crates/server/golden_forward.json` from the origin chain. Run
/// once to (re)write the golden: `FORWARD_GOLDEN_WRITE=1 cargo test -p pacer-server forward_writes_golden`.
#[test]
fn forward_writes_golden() {
    if std::env::var("FORWARD_GOLDEN_WRITE").as_deref() != Ok("1") {
        return;
    }
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("golden_forward.json");
    let text = serde_json::to_vec_pretty(&Value::Object(build_golden())).unwrap();
    std::fs::write(&path, text).unwrap();
    eprintln!("wrote {}", path.display());
}

/// The HTTP and stdio doors both call `forward::stays_forwarded`; it must
/// reproduce the origin decisions frozen in `crates/server/golden_forward.json`
/// for every v3 op, over the representative contexts and params.
#[test]
fn forward_matches_golden() {
    let golden: Value =
        serde_json::from_str(include_str!("../../../golden_forward.json")).unwrap();
    let golden = golden.as_object().expect("golden is an object");
    for op in ops() {
        let by_ctx = golden
            .get(&op)
            .unwrap_or_else(|| panic!("op {op} missing from golden"));
        for (ctx_name, env, now) in CONTEXTS {
            let ctx = make_ctx(env, *now);
            let expected = &by_ctx[*ctx_name];
            let got_empty =
                crate::native::forward::stays_forwarded(&ctx, &op, &json!({}));
            assert_eq!(
                got_empty,
                expected["empty"].as_bool().unwrap(),
                "op {op} ctx {ctx_name} (empty params)"
            );
            let rep = representative_params(&op);
            if rep != json!({}) {
                let got_rep = crate::native::forward::stays_forwarded(&ctx, &op, &rep);
                assert_eq!(
                    got_rep,
                    expected["representative"].as_bool().unwrap(),
                    "op {op} ctx {ctx_name} (representative params)"
                );
            }
        }
    }
}