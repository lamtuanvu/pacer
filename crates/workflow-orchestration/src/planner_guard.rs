//! Planner pacing needs executorGuard's reset detail as well as its refusal.
//! Same evidence reconciliation as the dispatch guard; no provider I/O or routing.

use pacer_engine::evaluate_eligibility;
use pacer_foundation::Ctx;
use pacer_lifecycle::resolve_runner;
use pacer_status::{
    evidence::{
        account_scope, empty_evidence, evidence_fact, measured_budget_facts, read_evidence,
        reconcile_evidence,
    },
    marks::{active_limit_observations, read_blocked},
};
use serde_json::{Value, json};
const LIMIT_WINDOW_LENGTH_S: f64 = 21600.0;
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
pub fn check(ctx: &Ctx, strategy: &Value, id: &str) -> Option<crate::planner_hold::Hold> {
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
    if let Some((_, mark)) = read_blocked(ctx).into_iter().find(|(key, _)| matches(key)) {
        return Some(crate::planner_hold::Hold {
            until: mark["until"].as_f64().unwrap_or(ctx.now + 3600.0),
            blocked: true,
        });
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
            .find(|limit| limit["manual"] == true)
            .map(|limit| crate::planner_hold::Hold {
                until: limit["until"].as_f64().unwrap_or(ctx.now + 3600.0),
                blocked: false,
            });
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
        "usage": account["usage"], "allowPaid": account["allowPaid"], "evidence": &evidence,
        "restrictions": []}));
    if !decision["reasons"]
        .as_array()
        .is_some_and(|rs| rs.iter().any(|r| r["code"] == "budget_exhausted"))
    {
        return None;
    }
    let cap = ctx.now + 7.0 * 24.0 * 3600.0;
    let until = evidence["facts"]["budget"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|f| {
            f["value"]["usedPct"]
                .as_f64()
                .is_some_and(|n| n >= pacer_status::freshness::EXHAUSTED_PCT)
        })
        .filter_map(|f| f["value"]["resetsAt"].as_f64())
        .filter(|at| *at > ctx.now)
        .map(|at| at.min(cap))
        .max_by(f64::total_cmp)
        .or_else(|| decision["validUntil"].as_f64())
        .unwrap_or(ctx.now + 3600.0);
    Some(crate::planner_hold::Hold {
        until,
        blocked: false,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    #[test]
    fn account_guard_and_person_block_keep_their_actual_reset() {
        let tmp = tempfile::tempdir().unwrap();
        let ctx = Ctx::with(
            tmp.path().into(),
            tmp.path().join("pacer"),
            Default::default(),
            100.0,
        );
        std::fs::create_dir_all(&ctx.pacer_home).unwrap();
        let strategy = json!({"runners":{"codex#alt":{"id":"codex#alt","agent":"codex","account":"alt","host":null}},"accounts":{"alt":{"name":"alt","kind":"codex","usage":"reactive"}},"hosts":{}});
        pacer_engine::exhausted::mark_exhausted(&ctx, "alt", 500.0, true).unwrap();
        let hold = check(&ctx, &strategy, "codex#alt").unwrap();
        assert_eq!(hold.until, 500.0);
        assert!(!hold.blocked);
        std::fs::write(
            ctx.pacer_home.join("blocked.json"),
            r#"{"alt":{"reason":"person","until":900}}"#,
        )
        .unwrap();
        let hold = check(&ctx, &strategy, "codex#alt").unwrap();
        assert_eq!(hold.until, 900.0);
        assert!(hold.blocked);
    }
}
