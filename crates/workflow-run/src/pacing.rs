//! Mode × priority pauses and wake windows (`src/workflow/pacing.ts`).
use crate::{db, model::RunRow, wakeups::Wakeup};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_workflow::defs::internal;
use rusqlite::{Connection, params};
use std::sync::{Arc, OnceLock};
type ModeReader = Arc<dyn Fn(&Ctx) -> String + Send + Sync>;
static MODE: OnceLock<ModeReader> = OnceLock::new();
pub fn install_mode_reader(reader: ModeReader) {
    let _ = MODE.set(reader);
}
pub fn mode(ctx: &Ctx) -> String {
    if let Some(hold) = pacer_engine::mode_hold::read_hold(ctx) {
        return hold["mode"].as_str().unwrap_or("normal").into();
    }
    MODE.get().map_or_else(|| "normal".into(), |read| read(ctx))
}
pub fn pause_reason(mode: &str, priority: &str) -> Option<&'static str> {
    match (mode, priority) {
        ("strict", "background") => Some("pacing: strict"),
        ("emergency", "normal" | "background") => Some("pacing: emergency"),
        _ => None,
    }
}
pub fn sync(conn: &Connection, run: &RunRow, mode: &str, now: f64) -> Result<RunRow, CoreError> {
    if run.paused() == Some("person") {
        return Ok(run.clone());
    }
    let needed = pause_reason(mode, run.priority());
    if run.paused() == needed
        || (needed.is_none()
            && !matches!(run.paused(), Some("pacing: strict" | "pacing: emergency")))
    {
        return Ok(run.clone());
    }
    conn.execute(
        "UPDATE workflow_runs SET paused_reason=?,rev=rev+1,meaningful_at=COALESCE(meaningful_at,updated_at),updated_at=? WHERE id=? AND rev=?",
        params![needed, now, run.id, run.rev],
    )
    .map_err(internal)?;
    db::require_run(conn, &run.id)
}
pub fn wake_allows(
    now: f64,
    mode: &str,
    priority: &str,
    wakes: &[Wakeup],
    paused: Option<&str>,
) -> bool {
    if wakes.is_empty() {
        return false;
    }
    if wakes.iter().any(|w| w.by_person) {
        return true;
    }
    if matches!(
        paused,
        Some("person" | "pacing: strict" | "pacing: emergency")
    ) {
        return false;
    }
    if mode == "emergency" && priority != "urgent" {
        return false;
    }
    let window = if mode == "strict" && priority == "normal" {
        600.0
    } else {
        30.0
    };
    wakes
        .iter()
        .map(|w| w.created_at)
        .min_by(f64::total_cmp)
        .is_some_and(|oldest| now - oldest >= window)
}
pub fn apply(conn: &mut Connection, mode: &str, now: f64) -> Result<(), CoreError> {
    db::immediate(conn, |tx| {
        for run in db::live_runs(tx)? {
            sync(tx, &run, mode, now)?;
        }
        Ok(())
    })
}
pub fn person(
    conn: &mut Connection,
    id: &str,
    rev: i64,
    pause: bool,
    mode: &str,
    now: f64,
) -> Result<RunRow, CoreError> {
    db::immediate(conn, |tx| {
        let run = db::require_run(tx, id)?;
        if run.is_terminal() {
            return Err(CoreError::new(
                Code::NotAllowed,
                format!("run {id} is {}", run.status),
            ));
        }
        let change = if pause {
            run.paused() != Some("person")
        } else {
            run.paused() == Some("person")
        };
        if change && run.rev != rev {
            return Err(db::conflict_rev(id, rev));
        }
        let mut queue = std::collections::VecDeque::from([id.to_owned()]);
        let mut seen = std::collections::HashSet::new();
        while let Some(id) = queue.pop_front() {
            if !seen.insert(id.clone()) {
                continue;
            }
            let row = db::require_run(tx, &id)?;
            if pause || row.paused() == Some("person") {
                let needed = if pause { Some("person") } else { None };
                if row.paused() != needed {
                    tx.execute("UPDATE workflow_runs SET paused_reason=?,rev=rev+1,meaningful_at=COALESCE(meaningful_at,updated_at),updated_at=? WHERE id=?",params![needed,now,id]).map_err(internal)?;
                }
            }
            if !pause {
                sync(tx, &db::require_run(tx, &id)?, mode, now)?;
            }
            let mut stmt = tx.prepare("SELECT id FROM workflow_runs WHERE parent_run_id=? AND status IN ('running','waiting') ORDER BY rowid").map_err(internal)?;
            for child in stmt
                .query_map([&id], |r| r.get::<_, String>(0))
                .map_err(internal)?
            {
                queue.push_back(child.map_err(internal)?);
            }
        }
        db::require_run(tx, id)
    })
}
