//! `runDecision(request, ladderEngine)` (`src/dispatch/engines.ts`): the request as
//! `decisionRequestSchema` returns it, its size and duplicate-id checks, the ladder
//! proposal as `proposalSchema` accepts it, and both hashes.
//!
//! The task, observations and config already come in schema key order (the caller
//! builds the task, observations passed [`crate::parse_observation`], the config
//! is the loaded `dispatch` section); candidates are reordered here.
#![allow(clippy::result_large_err)]
use pacer_foundation::api::{Code, CoreError};
use pacer_js_json::stringify;
use serde_json::{Value, json};

use crate::hash::decision_hash;
use crate::js::Object;
use crate::ladder::evaluate_ladder;

const LIMIT: usize = 256 * 1024;

/// `candidateSchema`'s keys in order.
const CANDIDATE: [&str; 17] = [
    "runner",
    "account",
    "executor",
    "binding",
    "actualModel",
    "tier",
    "strengths",
    "tools",
    "context",
    "provenance",
    "id",
    "poolIds",
    "headroom",
    "burn",
    "cost",
    "capacityKnown",
    "learnedFit",
];

/// A zod 4 string length counts code points (checked against the pinned zod by
/// `oracle/engine_outcomes.json`).
fn chars(value: &Value, min: usize, max: usize) -> bool {
    value
        .as_str()
        .is_some_and(|s| (min..=max).contains(&s.chars().count()))
}

fn name(value: &Value) -> bool {
    chars(value, 1, 256)
}

