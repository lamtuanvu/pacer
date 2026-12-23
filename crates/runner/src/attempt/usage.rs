//! Attempt usage (R43a, B6): the driver's usage events folded into one row of `attempt_usage`,
//! written in the transaction that records the attempt. One rule per driver (S1.19 F7):
//! Claude reports per result, so a replacing second `result` adds its tokens and the last cost
//! stands; Codex and ACP report running totals, so the last value of each key stands. `turns`
//! never enters the token totals. Coverage never degrades: the best the events reached.
use pacer_exec::driver::{AgentEvent, Coverage};
use rusqlite::{Connection, params};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Tokens {
    pub coverage: String,
    pub input: Option<u64>,
    pub cache_read: Option<u64>,
    pub cache_write: Option<u64>,
    pub output: Option<u64>,
    pub reasoning: Option<u64>,
    pub total: Option<u64>,
    pub turns: Option<u64>,
    pub extractor: String,
    pub cost: Option<f64>,
}

fn rank(c: Coverage) -> u8 {
    match c {
        Coverage::Measured => 2,
        Coverage::Partial => 1,
        Coverage::Unknown => 0,
    }
}

/// Fold the usage events of one attempt. `extractor` is the driver's id (`claude-sdk@1`, ...).
pub fn fold(driver: &str, extractor: &str, events: &[AgentEvent]) -> Tokens {
    let sums = driver == pacer_agents::claude::DRIVER_ID;
    let mut keys: BTreeMap<String, u64> = BTreeMap::new();
    let mut cost = None;
    let mut best = Coverage::Unknown;
    for event in events {
        let AgentEvent::Usage {
            tokens,
            cost: c,
            coverage,
        } = event
        else {
            continue;
        };
        if rank(*coverage) > rank(best) {
            best = *coverage;
        }
        for (k, v) in tokens {
            let slot = keys.entry(k.clone()).or_insert(0);
            *slot = if sums { slot.saturating_add(*v) } else { *v };
        }
        if c.is_some() {
            cost = *c;
        }
    }
    let get = |k: &str| keys.get(k).copied();
    let total = get("total").or_else(|| match (get("input"), get("output")) {
        (Some(i), Some(o)) => Some(i + o),
        _ => None,
    });
    Tokens {
        coverage: match best {
            Coverage::Measured => "measured",
            Coverage::Partial => "partial",
            Coverage::Unknown => "unknown",
        }
        .into(),
        input: get("input"),
        cache_read: get("cache_read"),
        cache_write: get("cache_write"),
        output: get("output"),
        reasoning: get("reasoning"),
        total,
        turns: get("turns"),
        extractor: extractor.into(),
        cost,
    }
}

/// The extractor id of a driver.
pub fn extractor_of(driver: &str) -> &'static str {
    match driver {
        pacer_agents::claude::DRIVER_ID => pacer_agents::claude::USAGE_EXTRACTOR,
        pacer_agents::codex::DRIVER_ID => pacer_agents::codex::USAGE_EXTRACTOR,
        // A terminal reports no usage.
        super::interactive::DRIVER => "none",
        _ => pacer_agents::acp::USAGE_EXTRACTOR,
    }
}

/// The JSON form on the attempt record (`AttemptTokens`).
pub fn tokens_json(t: &Tokens, now: f64) -> Value {
    let n = |v: Option<u64>| v.map_or(Value::Null, Value::from);
    serde_json::json!({"coverage": t.coverage, "input": n(t.input), "cacheRead": n(t.cache_read),
        "cacheWrite": n(t.cache_write), "output": n(t.output), "reasoning": n(t.reasoning),
        "total": n(t.total), "turns": n(t.turns), "source": "adapter", "selfReported": false,
        "extractor": t.extractor, "capturedAt": now})
}

fn level(coverage: &str) -> i32 {
    match coverage {
        "measured" => 2,
        "partial" => 1,
        _ => 0,
    }
}

