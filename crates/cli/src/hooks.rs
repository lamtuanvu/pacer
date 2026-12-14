//! Hook commands run inside the planner on every prompt, tool use and stop. They never block
//! longer than the budget, never print a diagnostic and fail open: any error, panic or timeout
//! prints nothing and exits 0. A guard that denies returns its own code; an internal fault in the
//! guard fails closed only in strict mode with the enforcement token.
use crate::{
    args::Parsed,
    client,
    env::CliEnv,
    exit,
    router::execute,
    table::{HookKind, Verb},
};
use std::{
    io::Write,
    os::unix::fs::OpenOptionsExt,
    time::{Duration, Instant},
};

/// The longest a hook command may take in total.
pub const BUDGET: Duration = Duration::from_millis(1500);
/// A service call inside a hook stays below the budget.
const CALL_CAP: Duration = Duration::from_millis(1200);
const LOG_LIMIT: u64 = 256 * 1024;

/// Best effort: the fault goes to `logs/hooks.log`, never to stdout or stderr.
fn log_until(env: &CliEnv, verb: &Verb, what: &str, deadline: Instant) {
    if Instant::now() >= deadline {
        return;
    }
    let dir = env.pacer_home.join("logs");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let path = dir.join("hooks.log");
    // A link planted at the log path is not followed.
    let mut options = std::fs::OpenOptions::new();
    options
        .create(true)
        .write(true)
        .custom_flags((nix::fcntl::OFlag::O_NOFOLLOW | nix::fcntl::OFlag::O_NONBLOCK).bits());
    options.append(true);
    options.mode(0o600);
    if Instant::now() >= deadline {
        return;
    }
    if let Ok(mut file) = options.open(path) {
        let Ok(metadata) = file.metadata() else {
            return;
        };
        if !metadata.is_file() || Instant::now() >= deadline {
            return;
        }
        if metadata.len() > LOG_LIMIT && file.set_len(0).is_err() {
            return;
        }
        if Instant::now() >= deadline {
            return;
        }
        let _ = writeln!(
            file,
            "{} {}: {what}",
            verb.name(),
            env.vars.get("PACER_ROLE").map_or("", String::as_str)
        );
    }
}

// Diagnostics never sit on the hook's return path, even on a stalled filesystem.
fn log(env: &CliEnv, verb: &Verb, what: &str) {
    let env = env.clone();
    let verb = *verb;
    let what = what.to_owned();
    let deadline = Instant::now() + Duration::from_millis(25);
    let _ = std::thread::Builder::new()
        .name("hook-fault".into())
        .spawn(move || log_until(&env, &verb, &what, deadline));
}

/// A hook command that could not do its job (a refusal, a usage error, a fault): logged, and it
/// exits 0 so the planner is not blocked. A guard in strict mode fails closed (2).
pub fn fault(verb: &Verb, env: &CliEnv, what: &str) -> i32 {
    log(env, verb, what);
    if verb.hook == Some(HookKind::Guard) && env.strict_executor() {
        2
    } else {
        exit::OK
    }
}

pub fn run_fail_open(verb: &'static Verb, parsed: Parsed, env: &CliEnv) -> i32 {
    // A panic must not print a message into the planner's output; it is logged as a fault below.
    std::panic::set_hook(Box::new(|_| {}));
    let (tx, rx) = std::sync::mpsc::channel();
    let thread_env = env.clone();
    let spawned = std::thread::Builder::new()
        .name("pacer-hook".into())
        .spawn(move || {
            let outcome = execute(
                verb,
                parsed,
                &thread_env,
                client::Options {
                    cap: Some(CALL_CAP),
                },
            );
            let _ = tx.send(outcome);
        });
    let fail_closed = verb.hook == Some(HookKind::Guard) && env.strict_executor();
    let faulted = |what: &str| {
        log(env, verb, what);
        if fail_closed { 2 } else { exit::OK }
    };
    if spawned.is_err() {
        return faulted("could not start");
    }
    match rx.recv_timeout(BUDGET) {
        // Only a guard's own verdict is a code; any other hook that fails still lets the planner on.
        Ok((mut io, Ok(code), _)) => {
            if verb.hook == Some(HookKind::Guard) || code == exit::OK {
                let _ = io.flush();
                code
            } else {
                // Nothing a failing hook half-said reaches the planner.
                faulted(&format!("exited {code}"))
            }
        }
        Ok((_, Err(error), _)) => faulted(&error.message),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => faulted("timed out"),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => faulted("panicked"),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    #[test]
    fn expired_fault_log_does_not_create_or_write_files() {
        let tmp = tempfile::tempdir().unwrap();
        let mut env = CliEnv::from_vars(Default::default());
        env.pacer_home = tmp.path().into();
        let verb = crate::table::VERBS
            .iter()
            .find(|v| v.name() == "statusline")
            .unwrap();
        log_until(&env, verb, "late", Instant::now() - Duration::from_secs(1));
        assert!(!tmp.path().join("logs").exists());
        std::fs::create_dir_all(tmp.path().join("logs")).unwrap();
        std::fs::write(tmp.path().join("logs/hooks.log"), "before").unwrap();
        log_until(&env, verb, "late", Instant::now() - Duration::from_secs(1));
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("logs/hooks.log")).unwrap(),
            "before"
        );
    }
}
