//! Mode × priority pauses and wake windows (`src/workflow/pacing.ts`).
use crate::ports::Store;
use crate::{model::RunRow, wakeups::Wakeup};

use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_workflow::defs::internal;
use rusqlite::{Connection, params};
use std::sync::{Arc, OnceLock};
pub type ModeReader = Arc<dyn Fn(&Ctx) -> String + Send + Sync>;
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
pub fn sync<S: Store>(
    conn: &Connection,
    run: &RunRow,
    mode: &str,
    now: f64,
) -> Result<RunRow, CoreError> {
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
    let changed = conn.execute(
        "UPDATE workflow_runs SET paused_reason=?,rev=rev+1,meaningful_at=COALESCE(meaningful_at,updated_at),updated_at=? WHERE id=? AND rev=?",
        params![needed, now, run.id, run.rev],
    )
    .map_err(internal)?;
    if changed == 0 {
        return Err(S::conflict_rev(&run.id, run.rev));
    }
    S::require_run(conn, &run.id)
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
pub fn apply<S: Store>(conn: &mut Connection, mode: &str, now: f64) -> Result<(), CoreError> {
    S::immediate(conn, |tx| {
        for run in S::live_runs(tx)? {
            sync::<S>(tx, &run, mode, now)?;
        }
        Ok(())
    })
}
pub fn person<S: Store>(
    conn: &mut Connection,
    id: &str,
    rev: i64,
    pause: bool,
    mode: &str,
    now: f64,
) -> Result<RunRow, CoreError> {
    let mut failures = Vec::new();
    let root = S::immediate(conn, |tx| {
        let run = S::require_run(tx, id)?;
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
            return Err(S::conflict_rev(id, rev));
        }
        let cleared = if change {
            patch_person::<S>(tx, &run, pause, now)?
        } else {
            run
        };
        let root = if pause {
            cleared
        } else {
            sync::<S>(tx, &cleared, mode, now)?
        };
        // Enumerate before patching, as liveDescendantIds does in TypeScript.
        let mut queue = std::collections::VecDeque::from([id.to_owned()]);
        let mut seen = std::collections::HashSet::from([id.to_owned()]);
        let mut descendants = Vec::new();
        while let Some(parent) = queue.pop_front() {
            let mut stmt = tx.prepare("SELECT id FROM workflow_runs WHERE parent_run_id=? AND status IN ('running','waiting')").map_err(internal)?;
            for child in stmt
                .query_map([&parent], |r| r.get::<_, String>(0))
                .map_err(internal)?
            {
                let child = child.map_err(internal)?;
                if seen.insert(child.clone()) {
                    descendants.push(child.clone());
                    queue.push_back(child);
                }
            }
        }
        for child in descendants {
            if let Err(error) = patch_child_person::<S>(tx, &child, pause, mode, now) {
                failures.push(error.message);
            }
        }
        Ok(root)
    })?;
    // A descendant failure must not roll back the parent or successful siblings.
    if !failures.is_empty() {
        let action = if pause { "pause" } else { "resume" };
        return Err(CoreError::new(
            Code::Conflict,
            format!(
                "{action} incomplete (partial application) for {} child run(s): {}",
                failures.len(),
                failures.join("; ")
            ),
        ));
    }
    Ok(root)
}

fn patch_person<S: Store>(
    conn: &Connection,
    run: &RunRow,
    pause: bool,
    now: f64,
) -> Result<RunRow, CoreError> {
    let needed = if pause { Some("person") } else { None };
    let changed = conn.execute(
        "UPDATE workflow_runs SET paused_reason=?,rev=rev+1,meaningful_at=COALESCE(meaningful_at,updated_at),updated_at=? WHERE id=? AND rev=?",
        params![needed, now, run.id, run.rev],
    ).map_err(internal)?;
    if changed == 0 {
        return Err(S::conflict_rev(&run.id, run.rev));
    }
    S::require_run(conn, &run.id)
}

/// Match patchChildPersonPause: reload and retry three times, including sync errors.
fn patch_child_person<S: Store>(
    conn: &Connection,
    id: &str,
    pause: bool,
    mode: &str,
    now: f64,
) -> Result<(), CoreError> {
    let mut last_error = String::new();
    for _ in 0..3 {
        let Some(child) = S::get_run(conn, id)? else {
            return Ok(());
        };
        if (child.paused() == Some("person")) == pause {
            return Ok(());
        }
        let result = patch_person::<S>(conn, &child, pause, now).and_then(|next| {
            if pause {
                Ok(next)
            } else {
                sync::<S>(conn, &next, mode, now)
            }
        });
        match result {
            Ok(_) => return Ok(()),
            Err(error) => last_error = error.message,
        }
    }
    Err(CoreError::new(
        Code::Conflict,
        format!("conflict: could not update child run {id}: {last_error}"),
    ))
}