/// `recordAttemptUsage`: idempotent upsert keyed `(task, attempt)`; a re-extraction replaces a
/// row only at the same or better coverage.
pub fn upsert(
    db: &Connection,
    task: &Value,
    attempt: usize,
    record: &Value,
    t: &Tokens,
    account: Option<&str>,
    now: f64,
) -> rusqlite::Result<()> {
    let id = task["id"].as_str().unwrap_or("");
    let root: String = db
        .query_row(
            "SELECT root_id FROM work_nodes WHERE task_id=?",
            [id],
            |r| r.get(0),
        )
        .unwrap_or_else(|_| id.to_owned());
    let n = |v: Option<u64>| v.map(|v| v as i64);
    let existing: Option<String> = db
        .query_row(
            "SELECT coverage FROM attempt_usage WHERE task_id=? AND attempt=?",
            params![id, attempt as i64],
            |r| r.get(0),
        )
        .ok();
    if existing.is_some_and(|c| level(&c) > level(&t.coverage)) {
        return Ok(());
    }
    db.execute(
        "INSERT INTO attempt_usage(task_id,attempt,root_id,executor,account,model,extractor,ended_at,kind,repo_key,outcome,ladder_rule,coverage,input,cache_read,cache_write,output,reasoning,total,turns,source,self_reported,captured_at,note)
         VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)
         ON CONFLICT(task_id,attempt) DO UPDATE SET root_id=excluded.root_id,executor=excluded.executor,account=COALESCE(excluded.account,attempt_usage.account),model=excluded.model,ended_at=excluded.ended_at,kind=excluded.kind,repo_key=excluded.repo_key,outcome=excluded.outcome,ladder_rule=excluded.ladder_rule,extractor=excluded.extractor,coverage=excluded.coverage,input=excluded.input,cache_read=excluded.cache_read,cache_write=excluded.cache_write,output=excluded.output,reasoning=excluded.reasoning,total=excluded.total,turns=excluded.turns,source=excluded.source,self_reported=excluded.self_reported,captured_at=excluded.captured_at,note=excluded.note",
        params![
            id,
            attempt as i64,
            root,
            record["executor"].as_str().unwrap_or(""),
            account,
            record["actualModel"].as_str().or(record["model"].as_str()),
            t.extractor,
            record["endedAt"].as_f64().unwrap_or(now),
            task["kind"].as_str(),
            task["repo"]["key"].as_str(),
            record["outcome"].as_str().or(task["state"].as_str()),
            record["routing"]["rule"].as_str(),
            t.coverage,
            n(t.input),
            n(t.cache_read),
            n(t.cache_write),
            n(t.output),
            n(t.reasoning),
            n(t.total),
            n(t.turns),
            "adapter",
            0,
            now,
            Option::<String>::None,
        ],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(pairs: &[(&str, u64)], cost: Option<f64>, c: Coverage) -> AgentEvent {
        AgentEvent::Usage {
            tokens: pairs.iter().map(|(k, v)| ((*k).into(), *v)).collect(),
            cost,
            coverage: c,
        }
    }

    #[test]
    fn claude_sums_tokens_and_keeps_the_last_cost() {
        let t = fold(
            "claude",
            "claude-sdk@1",
            &[
                usage(
                    &[("input", 5), ("output", 5), ("turns", 1)],
                    Some(1.0),
                    Coverage::Measured,
                ),
                usage(
                    &[("input", 2), ("output", 3), ("turns", 1)],
                    Some(1.5),
                    Coverage::Measured,
                ),
            ],
        );
        assert_eq!(
            (t.input, t.output, t.total, t.turns),
            (Some(7), Some(8), Some(15), Some(2))
        );
        assert_eq!(t.cost, Some(1.5));
        assert_eq!(t.coverage, "measured");
    }

    #[test]
    fn running_totals_take_the_last_value_and_coverage_never_degrades() {
        let t = fold(
            "acp",
            "acp@1",
            &[
                usage(&[("input", 9)], None, Coverage::Measured),
                usage(&[("input", 4)], None, Coverage::Partial),
            ],
        );
        assert_eq!(t.input, Some(4));
        assert_eq!(t.coverage, "measured");
    }
}
