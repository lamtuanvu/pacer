//! Typed ranking and `route` (R16 to R18, FIX3, FIX5; `src/engine/rank.ts`,
//! `src/core/routing.ts`).
//!
//! The ordering itself is `pacer_engine::rank_executors`: exclusion precedence (planner,
//! disabled, not configured, unavailable, "Blocked by you", "Not working", not installed,
//! signed out, budget ineligible), `priority`/`even`/`burn-before-reset`/`cheapest-first`, the
//! `spread` and `fill` account bands, uncertain candidates sinking, a project selection
//! fixing the order, and the planner tier fallback. This module owns the typed request and
//! reply, the exclusions this build adds (host and driver support, project policy) and the
//! `least-loaded` reordering.
use crate::{
    capacity::{SlotUse, slot_limit},
    project::Selection,
    support::{HostRunner, mark_unsupported},
};
use pacer_engine::{balance::balance_by_load, rank_executors};
use serde_json::{Map, Value, json};

/// `tierRank`: the order of the named tiers.
fn tier_rank(tier: &str) -> Option<i8> {
    match tier {
        "unknown" => Some(-1),
        "small" => Some(0),
        "medium" => Some(1),
        "frontier" => Some(2),
        _ => None,
    }
}

/// `targetTier(difficulty, targets, minTier)`, as `pacer_dispatch::target_tier` computes it
/// (that crate shares this one's layer, so the dependency cannot point either way).
fn target_tier<'a>(
    difficulty: &str,
    targets: &'a Value,
    min_tier: Option<&'a str>,
) -> Option<&'a str> {
    let target = targets.get(difficulty).and_then(Value::as_str);
    match (
        min_tier,
        min_tier.and_then(tier_rank),
        target.and_then(tier_rank),
    ) {
        (Some(min), Some(a), Some(b)) if a > b => Some(min),
        _ => target,
    }
}

/// `fallbackTier(difficulty, targets, minTier)`: the planner tier fallback guards only complex
/// work or an explicit `minTier`.
pub fn fallback_tier<'a>(
    difficulty: Option<&str>,
    targets: &'a Value,
    min_tier: Option<&'a str>,
) -> Option<&'a str> {
    if difficulty == Some("complex") || min_tier.is_some() {
        target_tier(difficulty.unwrap_or("standard"), targets, min_tier)
    } else {
        None
    }
}

/// One ranking request.
pub struct RankRequest<'a> {
    pub strategy: &'a Value,
    /// Provider status rows by id.
    pub statuses: &'a Map<String, Value>,
    pub kind: Option<&'a str>,
    pub selection: Option<&'a Selection>,
    pub include_planner: bool,
    pub target_tier: Option<&'a str>,
}

/// A ranking: the engine's three lists and the reason nothing ranked.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Ranking {
    pub ranked: Vec<Value>,
    pub uncertain: Vec<Value>,
    pub excluded: Vec<Value>,
    pub reason: Option<String>,
}

impl Ranking {
    pub fn ranked_ids(&self) -> Vec<String> {
        self.ranked
            .iter()
            .filter_map(|e| e["id"].as_str().map(str::to_owned))
            .collect()
    }
}

/// `rankExecutors(kind, strategy, statuses, selection, {includePlanner, targetTier})`.
pub fn rank(request: &RankRequest<'_>) -> Ranking {
    let mut input = json!({
        "strategy": request.strategy,
        "statuses": request.statuses,
        "selection": request.selection.map_or(Value::Null, |s| {
            json!({"executors": s.executors, "order": "configured"})
        }),
        "kind": request.kind.map_or(Value::Null, |k| json!(k)),
        "includePlanner": request.include_planner,
    });
    if let Some(tier) = request.target_tier {
        input["targetTier"] = json!(tier);
    }
    let out = rank_executors(&input);
    let list = |key: &str| out[key].as_array().cloned().unwrap_or_default();
    Ranking {
        ranked: list("ranked"),
        uncertain: list("uncertain"),
        excluded: list("excluded"),
        reason: out["reason"].as_str().map(str::to_owned),
    }
}

