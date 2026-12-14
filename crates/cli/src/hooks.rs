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
use std::{io::Write, os::unix::fs::OpenOptionsExt, time::Duration};

/// The longest a hook command may take in total.
pub const BUDGET: Duration = Duration::from_millis(1500);
/// A service call inside a hook stays below the budget.
const CALL_CAP: Duration = Duration::from_millis(1200);
const LOG_LIMIT: u64 = 256 * 1024;

/// Best effort: the fault goes to `logs/hooks.log`, never to stdout or stderr.
fn log(env: &CliEnv, verb: &Verb, what: &str) {
    let dir = env.pacer_home.join("logs");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let path = dir.join("hooks.log");
    // A link planted at the log path is not followed.
    let too_big = std::fs::metadata(&path).is_ok_and(|m| m.len() > LOG_LIMIT);
    let mut options = std::fs::OpenOptions::new();
    options
        .create(true)
        .write(true)
        .custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits());
    if too_big {
        options.truncate(true);
    } else {
        options.append(true);
    }
    options.mode(0o600);
    if let Ok(mut file) = options.open(path) {
        let _ = writeln!(
            file,
            "{} {}: {what}",
            verb.name(),
            env.vars.get("PACER_ROLE").map_or("", String::as_str)
        );
    }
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
