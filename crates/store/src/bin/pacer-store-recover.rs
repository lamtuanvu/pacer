//! Internal operator command: rebuilds a lost `state/tasks.db` from the frozen
//! TypeScript task JSON (design §3.3, A5).
//!
//! Usage: `pacer-store-recover <PACER_HOME>`, with pacer stopped.
//!
//! pacer refuses to open a `tasks.db` that does not record the one-time JSON
//! import while `state/json-import.json` says it ran, because importing the
//! JSON again would revert every change made after the cutover. This command is
//! the explicit way out when no backup of `tasks.db` exists: it imports the
//! JSON copies with every queued or running task forced to `stopped` (nothing
//! is dispatched again), writes `state/json-recovery-<ms>.json` and leaves the
//! import marker untouched. Tasks created or changed after the cutover exist
//! only in the lost database and are not recovered.
//!
//! It is not part of the `pacer` CLI: with core off the CLI reaches the store
//! only through the service, which refuses to start on such a database.
use std::{env, path::PathBuf, process::ExitCode, time::SystemTime};

fn main() -> ExitCode {
    let mut args = env::args_os().skip(1);
    let (Some(home), None) = (args.next(), args.next()) else {
        eprintln!("usage: pacer-store-recover <PACER_HOME>  (stop pacer first)");
        return ExitCode::from(2);
    };
    let home = PathBuf::from(home);
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64());
    match pacer_store::recover_from_json(&home, now) {
        Ok(report) => {
            println!(
                "recovered {} task rows from {} JSON copies ({} imported, {} corrupt); queued and running tasks are stopped",
                report.rows,
                report.files,
                report.imported,
                report.corrupt.len()
            );
            for path in &report.corrupt {
                println!("skipped corrupt copy {path}");
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("pacer-store-recover: {error}");
            ExitCode::FAILURE
        }
    }
}