/// FIX3: every configured runner a project selection leaves out is listed as excluded, reason
/// `project policy (<key>)`, after the ranking's own exclusions. A runner the ranking already
/// excluded keeps its own entry and reason.
pub fn exclude_by_policy(
    strategy: &Value,
    statuses: &Map<String, Value>,
    selection: &Selection,
    excluded: &mut Vec<Value>,
) {
    let reason = selection.exclusion_reason();
    for id in strategy["runners"]
        .as_object()
        .into_iter()
        .flat_map(|r| r.keys())
    {
        if selection.executors.iter().any(|e| e == id)
            || excluded.iter().any(|e| e["id"] == id.as_str())
        {
            continue;
        }
        let runner = &strategy["runners"][id];
        let mut eligibility = statuses
            .get(id)
            .map_or(Value::Null, |s| s["eligibility"].clone());
        if eligibility.is_null() {
            eligibility = json!({"state": "uncertain",
                "reasons": [{"code": "evidence_missing", "evidenceIds": []}], "evaluatedAt": 0,
                "validUntil": null, "evidenceAgeS": null, "availability": "unknown",
                "budget": "unknown", "spendingRisk": "unknown"});
        }
        eligibility["state"] = json!("ineligible");
        if let Some(reasons) = eligibility["reasons"].as_array_mut() {
            reasons.retain(|r| r["code"] != "unavailable");
            reasons.push(json!({"code": "unavailable", "evidenceIds": []}));
        }
        let mut entry = json!({"id": id});
        if !runner["account"].is_null() {
            entry["account"] = runner["account"].clone();
        }
        entry["reason"] = json!(reason);
        entry["eligibility"] = eligibility;
        excluded.push(entry);
    }
}

/// What `route` is asked.
pub struct RouteRequest<'a> {
    pub strategy: &'a Value,
    /// Provider rows from the status; host and driver exclusions are set on a copy.
    pub providers: &'a [Value],
    pub kind: Option<&'a str>,
    pub selection: Option<&'a Selection>,
    pub difficulty: Option<&'a str>,
    /// Slot use for `pacing.balance: least-loaded`.
    pub slots: &'a SlotUse,
    pub hosts: &'a dyn HostRunner,
}

