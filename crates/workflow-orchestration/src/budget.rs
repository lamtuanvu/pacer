//! Root-run planning and message budgets, matching `src/workflow/budget.ts`.
use crate::model::RunRow;
use crate::ports::Store;

use pacer_foundation::api::CoreError;
use pacer_workflow::defs::internal;
use rusqlite::{Connection, params};
use serde_json::{Value, json};

pub fn parse<S: Store>(raw: Option<&str>, planning: f64, messages: f64) -> Value {
    let mut v = raw
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    for (wire, legacy) in [
        ("orchestrator_turns", "orchestratorTurns"),
        ("message_turns", "messageTurns"),
        ("attention_at", "attentionAt"),
        ("attention_at_by_kind", "attentionAtByKind"),
        ("blocked_by", "blockedBy"),
        ("unresolved_wakes", "unresolvedWakes"),
    ] {
        if v.get(wire).is_none()
            && let Some(value) = v.get(legacy).cloned()
        {
            v[wire] = value;
        }
        if let Some(obj) = v.as_object_mut() {
            obj.remove(legacy);
        }
    }
    for (key, default) in [
        ("orchestrator_turns", planning),
        ("message_turns", messages),
    ] {
        if !v[key].is_number() {
            v[key] = S::num(default);
        }
    }
    v
}
pub fn limits<S: Store>(run: &RunRow) -> Value {
    let b = parse::<S>(run.budget.as_deref(), 60.0, 20.0);
    json!({"orchestrator_turns":b["orchestrator_turns"],"message_turns":b["message_turns"]})
}
pub fn spent<S: Store>(run: &RunRow) -> Value {
    parse::<S>(run.spent.as_deref(), 0.0, 0.0)
}
fn n(v: &Value, key: &str) -> f64 {
    v[key].as_f64().unwrap_or(0.0)
}
fn stamp(v: &mut Value, kind: &str, now: f64) {
    if !v["attention_at"].as_f64().is_some_and(|at| at > 0.0) {
        v["attention_at"] = json!(now);
    }
    if !v["attention_at_by_kind"].is_object() {
        v["attention_at_by_kind"] = json!({});
    }
    if !v["attention_at_by_kind"][kind]
        .as_f64()
        .is_some_and(|at| at > 0.0)
    {
        v["attention_at_by_kind"][kind] = json!(now);
    }
}
fn clear(v: &mut Value, kinds: &[&str]) {
    if let Some(map) = v["attention_at_by_kind"].as_object_mut() {
        for kind in kinds {
            map.remove(*kind);
        }
        if map.is_empty()
            && let Some(m) = v.as_object_mut()
        {
            m.remove("attention_at_by_kind");
            m.remove("attention_at");
        }
    } else {
        if let Some(m) = v.as_object_mut() {
            m.remove("attention_at");
        }
    }
}
pub fn allows_turn<S: Store>(conn: &Connection, run: &RunRow) -> Result<bool, CoreError> {
    let root = S::require_run(conn, &S::root_run_id(conn, &run.id)?)?;
    Ok(n(&spent::<S>(&root), "orchestrator_turns") < n(&limits::<S>(&root), "orchestrator_turns"))
}

/// Called inside the turn transaction. The final allowed turn remains live; the
/// budget block is reasserted when it finishes successfully, as in TS startTurn.
pub fn count<S: Store>(
    conn: &Connection,
    run: &str,
    delta: i64,
    now: f64,
) -> Result<(), CoreError> {
    let root = S::root_run_id(conn, run)?;
    let row = S::require_run(conn, &root)?;
    let b = limits::<S>(&row);
    let mut s = spent::<S>(&row);
    s["orchestrator_turns"] = S::num((n(&s, "orchestrator_turns") + delta as f64).max(0.0));
    let used = n(&s, "orchestrator_turns");
    let limit = n(&b, "orchestrator_turns");
    if delta > 0 {
        if s["blocked_by"] == "budget"
            && let Some(obj) = s.as_object_mut()
        {
            obj.remove("blocked_by");
        }
        if used >= limit {
            stamp(&mut s, "budget_spent", now);
        } else if limit > 0.0 && used / limit >= 0.8 {
            stamp(&mut s, "budget_warn", now);
        }
    } else if used < limit
        && (s["blocked_by"] == "budget" || row.reason.as_deref() == Some("turn budget spent"))
    {
        if let Some(m) = s.as_object_mut() {
            m.remove("blocked_by");
        }
        clear(&mut s, &["budget_spent", "budget_warn"]);
        conn.execute(
            "UPDATE workflow_runs SET orchestrator_state='idle',reason=NULL WHERE id=?",
            [&root],
        )
        .map_err(internal)?;
    }
    conn.execute(
        "UPDATE workflow_runs SET spent=?,rev=rev+1,meaningful_at=COALESCE(meaningful_at,updated_at),updated_at=? WHERE id=?",
        params![s.to_string(), now, root],
    )
    .map_err(internal)?;
    Ok(())
}

