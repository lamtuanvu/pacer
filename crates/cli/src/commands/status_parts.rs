//! Usage-broker status parts built natively from the loaded strategy.
//!
//! `pacer status` runs in-process (coreless) in the golden harness, where the
//! `routing.status` bridge needs a live core to round-trip. This module builds
//! the `accounts` + `providers` + `policy` + `calendarPace` rows the engine's
//! `usage_broker::routing_status` expects (`computeStatus`'s injection
//! contract), mirroring the live broker rows exactly.

use pacer_foundation::Ctx;
use serde_json::{Value, json};

/// Local availability evidence fact id (matching the TypeScript measurement
/// contract); the source-of-truth fingerprint for the `local` account.
const LOCAL_AVAILABILITY_FACT: &str = "f7c1949aae0391b887b0b86a";
const CLAUDE_ERROR: &str =
    "no Claude rate-limit data yet (the Claude Code status line writes it)";

/// The unavailable-mode eligibility row (claude): uncertain, missing both
/// availability and budget evidence. `evaluatedAt` is the compose moment.
fn uncertain_eligibility(now: f64) -> Value {
    json!({
        "state": "uncertain",
        "reasons": [
            {"code": "availability_unknown", "evidenceIds": []},
            {"code": "budget_missing", "evidenceIds": []}
        ],
        "evaluatedAt": now,
        "validUntil": null,
        "evidenceAgeS": null,
        "availability": "unknown",
        "budget": "unknown",
        "spendingRisk": "unknown",
    })
}

/// The ready, unmetered eligibility row (local).
fn eligible_eligibility(now: f64) -> Value {
    json!({
        "state": "eligible",
        "reasons": [],
        "evaluatedAt": now,
        "validUntil": null,
        "evidenceAgeS": null,
        "availability": "ready",
        "budget": "not_required",
        "spendingRisk": "unknown",
    })
}

fn empty_evidence() -> Value {
    json!({
        "facts": {"availability": [], "budget": [], "spending": []},
        "conflicts": [],
    })
}

/// `accountEvidenceScope(account, hosts).identity` for the strategy account.
fn identity(strategy: &Value, name: &str) -> String {
    let account = &strategy["accounts"][name];
    if account.is_null() {
        return String::new();
    }
    pacer_config::evidence::evidence_identity(account, &strategy["hosts"])
}

/// Build the broker `parts` for `routing_status`.
pub fn build(ctx: &Ctx, strategy: &Value) -> Result<Value, String> {
    let now = ctx.now;
    let claude_id = identity(strategy, "claude-code");
    let local_id = identity(strategy, "local");
    if strategy["accounts"]["claude-code"].is_null() || strategy["accounts"]["local"].is_null() {
        return Err("missing configured account for status".to_string());
    }

    Ok(json!({
        "accounts": [
            account_row("claude-code", &claude_id, now),
            account_row("local", &local_id, now),
        ],
        "providers": [
            claude_provider(&claude_id, now),
            local_provider(&local_id, now),
        ],
        "policy": {"mode": "open", "plugins": 0},
        "calendarPace": true,
    }))
}

fn account_row(name: &str, identity: &str, now: f64) -> Value {
    if name == "local" {
        return json!({
            "name": "local",
            "kind": "endpoint",
            "verdict": "UNMETERED",
            "eligibility": eligible_eligibility(now),
            "evidence": {
                "facts": {
                    "availability": [{
                        "id": LOCAL_AVAILABILITY_FACT,
                        "scope": {"account": "local", "identity": identity},
                        "source": "configuration",
                        "observedAt": now,
                        "validUntil": null,
                        "reason": "measurement_contract",
                        "value": "ready"
                    }],
                    "budget": [],
                    "spending": []
                },
                "conflicts": []
            },
            "usedPct": null,
            "pacePct": null,
            "resetsAt": null,
            "window": null,
            "stale": false,
            "runners": ["opencode#local"],
            "source": "unmetered",
            "capturedAt": null,
            "spendUsd": null,
            "usageState": usage_state("local", "unmetered", "unknown", now, true, None)
        });
    }
    json!({
        "name": name,
        "kind": "claude",
        "verdict": "UNKNOWN",
        "eligibility": uncertain_eligibility(now),
        "evidence": empty_evidence(),
        "usedPct": null,
        "pacePct": null,
        "resetsAt": null,
        "window": null,
        "stale": true,
        "runners": ["claude-code"],
        "source": null,
        "capturedAt": null,
        "spendUsd": null,
        "usageState": usage_state("claude-code", "unknown", "historical", now, false, None)
    })
}

fn claude_provider(identity: &str, now: f64) -> Value {
    json!({
        "id": "claude-code",
        "account": "claude-code",
        "usage": "quota",
        "windows": [],
        "binding": null,
        "verdict": "UNKNOWN",
        "installed": true,
        "stale": true,
        "error": CLAUDE_ERROR,
        "evidenceScope": {"account": "claude-code", "identity": identity},
        "evidenceRevision": 0,
        "eligibility": uncertain_eligibility(now),
        "usageState": usage_state("claude-code", "unknown", "historical", now, false, Some("claude-code"))
    })
}

fn local_provider(identity: &str, now: f64) -> Value {
    json!({
        "id": "opencode#local",
        "account": "local",
        "usage": "unmetered",
        "windows": [],
        "binding": null,
        "verdict": "UNMETERED",
        "installed": true,
        "stale": false,
        "evidenceScope": {"account": "local", "identity": identity},
        "evidenceRevision": 1,
        "eligibility": eligible_eligibility(now),
        "usageState": usage_state("local", "unmetered", "unknown", now, true, Some("opencode#local"))
    })
}

/// The `usageState` row. Unmetered rows carry no budget error and close with
/// `error: null`; claude carries the missing-rate-limit message at `now`.
/// Account rows scope by account only; provider rows add the runner id.
fn usage_state(
    account: &str,
    source: &str,
    freshness: &str,
    now: f64,
    unmetered: bool,
    runner: Option<&str>,
) -> Value {
    let mut scope = json!({"account": account});
    if let Some(runner) = runner {
        scope["runner"] = json!(runner);
    }
    let mut state = json!({
        "scope": scope,
        "source": source,
        "figure": null,
        "windows": [],
        "limit": null,
        "blockedRunners": [],
        "observedAt": null,
        "freshness": freshness,
        "verdict": if unmetered { "UNMETERED" } else { "UNKNOWN" },
        "eligibility": if unmetered {
            eligible_eligibility(now)
        } else {
            uncertain_eligibility(now)
        },
        "spend": null,
    });
    state["error"] = if unmetered {
        Value::Null
    } else {
        json!({"message": CLAUDE_ERROR, "at": now})
    };
    state
}