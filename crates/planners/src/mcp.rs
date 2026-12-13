//! The pacer MCP registration in an agent's own config file: the explicit `--no-mcp` edit and
//! the retirement of a stale record entry (`plugins/pacer-planners/mcp.ts`).
use pacer_agent_connect::{
    plan::{Mode, Plan},
    record::FileChange,
    undo::{UndoOp, apply_undo},
};
use pacer_foundation::api::CoreError;

/// The prior record entry whose only managed content is this config's pacer MCP member/table.
fn owned_entry<'a>(
    plan: &'a Plan,
    path: &str,
    is_mcp_op: &dyn Fn(&UndoOp) -> bool,
) -> Option<&'a FileChange> {
    plan.record
        .files
        .iter()
        .find(|f| f.path == path && !f.undo.is_empty() && f.undo.iter().all(is_mcp_op))
}

/// What `--no-mcp` applies to the config: the owning entry's own undo (which drops the empty
/// container a fresh install created, exactly as uninstall does), else a bare member removal.
pub fn no_mcp_edit<B: Fn(&str) -> Result<String, CoreError>>(
    plan: &Plan,
    path: &str,
    is_mcp_op: &dyn Fn(&UndoOp) -> bool,
    bare: B,
) -> impl FnOnce(Option<&str>) -> Result<String, CoreError> + use<B> {
    let ops = owned_entry(plan, path, is_mcp_op).map(|e| e.undo.clone());
    move |old| {
        let old = old.unwrap_or_default();
        match ops {
            Some(ops) => apply_undo(old.to_string(), &ops, &mut Vec::new()),
            None => bare(old),
        }
    }
}

/// A connect without MCP must not keep a record entry whose only managed content was the MCP
/// registration. With an explicit `--no-mcp` the registration is removed as uninstall would and
/// the entry retired. Without a flag the entry goes only when the registration is already
/// absent: one still present is live, and an unparsable file counts as present.
pub fn drop_stale_entry(
    plan: &mut Plan,
    path: &str,
    is_mcp_op: &dyn Fn(&UndoOp) -> bool,
    member_present: &dyn Fn(&str) -> Result<bool, CoreError>,
) -> Result<(), CoreError> {
    if plan.env.mcp == Some(true) || plan.record.mcp == Some(true) {
        return Ok(());
    }
    let Some(ops) = owned_entry(plan, path, is_mcp_op).map(|e| e.undo.clone()) else {
        return Ok(());
    };
    let present = match plan.read(path)? {
        Some(text) => member_present(&text).unwrap_or(true),
        None => false,
    };
    // No flag and the registration is live: keep the entry and the file.
    if present && plan.env.mcp != Some(false) {
        return Ok(());
    }
    if present {
        plan.edit(
            path,
            |old| apply_undo(old.unwrap_or_default().to_string(), &ops, &mut Vec::new()),
            vec![],
            None,
        )?;
        plan.notes
            .push(format!("removed the pacer MCP registration from {path}"));
    }
    if let Some(index) = plan.record.files.iter().position(|f| f.path == path) {
        plan.record.files.remove(index);
    }
    Ok(())
}

/// Whether this plan may run agent commands and has a CLI to run them with.
pub fn cli(plan: &Plan) -> Option<String> {
    if plan.env.mode == Mode::Reconcile || plan.env.mcp.is_none() {
        return None;
    }
    plan.env.binary.clone()
}
