//! The local reads a dispatch preview takes before it lists a runner (`executorExclusion` in
//! `src/executors/availability.ts`, the classifier check and the native-control enforcement
//! exclusion): answered here from the home's own files, with no provider I/O and no second
//! eligibility policy. [`native_parts`] answers the `dispatch.executor-guards` and
//! `dispatch.enforcement-exclusions` requests the preview asks its bridge.
#![allow(clippy::result_large_err)]
use pacer_config::strategy::load_strategy;
use pacer_config::strategy_write::{DraftPreview, preview_draft};
use pacer_dispatch::ReadOnlyStore;
use pacer_engine::evaluate_eligibility;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_routing::{
    classify::Config as ClassifierConfig,
    enforcement::{self, Version},
    runner::resolve_runner,
};
use pacer_status::{
    evidence::{
        account_scope, empty_evidence, evidence_fact, measured_budget_facts, read_evidence,
        reconcile_evidence,
    },
    marks::{active_limit_observations, read_blocked},
};
use serde_json::{Map, Value, json};
use std::path::Path;

/// `LIMIT_WINDOW_LENGTH_S` (`src/usage/freshness.ts`): a limit mark is a six-hour window.
const LIMIT_WINDOW_LENGTH_S: f64 = 21_600.0;

/// A runner or account name the way `parseRunnerId` reads it: `agent[#account][@host]`.
fn account_name<'a>(runner: Option<&'a Value>, id: &'a str) -> &'a str {
    if let Some(account) = runner.and_then(|r| r["account"].as_str()) {
        return account;
    }
    let left = id.split('@').next().unwrap_or(id);
    let mut parts = left.split('#');
    let agent = parts.next().unwrap_or(left);
    parts.next().unwrap_or(agent)
}

/// `executorGuard`: why a runner is held back by local state alone: `"Blocked by you"` or
/// `"exhausted"`.
pub fn executor_guard(ctx: &Ctx, strategy: &Value, id: &str) -> Option<&'static str> {
    let runner = resolve_runner(strategy, id);
    let name = account_name(runner, id);
    let runner_id = runner.and_then(|r| r["id"].as_str());
    let matches = |key: &str| {
        key == id
            || key == name
            || runner_id.is_some_and(|rid| {
                resolve_runner(strategy, key).and_then(|r| r["id"].as_str()) == Some(rid)
            })
    };
    if read_blocked(ctx).keys().any(|key| matches(key)) {
        return Some("Blocked by you");
    }
    let limits: Vec<Value> = active_limit_observations(ctx)
        .into_iter()
        .filter(|l| matches(&l.key))
        .map(|l| l.observation)
        .collect();
    let account = runner.and_then(|r| strategy["accounts"][r["account"].as_str()?].as_object());
    let (Some(runner), Some(account)) = (runner, account) else {
        return limits
            .iter()
            .any(|limit| limit["manual"] == true)
            .then_some("exhausted");
    };
    let account = Value::Object(account.clone());
    let scope = account_scope(&account, &strategy["hosts"]);
    let snapshot = read_evidence(ctx, &scope);
    let retired_at = snapshot["retiredAt"].as_f64();
    let mut incoming = empty_evidence();
    for limit in &limits {
        let manual = limit["manual"] == true;
        let foreign = limit["scope"]["identity"] != scope["identity"];
        let retired =
            retired_at.is_some_and(|at| limit["observedAt"].as_f64().is_none_or(|o| o <= at));
        if !manual && (foreign || retired) {
            continue;
        }
        let limit_scope = if limit["scope"].is_null() {
            &scope
        } else {
            &limit["scope"]
        };
        let fact = evidence_fact(
            limit_scope,
            if manual { "configuration" } else { "execution" },
            limit["observedAt"].as_f64(),
            limit["until"].as_f64(),
            "quota_failure",
            json!({"name": "limit", "usedPct": 100, "resetsAt": limit["until"],
                "lengthS": LIMIT_WINDOW_LENGTH_S, "paced": false}),
            None,
        );
        if let Some(list) = incoming["budget"].as_array_mut() {
            list.push(fact);
        }
    }
    let policy = pacer_js_json::stringify(&json!([account["weeklyUsd"], account["weeklyTokens"]]));
    // Measured windows are not stored with the evidence; they come straight from the usage ledger.
    if let Some(list) = incoming["budget"].as_array_mut() {
        list.extend(measured_budget_facts(
            ctx,
            &account,
            &strategy["hosts"],
            &scope,
            retired_at,
            &policy,
        ));
    }
    let mut evidence = reconcile_evidence(
        &snapshot["evidence"]["facts"],
        &incoming,
        ctx.now,
        Some(&policy),
    );
    if let Some(budget) = evidence["facts"]["budget"].as_array_mut() {
        budget.retain(|f| f["source"] != "metered" || f["budgetPolicy"] == policy.as_str());
    }
    let mut decision_scope = scope.clone();
    decision_scope["runner"] = runner["id"].clone();
    decision_scope["model"] = match &runner["model"] {
        Value::Null => json!("default"),
        model => model.clone(),
    };
    decision_scope["host"] = match &runner["host"] {
        Value::Null => json!("local"),
        host => host.clone(),
    };
    let decision = evaluate_eligibility(&json!({"now": ctx.now, "scope": decision_scope,
        "usage": account["usage"], "allowPaid": account["allowPaid"], "evidence": evidence,
        "restrictions": []}));
    decision["reasons"]
        .as_array()
        .is_some_and(|reasons| reasons.iter().any(|r| r["code"] == "budget_exhausted"))
        .then_some("exhausted")
}

