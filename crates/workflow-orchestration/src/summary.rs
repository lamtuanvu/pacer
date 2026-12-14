//! “Since you last looked”: meaningful changes, a returned wake, and a UTF-8 cap.
use crate::{model::RunRow, ports::Store, wakeups};
use pacer_foundation::api::{Code, CoreError};
use pacer_workflow::defs::internal;
use rusqlite::{Connection, params};
pub const MAX_BYTES: usize = 4096;
pub fn trim(text: &str) -> &str {
    text.trim_matches(|c| matches!(c,'\u{0009}'..='\u{000d}'|'\u{0020}'|'\u{00a0}'|'\u{1680}'|'\u{2000}'..='\u{200a}'|'\u{2028}'|'\u{2029}'|'\u{202f}'|'\u{205f}'|'\u{3000}'|'\u{feff}'))
}
pub fn cap(text: &str) -> &str {
    let mut end = text.len().min(MAX_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}
pub fn seen<S: Store>(conn: &mut Connection, id: &str, now: f64) -> Result<RunRow, CoreError> {
    S::immediate(conn, |tx| {
        let run = S::require_run(tx, id)?;
        let stamp = run.meaningful_at.unwrap_or(run.updated_at);
        if !run.is_terminal()
            && stamp > run.last_seen_at.unwrap_or(0.0)
            && run.summary_at.is_none_or(|at| at < stamp)
        {
            wakeups::enqueue::<S>(tx, id, "returned", &format!("seen:{stamp}"), true, now)?;
        }
        tx.execute(
            "UPDATE workflow_runs SET last_seen_at=?,rev=rev+1,meaningful_at=COALESCE(meaningful_at,updated_at),updated_at=? WHERE id=?",
            params![now, now, id],
        )
        .map_err(internal)?;
        S::require_run(tx, id)
    })
}
pub fn store<S: Store>(
    conn: &mut Connection,
    id: &str,
    text: &str,
    reason: &str,
    now: f64,
) -> Result<RunRow, CoreError> {
    let text = cap(trim(text));
    if text.is_empty() {
        return Err(CoreError::new(Code::InvalidInput, "Summary body is empty"));
    }
    S::immediate(conn, |tx| {
        S::require_run(tx, id)?;
        tx.execute(
            "UPDATE workflow_runs SET summary=?,summary_at=?,rev=rev+1,meaningful_at=COALESCE(meaningful_at,updated_at),updated_at=? WHERE id=?",
            params![text, now, now, id],
        )
        .map_err(internal)?;
        S::record_decision(
            tx,
            &crate::model::StepKey {
                run_id: id.into(),
                step_id: "summary".into(),
                attempt: 0,
                branch: String::new(),
            },
            "orchestrator",
            "summary",
            text,
            reason,
            now,
        )?;
        S::require_run(tx, id)
    })
}
