//! Golden test for the front-door forward decision.
//!
//! Records, for every native v3 operation over a fixed set of representative
//! contexts and params, whether the request stays forwarded to the TypeScript
//! core. The decisions were recorded from the original serve chain as it stood
//! on origin and frozen in `crates/server/tests/golden/forward.json`.
//!
//! The HTTP and stdio doors both call `crate::native::forward::stays_forwarded`;
//! the `forward_matches_golden` test asserts that shared function reproduces the
//! frozen decisions, so a lane can no longer drift the two doors or change a
//! decision silently.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::registry;
use pacer_foundation::Ctx;
use serde_json::{Value, json};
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
type ContextRow = (&'static str, &'static [(&'static str, &'static str)], f64);

const CONTEXTS: &[ContextRow] = &[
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

fn ops() -> Vec<String> {
    registry("")
        .names()
        .into_iter()
        .map(str::to_owned)
        .collect()
}

/// Builds the golden map: op -> context -> ("empty"|"representative") -> bool.
fn build_golden() -> serde_json::Map<String, Value> {
    let mut all = serde_json::Map::new();
    for op in ops() {
        let mut by_ctx = serde_json::Map::new();
        for (ctx_name, env, now) in CONTEXTS {
            let ctx = make_ctx(env, *now);
            let empty = crate::native::forward::stays_forwarded(&ctx, &op, &json!({}));
            let rep = representative_params(&op);
            let rep_same = rep == json!({});
            let repv = if rep_same {
                empty
            } else {
                crate::native::forward::stays_forwarded(&ctx, &op, &rep)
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

/// Regenerates `crates/server/tests/golden/forward.json` from `forward::stays_forwarded`. Run
/// once to (re)write the golden: `FORWARD_GOLDEN_WRITE=1 cargo test -p pacer-server forward_writes_golden`.
#[test]
fn forward_writes_golden() {
    if std::env::var("FORWARD_GOLDEN_WRITE").as_deref() != Ok("1") {
        return;
    }
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden/forward.json");
    let text = serde_json::to_vec_pretty(&Value::Object(build_golden())).unwrap();
    std::fs::write(&path, text).unwrap();
    eprintln!("wrote {}", path.display());
}

/// The HTTP and stdio doors both call `forward::stays_forwarded`; it must
/// reproduce the origin decisions frozen in `crates/server/tests/golden/forward.json`
/// for every v3 op, over the representative contexts and params.
#[test]
fn forward_matches_golden() {
    let golden: Value =
        serde_json::from_str(include_str!("../../../tests/golden/forward.json")).unwrap();
    let golden = golden.as_object().expect("golden is an object");
    for op in ops() {
        let by_ctx = golden
            .get(&op)
            .unwrap_or_else(|| panic!("op {op} missing from golden"));
        for (ctx_name, env, now) in CONTEXTS {
            let ctx = make_ctx(env, *now);
            let expected = &by_ctx[*ctx_name];
            let got_empty = crate::native::forward::stays_forwarded(&ctx, &op, &json!({}));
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

/// Golden rows never exercise the params/state-dependent guards of
/// `config.set` and `repo.remove`; build a real triggering input for each and
/// check the shared decision is true for that op and false for another op.
#[test]
fn door_agnostic_guards_trigger_only_for_their_op() {
    let dir = std::env::temp_dir().join(format!("pacer_forward_trigger_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // `state` as a plain file makes `repo.remove` need the TypeScript core.
    std::fs::write(dir.join("state"), b"x").unwrap();
    let ctx = pacer_foundation::Ctx::with(
        "/nonexistent".into(),
        dir.clone(),
        Default::default(),
        1000.0,
    );
    let result = std::panic::catch_unwind(|| {
        let set = json!({"key": "execution.backend", "value": "orca"});
        assert!(crate::native::forward::stays_forwarded(
            &ctx,
            "config.set",
            &set
        ));
        assert!(!crate::native::forward::stays_forwarded(
            &ctx,
            "config.get",
            &set
        ));
        let rm = json!({"key": "k"});
        assert!(crate::native::forward::stays_forwarded(
            &ctx,
            "repo.remove",
            &rm
        ));
        assert!(!crate::native::forward::stays_forwarded(
            &ctx, "repo.get", &rm
        ));
    });
    let _ = std::fs::remove_dir_all(&dir);
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}