fn invalid(message: impl Into<String>) -> CoreError {
    CoreError::new(Code::InvalidInput, message)
}

/// The strategy a parts request reads: the draft it carries, else the active strategy.
fn strategy_for(ctx: &Ctx, params: &Value) -> Result<Value, CoreError> {
    match params.get("draft") {
        Some(draft) => match preview_draft(&ctx.pacer_home, draft) {
            DraftPreview::Valid { strategy, .. } => Ok(strategy),
            DraftPreview::Invalid { problems, .. } => {
                Err(invalid("Invalid strategy draft").hint(problems.join("; ")))
            }
            DraftPreview::Unreadable => Err(invalid("Invalid strategy draft")),
        },
        None => load_strategy(&ctx.pacer_home).map_err(|error| invalid(error.to_string())),
    }
}

fn runners_of(params: &Value) -> Result<Vec<String>, CoreError> {
    params["runners"]
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(|r| r.as_str().map(str::to_owned))
                .collect()
        })
        .ok_or_else(|| invalid("runners: expected a list"))
}

/// The reply of the `dispatch.executor-guards` and `dispatch.enforcement-exclusions` reads,
/// in the shapes `preview_ops` checks.
pub fn native_parts(ctx: &Ctx, params: &Value) -> Result<Value, CoreError> {
    let strategy = strategy_for(ctx, params)?;
    let runners = runners_of(params)?;
    match params["kind"].as_str() {
        Some("dispatch.executor-guards") => {
            let guards: Vec<Value> = runners
                .iter()
                .map(|runner| json!({"runner": runner, "reason": executor_guard(ctx, &strategy, runner)}))
                .collect();
            Ok(json!({"guards": guards,
                "admissionHooks": ClassifierConfig::from_strategy(&strategy).configured}))
        }
        Some("dispatch.enforcement-exclusions") => {
            let repo = params["repo"]
                .as_str()
                .ok_or_else(|| invalid("repo: expected a string"))?;
            let how = if params["cached"] == true {
                Version::CachedOnly
            } else {
                Version::Probe
            };
            let store = ReadOnlyStore::open(&ctx.pacer_home, false)?;
            let stored = |key: &str| {
                if !store.has("enforcement_certificates") {
                    return None;
                }
                store
                    .query(
                        "SELECT fingerprint, expires FROM enforcement_certificates WHERE target=?",
                        [key],
                        |row| Ok((row.get::<_, String>(0)?, row.get::<_, f64>(1)?)),
                    )
                    .ok()
                    .and_then(|mut rows| rows.pop())
            };
            let rows: Vec<Value> = runners
                .iter()
                .map(|runner| {
                    let (reason, unverified) = enforcement::exclusion(
                        ctx,
                        &strategy,
                        runner,
                        Path::new(repo),
                        &stored,
                        how,
                    );
                    json!({"runner": runner, "reason": reason, "unverified": unverified})
                })
                .collect();
            Ok(Value::Array(rows))
        }
        other => Err(invalid(format!(
            "kind: unsupported parts request {other:?}"
        ))),
    }
}