/// The `routing.route` reply, in TypeScript key order: `policy`, `kind`, `ranked`,
/// `uncertain`, `excluded`, `reason`.
pub fn route(request: &RouteRequest<'_>) -> Value {
    let strategy = request.strategy;
    let mut providers = request.providers.to_vec();
    mark_unsupported(strategy, &mut providers, request.hosts);
    let statuses: Map<String, Value> = providers
        .iter()
        .filter_map(|p| Some((p["id"].as_str()?.to_owned(), p.clone())))
        .collect();
    let default_dispatch = pacer_config::strategy::default_dispatch_config();
    let dispatch = match &strategy["dispatch"] {
        Value::Null => &default_dispatch,
        config => config,
    };
    let tier = fallback_tier(request.difficulty, &dispatch["tierTargets"], None);
    let mut ranking = rank(&RankRequest {
        strategy,
        statuses: &statuses,
        kind: request.kind,
        selection: request.selection,
        include_planner: false,
        target_tier: tier,
    });
    if let Some(selection) = request.selection {
        exclude_by_policy(strategy, &statuses, selection, &mut ranking.excluded);
    }
    let ranked = if strategy["pacing"]["balance"] == "least-loaded" {
        balance_by_load(
            &ranking.ranked,
            strategy,
            &request.slots.to_json(),
            &Value::Object(statuses),
            |id| slot_limit(strategy, id).executor,
        )
    } else {
        ranking.ranked
    };
    let mut out = json!({});
    if let Some(selection) = request.selection {
        out["policy"] = selection.policy();
    }
    out["kind"] = request.kind.map_or(Value::Null, |k| json!(k));
    out["ranked"] = json!(ranked);
    out["uncertain"] = json!(ranking.uncertain);
    out["excluded"] = json!(ranking.excluded);
    if let Some(reason) = ranking.reason {
        out["reason"] = json!(reason);
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use crate::support::LocalHost;

    fn strategy() -> Value {
        json!({
            "name": "default",
            "planner": {"agent": "claude-code", "account": "claude"},
            "accounts": {"claude": {"name": "claude", "kind": "claude"},
                "codex": {"name": "codex", "kind": "codex"},
                "cur": {"name": "cur", "kind": "cursor"}},
            "runners": {
                "claude-code": {"id": "claude-code", "agent": "claude-code", "account": "claude", "enabled": true},
                "codex": {"id": "codex", "agent": "codex", "account": "codex", "enabled": true},
                "codex@box": {"id": "codex@box", "agent": "codex", "account": "codex", "host": "box", "enabled": true},
                "cursor": {"id": "cursor", "agent": "cursor", "account": "cur", "enabled": true}},
            "runnerAliases": {},
            "routing": [{"kinds": null, "executors": ["codex", "cursor", "codex@box", "claude-code"]}],
            "pacing": {"policy": "priority", "order": ["codex", "cursor", "codex@box", "claude-code"],
                "accounts": "spread", "fillThreshold": 80},
            "dispatch": {"tierTargets": {"simple": "small", "standard": "medium", "complex": "frontier"}},
        })
    }

    fn provider(id: &str, account: &str) -> Value {
        json!({"id": id, "account": account, "usage": "quota", "windows": [], "binding": null,
            "verdict": "AHEAD", "installed": true, "stale": false,
            "eligibility": {"state": "eligible", "reasons": [], "evaluatedAt": 1, "validUntil": null,
                "evidenceAgeS": null, "availability": "ready", "budget": "permitted", "spendingRisk": "unknown"}})
    }

    fn providers() -> Vec<Value> {
        vec![
            provider("claude-code", "claude"),
            provider("codex", "codex"),
            provider("codex@box", "codex"),
            provider("cursor", "cur"),
        ]
    }

    fn run(selection: Option<&Selection>, difficulty: Option<&str>) -> Value {
        let s = strategy();
        route(&RouteRequest {
            strategy: &s,
            providers: &providers(),
            kind: None,
            selection,
            difficulty,
            slots: &SlotUse::default(),
            hosts: &LocalHost,
        })
    }

    fn excluded(out: &Value) -> Vec<(String, String)> {
        out["excluded"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|e| {
                (
                    e["id"].as_str().unwrap_or("").to_owned(),
                    e["reason"].as_str().unwrap_or("").to_owned(),
                )
            })
            .collect()
    }

    #[test]
    fn host_and_unverified_cursor_runners_are_excluded_in_the_ranking() {
        let out = run(None, None);
        let why = excluded(&out);
        assert!(
            why.contains(&("codex@box".into(), "remote hosts not available".into())),
            "{why:?}"
        );
        assert!(
            why.contains(&(
                "cursor".into(),
                "cursor ACP not verified in this build".into()
            )),
            "{why:?}"
        );
        let ids: Vec<&str> = out["ranked"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|e| e["id"].as_str())
            .collect();
        assert_eq!(ids, vec!["codex"]);
        assert_eq!(out["kind"], Value::Null);
        assert!(out["uncertain"].is_array());
    }

    #[test]
    fn a_project_selection_fixes_the_order_and_lists_the_rest_as_policy_exclusions() {
        let s = strategy();
        let projects = json!({"projects": {"k": {"rev": 2, "executors": ["codex#codex@local"]}}});
        let selection = crate::project::project_selection(&s, "k", &projects).expect("strict");
        let out = run(Some(&selection), None);
        assert_eq!(out["policy"]["repoKey"], "k");
        assert_eq!(out["ranked"][0]["id"], "codex");
        let why = excluded(&out);
        assert!(
            why.contains(&("claude-code".into(), "project policy (k)".into())),
            "{why:?}"
        );
        assert!(
            why.contains(&("cursor".into(), "project policy (k)".into())),
            "{why:?}"
        );
        let keys: Vec<&str> = out
            .as_object()
            .expect("object")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            vec!["policy", "kind", "ranked", "uncertain", "excluded"]
        );
    }

    #[test]
    fn complex_work_with_only_the_planner_reaching_the_tier_falls_back_to_the_planner() {
        let mut s = strategy();
        s["runners"]["codex"]["models"] = json!([{"id": "m", "tier": "small"}]);
        s["runners"]["claude-code"]["models"] = json!([{"id": "o", "tier": "frontier"}]);
        let out = route(&RouteRequest {
            strategy: &s,
            providers: &providers(),
            kind: None,
            selection: None,
            difficulty: Some("complex"),
            slots: &SlotUse::default(),
            hosts: &LocalHost,
        });
        assert_eq!(out["ranked"][0]["id"], "claude-code", "{out}");
        assert_eq!(out["ranked"][0]["tierFallback"]["targetTier"], "frontier");
        let simple = run(None, Some("simple"));
        assert!(simple["ranked"][0].get("tierFallback").is_none());
    }

    #[test]
    fn the_fallback_tier_guards_only_complex_work_or_a_minimum() {
        let targets = json!({"simple": "small", "standard": "medium", "complex": "frontier"});
        assert_eq!(
            fallback_tier(Some("complex"), &targets, None),
            Some("frontier")
        );
        assert_eq!(fallback_tier(Some("simple"), &targets, None), None);
        assert_eq!(
            fallback_tier(None, &targets, Some("frontier")),
            Some("frontier")
        );
        assert_eq!(fallback_tier(None, &targets, None), None);
    }
}
