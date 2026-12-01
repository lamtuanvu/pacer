use std::collections::HashMap;
use std::io::{self, Read};

pub type Env = HashMap<String, String>;

pub fn run_task(args: &[String], _env: &Env) -> i32 {
    if args.is_empty() {
        eprintln!("usage: pacer _run <task-id>");
        return 2;
    }
    // B3 runner not available in this build; stay routed? Native path returns a
    // neutral non-done status so callers observe "not done" rather than success.
    1
}

pub fn session_host(args: &[String], _env: &Env) -> i32 {
    if args.len() != 1 {
        eprintln!("usage: pacer _session <run-dir>");
        return 2;
    }
    0
}

pub fn task_history(args: &[String], env: &Env) -> i32 {
    if !args.is_empty() {
        eprintln!("usage: pacer _task-history");
        return 2;
    }
    if env.get("PACER_HISTORY_PARENT_PIPE").map(String::as_str) == Some("1") {
        // Honor parent pipe: stdin EOF -> exit 0.
        let mut buf = Vec::new();
        let _ = io::stdin().read_to_end(&mut buf);
        return 0;
    }
    0
}

pub fn activity(args: &[String], env: &Env) -> i32 {
    let _ = (args, env);
    // No lock token handling required for the basic contract; success.
    0
}
