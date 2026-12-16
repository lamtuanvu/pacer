//! `pacer store recover`: rebuilds a lost `state/tasks.db` from the frozen task JSON.
//!
//! It runs in the CLI itself, so it works with the core off, and the store refuses it while a
//! service owns the home (the recovery's exclusive lease on `state/tasks.lock`).
use crate::{error::CliError, invocation::Invocation};
use pacer_foundation::api::Code;

pub fn store(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    match inv.args.positionals.first().map(String::as_str) {
        Some("recover") => recover(inv),
        _ => Err(CliError::invalid(crate::help::usage_line(inv.verb))),
    }
}

fn recover(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let home = inv.env.pacer_home.clone();
    let report = pacer_store::recover_from_json(&home, pacer_foundation::ctx::unix_now()).map_err(
        |error| {
            let code = match error {
                pacer_store::StoreError::Admission(_) => Code::Conflict,
                _ => Code::Internal,
            };
            CliError::new(code, format!("store recover: {error}"))
        },
    )?;
    inv.io.line(&format!(
        "recovered {} task rows from {} JSON copies ({} imported, {} corrupt); stopped {} queued or running tasks",
        report.rows,
        report.files,
        report.imported,
        report.corrupt.len(),
        report.stopped
    ));
    for path in &report.corrupt {
        inv.io.line(&format!(
            "skipped corrupt copy {}",
            crate::output::strip_controls(path)
        ));
    }
    if report.rows == 0 {
        inv.io.error_line(
            "pacer store recover: warning: no task JSON copy was found, so 0 task rows were rebuilt; state/tasks.db is now empty",
        );
    }
    Ok(0)
}

pub const ARGS: &[crate::table::Arg] = &[crate::table::Arg::required("action", "recover")];