fn list(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn candidate(c: &Value) -> Option<Value> {
    let c = c.as_object()?;
    let names = ["runner", "account", "executor"]
        .iter()
        .all(|k| name(&c[*k]))
        && list(&c["strengths"]).iter().all(name)
        && list(&c["poolIds"]).iter().all(name)
        && chars(&c["id"], 1, 1024);
    let out: Object = CANDIDATE
        .iter()
        .filter_map(|k| Some(((*k).to_owned(), c.get(*k)?.clone())))
        .collect();
    (names && out.len() == c.len()).then_some(Value::Object(out))
}

/// `decisionRequestSchema.safeParse(request).data`, or `None` where it fails.
fn parse(mut request: Value) -> Option<Value> {
    let candidates = list(&request["candidates"]);
    if candidates.len() > 512 || list(&request["observations"]).len() > 2048 {
        return None;
    }
    let candidates = candidates
        .iter()
        .map(candidate)
        .collect::<Option<Vec<_>>>()?;
    request["candidates"] = Value::Array(candidates);
    Some(request)
}

/// The keys of `value` are exactly `required` plus any of `optional` (a zod `.strict()` object).
fn strict(value: &Value, required: &[&str], optional: &[&str]) -> bool {
    value.as_object().is_some_and(|o| {
        required.iter().all(|k| o.contains_key(*k))
            && o.keys()
                .all(|k| required.contains(&k.as_str()) || optional.contains(&k.as_str()))
    })
}

/// `proposalSchema.safeParse(output).success`: the strict schema every engine's output meets.
fn valid_proposal(p: &Value) -> bool {
    let skipped = list(&p["skipped"]);
    let tier = p.get("tier").is_none_or(|t| {
        strict(t, &["targetTier", "selectedTier", "reason"], &[])
            && ["small", "medium", "frontier"].contains(&t["targetTier"].as_str().unwrap_or(""))
            && ["small", "medium", "frontier", "unknown"]
                .contains(&t["selectedTier"].as_str().unwrap_or(""))
            && [
                "target-match",
                "upward-fallback",
                "unknown-tier-fallback",
                "explicit-override",
            ]
            .contains(&t["reason"].as_str().unwrap_or(""))
    });
    let common = p["skipped"].is_array() && skipped.len() <= 64 && skipped.iter().all(name) && tier;
    match p["state"].as_str() {
        Some("ranked") => {
            let choices = list(&p["choices"]);
            common
                && strict(p, &["state", "choices", "step", "skipped"], &["tier"])
                && name(&p["step"])
                && (1..=512).contains(&choices.len())
                && choices.iter().all(|c| {
                    strict(c, &["id", "factors", "reason"], &[])
                        && chars(&c["id"], 1, 1024)
                        && c["factors"].is_array()
                        && list(&c["factors"]).len() <= 16
                        && list(&c["factors"]).iter().all(Value::is_number)
                        && chars(&c["reason"], 0, 1000)
                })
        }
        Some("abstain" | "no-match") => {
            common
                && strict(p, &["state", "reason", "skipped"], &["tier"])
                && chars(&p["reason"], 0, 1000)
        }
        _ => false,
    }
}

/// What an engine did with a request.
pub enum Outcome {
    /// It answered; the answer is checked like `proposalSchema`.
    Output(Value),
    /// The decision's own timer fired (or its budget was already spent).
    Timeout,
    /// It threw, was unreachable or answered nothing usable.
    Failed,
}

/// A request that passed the checks `runDecision` makes before it asks an engine.
pub struct Pending {
    request: Value,
    ids: Vec<Value>,
}

/// The first half of `runDecision`: size, schema and duplicate-id checks.
pub fn begin(request: Value) -> Result<Pending, CoreError> {
    if stringify(&request).len() > LIMIT {
        return Err(CoreError::new(
            Code::TooLarge,
            "Decision input exceeds 256 KiB",
        ));
    }
    let invalid = || CoreError::new(Code::InvalidInput, "Invalid decision request");
    let request = parse(request).ok_or_else(invalid)?;
    let ids: Vec<Value> = list(&request["candidates"])
        .iter()
        .map(|c| c["id"].clone())
        .collect();
    if ids.iter().enumerate().any(|(i, id)| ids[..i].contains(id)) {
        return Err(CoreError::new(
            Code::InvalidInput,
            "Duplicate candidate IDs",
        ));
    }
    Ok(Pending { request, ids })
}

impl Pending {
    pub fn request(&self) -> &Value {
        &self.request
    }

    /// `min(config.timeoutMs, (deadline - now) * 1000)`: how long the engine may take, in ms.
    pub fn budget_ms(&self, now: f64) -> f64 {
        let deadline = self.request["deadline"].as_f64().unwrap_or(f64::NAN);
        let timeout_ms = self.request["config"]["timeoutMs"]
            .as_f64()
            .unwrap_or(f64::NAN);
        timeout_ms.min((deadline - now) * 1000.0)
    }

    /// The second half of `runDecision`: the envelope for what `engine` (`id`, `version`) did.
    pub fn finish(self, engine: (&str, &str), outcome: Outcome, now: impl Fn() -> f64) -> Value {
        let deadline = self.request["deadline"].as_f64().unwrap_or(f64::NAN);
        let late = || now() >= deadline;
        let (validation, output) = match outcome {
            Outcome::Timeout => ("timeout", None),
            Outcome::Failed => ("invalid", None),
            Outcome::Output(_) if late() => ("timeout", None),
            Outcome::Output(output) => ("invalid", Some(output)),
        };
        let accepted = output.filter(|output| {
            let choices: Vec<&Value> = list(&output["choices"]).iter().map(|c| &c["id"]).collect();
            let unique = !choices
                .iter()
                .enumerate()
                .any(|(i, id)| choices[..i].contains(id));
            let known = choices.iter().all(|id| self.ids.contains(id));
            stringify(output).len() <= LIMIT
                && valid_proposal(output)
                && (output["state"] != "ranked" || unique && known)
        });
        let mut result = json!({
            "schemaVersion": 1,
            "engine": {"id": engine.0, "version": engine.1},
            "request": null,
            "inputHash": decision_hash(&self.request),
            "proposal": null,
            "outputHash": null,
            "validation": validation,
            "recommendedAction": self.request["config"]["onNoMatch"].clone(),
        });
        result["excluded"] = json!([]);
        result["uncertainty"] = json!([]);
        if let Some(output) = accepted {
            result["outputHash"] = json!(decision_hash(&output));
            if output["state"] == "ranked" {
                result["recommendedAction"] = json!("select");
            }
            result["proposal"] = output;
            result["validation"] = json!("valid");
        }
        result["request"] = self.request;
        result
    }
}

/// `runDecision(request, ladderEngine, now)`: `now` reads the clock as the
/// decision runs (`ctx.now` plus the time since it started).
pub fn run_ladder(request: Value, now: impl Fn() -> f64) -> Result<Value, CoreError> {
    let pending = begin(request)?;
    let outcome = if pending.budget_ms(now()) > 0.0 {
        let config = pending.request["config"].clone();
        Outcome::Output(evaluate_ladder(&pending.request, &config))
    } else {
        Outcome::Timeout
    };
    Ok(pending.finish(("ladder", "1"), outcome, now))
}
