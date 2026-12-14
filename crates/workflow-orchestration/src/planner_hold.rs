//! Pinned planner eligibility holds (`defaultPlannerPacing`), without routing fallback.
use crate::model::RunRow;
use crate::ports::Store;

use pacer_foundation::{Ctx, api::CoreError};
use pacer_workflow::defs::internal;
use rusqlite::{Connection, params};
use serde_json::Value;

pub fn runner_id(strategy: &Value, name: &str) -> String {
    let configured = (strategy["planner"]["agent"] == name)
        .then(|| {
            strategy["runners"]
                .as_object()
                .and_then(|rs| rs.values().find(|r| is_planner(strategy, r)))
        })
        .flatten();
    configured
        .or_else(|| pacer_lifecycle::resolve_runner(strategy, name))
        .and_then(|r| r["id"].as_str())
        .unwrap_or(name)
        .to_owned()
}
fn is_planner(s: &Value, r: &Value) -> bool {
    r["host"].is_null()
        && r["agent"] == s["planner"]["agent"]
        && r["account"] == s["planner"]["account"]
}
#[derive(Debug, Clone)]
pub struct Hold {
    pub until: f64,
    pub blocked: bool,
}
impl Hold {
    pub fn reason(&self) -> String {
        if self.blocked {
            "planner blocked by you (re-checking hourly)".into()
        } else {
            let iso = chrono::DateTime::from_timestamp_millis((self.until * 1000.0) as i64)
                .map(|dt| dt.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
                .unwrap_or_default();
            format!("planner at limit until {iso}")
        }
    }
}
pub fn check(ctx: &Ctx, planner: &str) -> Option<Hold> {
    let strategy = pacer_config::strategy::load_strategy(&ctx.pacer_home).ok();
    let id = strategy
        .as_ref()
        .map_or_else(|| planner.to_owned(), |s| runner_id(s, planner));
    let account = strategy
        .as_ref()
        .and_then(|s| {
            pacer_lifecycle::resolve_runner(s, &id)
                .filter(|r| is_planner(s, r))
                .and_then(|r| r["account"].as_str())
        })
        .map(str::to_owned);
    let observations = pacer_status::marks::active_limit_observations(ctx);
    // Match the TS id/account search order, rather than the marks file order.
    for key in std::iter::once(id.as_str()).chain(account.as_deref()) {
        if let Some(until) = observations
            .iter()
            .find(|o| o.key == key)
            .and_then(|o| o.observation["until"].as_f64())
        {
            return Some(Hold {
                until,
                blocked: false,
            });
        }
    }
    crate::planner_guard::check(ctx, strategy.as_ref()?, &id)
}
pub fn defer(conn: &Connection, run: &RunRow, hold: &Hold, now: f64) -> Result<(), CoreError> {
    conn.execute("UPDATE workflow_runs SET orchestrator_state='retrying',reason=?,next_wake_at=?,rev=rev+1,meaningful_at=COALESCE(meaningful_at,updated_at),updated_at=? WHERE id=?",params![hold.reason(),hold.until,now,run.id]).map_err(internal)?;
    Ok(())
}
pub fn budget_refusal(task: &Value) -> bool {
    if task["state"] != "failed" {
        return false;
    }
    let Some(report) = task["result"]["report"].as_str() else {
        return false;
    };
    let Ok(re) = regex::Regex::new(
        r#"^pacer runner error: requested executor "[^"]+" is unavailable \((.+)\)"#,
    ) else {
        return false;
    };
    let Some(captures) = re.captures(report) else {
        return false;
    };
    let reason = captures.get(1).map_or("", |m| m.as_str());
    let Ok(re) = regex::Regex::new(r"Blocked by you|exhausted") else {
        return false;
    };
    re.is_match(reason)
}
/// Post-launch quota refusal: release claims, revoke, refund, retain the failure streak.
pub fn settle<S: Store>(
    ctx: &Ctx,
    conn: &mut Connection,
    id: &str,
    planner: &str,
) -> Result<(), CoreError> {
    let hold = check(ctx, planner).unwrap_or(Hold {
        until: ctx.now + 3600.0,
        blocked: false,
    });
    S::immediate(conn, |tx| {
        let Some(turn) = crate::turns::get(tx, id)?
            .filter(|t| matches!(t.status.as_str(), "starting" | "running"))
        else {
            return Ok(());
        };
        tx.execute("UPDATE workflow_turns SET status='failed',reason='planner at limit',ended_at=? WHERE id=?",params![ctx.now,id]).map_err(internal)?;
        S::revoke_turn(tx, id)?;
        crate::wakeups::release(tx, id)?;
        crate::budget::count::<S>(tx, &turn.run_id, -1, ctx.now)?;
        let run = S::require_run(tx, &turn.run_id)?;
        if !run.is_terminal() {
            defer(tx, &run, &hold, ctx.now)?;
        }
        Ok(())
    })
}
