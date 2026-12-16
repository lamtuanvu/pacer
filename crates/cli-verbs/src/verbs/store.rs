//! `pacer store recover`: rebuilds a lost `state/tasks.db` from the frozen task JSON.
//!
//! It runs in the CLI itself, so it works with the core off, and the store refuses it while a
//! service answers for the home or holds the store lease, and unless the home is in the
//! lost-database state (the import marker exists, the database lacks the import).
use crate::{error::CliError, invocation::Invocation};
use pacer_foundation::api::Code;

pub fn store(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    match inv.args.positionals.first().map(String::as_str) {
        Some("recover") => recover(inv),
        _ => Err(CliError::invalid(crate::help::usage_line(inv.verb))),
    }
}

fn refusal(code: Code, message: impl Into<String>) -> CliError {
    let mut error = CliError::new(code, message);
    error.exit = Some(1);
    error
}

fn recover(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    // A delegated task never rewrites the person's task store.
    let in_executor = match std::env::current_dir() {
        Ok(cwd) => crate::caller_policy::executor_session_by_role(inv.env, &cwd),
        Err(_) => inv.env.role.as_deref() != Some("orchestrator"),
    };
    if in_executor {
        let mut error = CliError::new(
            Code::NotAllowed,
            "PACER_ROLE=executor: rebuilding the task store is for the person; run it outside a delegated task.",
        );
        error.exit = Some(2);
        return Err(error);
    }
    let home = inv.env.pacer_home.clone();
    // Any service that answers for this home (core on or off) owns its tasks; the store lease
    // only covers a core-off service.
    // The selected port when one is given; otherwise the default port, but only for a home that
    // has a service token (another home's service on 4317 says nothing about this one).
    let port = match &inv.env.port {
        crate::env::Port::Explicit(port) => Some(port.to_string()),
        _ if home.join("token").exists() => Some(crate::env::DEFAULT_PORT.to_string()),
        _ => None,
    };
    if let Some(port) = port
        && crate::client::Http::probe_patient(
            &format!("http://127.0.0.1:{port}"),
            std::time::Duration::from_millis(1500),
            2,
        )
    {
        return Err(refusal(
            Code::Conflict,
            format!(
                "store recover: pacer is running (a service answers on port {port}); stop pacer, then run the recovery again"
            ),
        ));
    }
    let report = pacer_store::recover_from_json(&home, pacer_foundation::ctx::unix_now()).map_err(
        |error| {
            let code = match error {
                pacer_store::StoreError::Admission(_) => Code::Conflict,
                _ => Code::Internal,
            };
            refusal(code, format!("store recover: {error}"))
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
    if report.stopped > 0 {
        inv.io.error_line(&format!(
            "pacer store recover: warning: {} task(s) were marked stopped in the database only; their wrapper and agent processes, if any are still alive, were not touched. Check `ps` and the task worktrees before starting pacer.",
            report.stopped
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
