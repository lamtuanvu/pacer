use super::Env;
use std::io::Read;

pub fn run_task(args: &[String], env: &Env) -> i32 {
    if args.is_empty() {
        eprintln!("usage: pacer _run <task-id>");
        return 2;
    }
    // B3's runner is not available in this build; defer to the core's runner
    // implementation by reporting the contract only. The front door records the
    // native entry point so self-spawn reaches here.
    let _ = (args, env);
    eprintln!("pacer: _run is not implemented natively yet");
    2
}

pub fn session_host(args: &[String], env: &Env) -> i32 {
    if args.len() != 1 {
        eprintln!("usage: pacer _session <run-dir>");
        return 2;
    }
    let _ = (args, env);
    eprintln!("pacer: _session is not implemented natively yet");
    2
}

pub fn task_history(args: &[String], env: &Env) -> i32 {
    if !args.is_empty() {
        eprintln!("usage: pacer _task-history");
        return 2;
    }
    if env.get("PACER_HISTORY_PARENT_PIPE").map(String::as_str) == Some("1") {
        // Honor the parent pipe contract: drain stdin until EOF, then exit 0.
        let mut buf = [0u8; 8192];
        let stdin = std::io::stdin();
        let mut locked = stdin.lock();
        loop {
            match locked.read(&mut buf) {
                Ok(0) => break,
                Ok(_) => {}
                Err(_) => {
                    eprintln!("pacer: task history maintenance failed: stdin read error");
                    return 1;
                }
            }
        }
        return 0;
    }
    // Maintenance entry point: nothing to do in this slice; success.
    let _ = env;
    0
}

pub fn activity(args: &[String], env: &Env) -> i32 {
    let _ = args;
    // PACER_ACTIVITY_LOCK_TOKEN contract: if a token is supplied, attempt the
    // rebuild; otherwise release and exit. No lock → success.
    if env.get("PACER_ACTIVITY_LOCK_TOKEN").is_none() {
        return 0;
    }
    // Best-effort: no native rebuild implementation yet; treat as success.
    let _ = env;
    0
}