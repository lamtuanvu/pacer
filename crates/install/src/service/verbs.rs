//! `pacer service install|uninstall|status|restart|logs` and the hidden `_service-reload`.
use super::{Failure, Service, Setup, reload};
use crate::{
    handback::Outcome,
    owner,
    work::{TaskStoreProbe, WorkProbe},
};
use std::{fs, time::Duration};

pub const USAGE: &str = "service install [--replace] [--release-ownership [--force]]|uninstall [--stop-work] [--yes]|status [--json]|restart|logs [-n N]";

#[derive(Debug, PartialEq, Eq)]
pub enum Verb {
    Install {
        replace: bool,
        release: bool,
        force: bool,
    },
    Uninstall {
        stop_work: bool,
        yes: bool,
    },
    Status {
        json: bool,
    },
    Restart,
    Logs {
        lines: usize,
    },
}

/// Parse `args` (what follows `service`); `Err` is the usage text.
pub fn parse(args: &[String]) -> Result<Verb, String> {
    let bad = || Err(format!("usage: pacer {USAGE}"));
    let Some((cmd, rest)) = args.split_first() else {
        return bad();
    };
    let unique = {
        let mut seen: Vec<&String> = Vec::new();
        rest.iter().all(|a| {
            let new = !seen.contains(&a);
            seen.push(a);
            new
        })
    };
    let only = |allowed: &[&str]| rest.iter().all(|a| allowed.contains(&a.as_str()));
    let has = |flag: &str| rest.iter().any(|a| a == flag);
    match cmd.as_str() {
        "install" if unique && only(&["--replace", "--release-ownership", "--force"]) => {
            Ok(Verb::Install {
                replace: has("--replace"),
                release: has("--release-ownership"),
                force: has("--force"),
            })
        }
        "uninstall" if unique && only(&["--stop-work", "--yes"]) => Ok(Verb::Uninstall {
            stop_work: has("--stop-work"),
            yes: has("--yes"),
        }),
        "status" if rest.is_empty() || (rest.len() == 1 && has("--json")) => Ok(Verb::Status {
            json: has("--json"),
        }),
        "restart" if rest.is_empty() => Ok(Verb::Restart),
        "logs" if rest.is_empty() => Ok(Verb::Logs { lines: 50 }),
        "logs" if rest.len() == 2 && rest[0] == "-n" => match rest[1].parse::<usize>() {
            Ok(lines) if rest[1].bytes().all(|b| b.is_ascii_digit()) => Ok(Verb::Logs { lines }),
            _ => bad(),
        },
        _ => bad(),
    }
}

fn failed(error: &Failure) -> Outcome {
    Outcome::fail(1, format!("pacer service: {}", error.message()))
}

fn ok(out: String) -> Outcome {
    Outcome {
        code: 0,
        out,
        err: String::new(),
    }
}

/// Run one parsed verb against `setup`. `confirm` asks a question on a terminal.
pub fn run(
    setup: &Setup,
    verb: Verb,
    tty: bool,
    confirm: &dyn Fn(&str) -> bool,
    now: u64,
) -> Outcome {
    let svc = setup.service();
    match verb {
        Verb::Install { replace, .. } => match svc.install(replace) {
            Ok(report) => {
                // Only the CLI's own successful install claims ownership, and only when
                // unclaimed or already ours.
                if let Ok(exe) = svc.executable() {
                    let _ = owner::claim_cli_ownership(&setup.guard, &setup.roots, &exe, now);
                }
                let mut lines = vec!["installed pacer serve".to_owned()];
                lines.extend(report.notes);
                ok(lines.join("\n"))
            }
            Err(error) => failed(&error),
        },
        Verb::Uninstall { stop_work, yes } => uninstall(setup, &svc, stop_work, yes, tty, confirm),
        Verb::Restart => match svc.restart() {
            Ok(()) => ok("restarted pacer serve".into()),
            Err(error) => failed(&error),
        },
        Verb::Status { json } => match svc.status(Duration::from_secs(10)) {
            Ok(status) if json => {
                ok(serde_json::to_string_pretty(&status.to_json()).unwrap_or_default())
            }
            Ok(s) => {
                let show = |v: Option<u32>| v.map_or("-".to_owned(), |v| v.to_string());
                let mut out = format!(
                    "installed: {}; loaded: {}; running: {}; healthy: {}\npid: {}; last exit code: -\nservice: {}\nbinary: {}; matches current: {}",
                    s.installed,
                    s.loaded,
                    s.running,
                    s.healthy,
                    show(s.pid),
                    s.plist_path.display(),
                    s.binary_path.as_deref().unwrap_or("-"),
                    s.binary_matches
                );
                if let Some(warning) = &s.warning {
                    out.push_str(&format!("\nWARNING: {warning}"));
                }
                ok(out)
            }
            Err(error) => failed(&error),
        },
        Verb::Logs { lines } => {
            let path = svc.log_path();
            match fs::read_to_string(&path) {
                Ok(text) => {
                    let all: Vec<&str> = text.trim_end_matches('\n').split('\n').collect();
                    let tail = &all[all.len().saturating_sub(lines)..];
                    ok(if lines == 0 {
                        String::new()
                    } else {
                        tail.join("\n")
                    })
                }
                Err(_) => Outcome::fail(1, format!("pacer service: no log at {}", path.display())),
            }
        }
    }
}

fn uninstall(
    setup: &Setup,
    svc: &Service<'_>,
    stop_work: bool,
    yes: bool,
    tty: bool,
    confirm: &dyn Fn(&str) -> bool,
) -> Outcome {
    if stop_work {
        return Outcome::fail(
            69,
            "pacer service: --stop-work is not available in this build yet; stop the running work with `pacer stop`, then uninstall",
        );
    }
    let probe = TaskStoreProbe {
        roots: &setup.roots,
        include_queued: false,
    };
    match probe.active_tasks() {
        Ok(tasks) if !tasks.is_empty() && !yes => {
            let listing = format!(
                "{} task{} {} running.",
                tasks.len(),
                if tasks.len() == 1 { "" } else { "s" },
                if tasks.len() == 1 { "is" } else { "are" }
            );
            if !tty {
                return Outcome::fail(
                    2,
                    format!("pacer service: {listing} Rerun with --yes to leave them running."),
                );
            }
            let question = format!(
                "{listing} They keep running after the service is removed. Remove it? [y/N] "
            );
            if !confirm(&question) {
                return ok("uninstall cancelled".into());
            }
        }
        Ok(_) => {}
        Err(error) => return Outcome::fail(1, format!("pacer service: {error}")),
    }
    match svc.uninstall() {
        Ok(()) => ok("uninstalled pacer serve".into()),
        Err(error) => failed(&error),
    }
}

/// `pacer _service-reload <label> <file> [<previous>]`.
pub fn run_reload(setup: &Setup, args: &[String]) -> i32 {
    setup
        .service()
        .run_reload(args, reload::Timing::from_env(&setup.env))
}