/// The blocked and limit marks as one map of `key` to the reason a runner reads them for; used by
/// tests and diagnostics.
pub fn marks_summary(ctx: &Ctx) -> Map<String, Value> {
    let mut out = Map::new();
    for key in read_blocked(ctx).keys() {
        out.insert(key.clone(), json!("Blocked by you"));
    }
    for limit in active_limit_observations(ctx) {
        out.entry(limit.key).or_insert(json!("exhausted"));
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::collections::HashMap;

    const STRATEGY: &str = "planner: claude-code\naccounts: {claude: {kind: claude}, codex: {kind: codex}}\nrunners: {claude-code: {}, codex: {}}\n";

    fn ctx(dir: &Path) -> Ctx {
        let ctx = Ctx::with(dir.into(), dir.join(".pacer"), HashMap::new(), 1000.0);
        std::fs::create_dir_all(ctx.pacer_home.join("state")).unwrap();
        std::fs::write(ctx.pacer_home.join("strategy.yaml"), STRATEGY).unwrap();
        ctx
    }

    #[test]
    fn a_block_or_a_manual_limit_holds_a_runner_back() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(dir.path());
        let strategy = load_strategy(&ctx.pacer_home).unwrap();
        assert_eq!(executor_guard(&ctx, &strategy, "codex"), None);
        std::fs::write(
            ctx.pacer_home.join("blocked.json"),
            r#"{"codex":{"until":null,"reason":"Paused by user"},"claude-code":{"until":999,"reason":"old"}}"#,
        )
        .unwrap();
        assert_eq!(
            executor_guard(&ctx, &strategy, "codex"),
            Some("Blocked by you")
        );
        // An expired block does not hold.
        assert_eq!(executor_guard(&ctx, &strategy, "claude-code"), None);
        pacer_engine::exhausted::mark_exhausted(&ctx, "claude-code", 5000.0, true).unwrap();
        assert_eq!(
            executor_guard(&ctx, &strategy, "claude-code"),
            Some("exhausted")
        );
        // The mark is keyed by the account name too.
        pacer_engine::exhausted::mark_exhausted(&ctx, "claude", 6000.0, true).unwrap();
        assert!(marks_summary(&ctx).contains_key("claude"));
    }

    #[test]
    fn parts_answer_both_kinds_and_refuse_an_unknown_one() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(dir.path());
        let reply = native_parts(
            &ctx,
            &json!({"kind": "dispatch.executor-guards", "runners": ["codex"]}),
        )
        .unwrap();
        assert_eq!(
            reply["guards"][0],
            json!({"runner": "codex", "reason": null})
        );
        assert_eq!(reply["admissionHooks"], false);
        let rows = native_parts(
            &ctx,
            &json!({"kind": "dispatch.enforcement-exclusions",
            "repo": "/nowhere", "runners": ["codex"], "cached": true}),
        )
        .unwrap();
        assert_eq!(rows[0]["runner"], "codex");
        assert!(native_parts(&ctx, &json!({"kind": "other", "runners": []})).is_err());
    }
}