pub fn block_after_done<S: Store>(conn: &Connection, run: &str, now: f64) -> Result<(), CoreError> {
    let row = S::require_run(conn, run)?;
    let b = limits::<S>(&row);
    let mut s = spent::<S>(&row);
    if !row.is_terminal()
        && n(&b, "orchestrator_turns") > 0.0
        && n(&s, "orchestrator_turns") >= n(&b, "orchestrator_turns")
    {
        s["blocked_by"] = json!("budget");
        stamp(&mut s, "budget_spent", now);
        conn.execute("UPDATE workflow_runs SET orchestrator_state='blocked',reason='turn budget spent',next_wake_at=NULL,spent=?,rev=rev+1,meaningful_at=COALESCE(meaningful_at,updated_at),updated_at=? WHERE id=?", params![s.to_string(),now,run]).map_err(internal)?;
    }
    Ok(())
}

pub fn set<S: Store>(
    conn: &mut Connection,
    run: &str,
    rev: i64,
    planning: Option<i64>,
    messages: Option<i64>,
    now: f64,
) -> Result<RunRow, CoreError> {
    S::immediate(conn, |tx| {
        let row = S::require_run(tx, run)?;
        if row.rev != rev {
            return Err(S::conflict_rev(run, rev));
        }
        let mut b = limits::<S>(&row);
        if let Some(v) = planning {
            b["orchestrator_turns"] = json!(v);
        }
        if let Some(v) = messages {
            b["message_turns"] = json!(v);
        }
        let mut s = spent::<S>(&row);
        let room = n(&s, "orchestrator_turns") < n(&b, "orchestrator_turns");
        let budget_block =
            s["blocked_by"] == "budget" || row.reason.as_deref() == Some("turn budget spent");
        if room {
            if s["blocked_by"] == "budget"
                && let Some(m) = s.as_object_mut()
            {
                m.remove("blocked_by");
            }
            clear(&mut s, &["budget_spent", "budget_warn"]);
        } else {
            stamp(&mut s, "budget_spent", now);
        }
        let unblock = room && budget_block && row.orchestrator_state.as_deref() == Some("blocked");
        tx.execute("UPDATE workflow_runs SET budget=?,spent=?,orchestrator_state=CASE WHEN ? THEN 'idle' ELSE orchestrator_state END,reason=CASE WHEN ? THEN NULL ELSE reason END,rev=rev+1,meaningful_at=COALESCE(meaningful_at,updated_at),updated_at=? WHERE id=?",params![b.to_string(),s.to_string(),unblock,unblock,now,run]).map_err(internal)?;
        S::require_run(tx, run)
    })
}

/// Cross-run message accounting shares the sender's root budget.
pub fn allows_message<S: Store>(conn: &Connection, run: &str) -> Result<bool, CoreError> {
    let root = S::root_run_id(conn, run)?;
    let Some(row) = S::get_run(conn, &root)? else {
        return Ok(true);
    };
    Ok(n(&spent::<S>(&row), "message_turns") < n(&limits::<S>(&row), "message_turns"))
}
pub fn count_message<S: Store>(conn: &Connection, run: &str, now: f64) -> Result<(), CoreError> {
    let root = S::root_run_id(conn, run)?;
    let row = S::require_run(conn, &root)?;
    let b = limits::<S>(&row);
    let mut s = spent::<S>(&row);
    let used = n(&s, "message_turns") + 1.0;
    let limit = n(&b, "message_turns");
    s["message_turns"] = S::num(used);
    if used >= limit {
        stamp(&mut s, "budget_msg_spent", now);
    } else if limit > 0.0 && used / limit >= 0.8 {
        stamp(&mut s, "budget_msg_warn", now);
    }
    conn.execute(
        "UPDATE workflow_runs SET spent=?,rev=rev+1,meaningful_at=COALESCE(meaningful_at,updated_at),updated_at=? WHERE id=?",
        params![s.to_string(), now, root],
    )
    .map_err(internal)?;
    Ok(())
}
