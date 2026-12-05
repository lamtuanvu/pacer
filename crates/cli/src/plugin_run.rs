//! `pacer plugin run <id>`: the one place a bundled plugin child starts. Until
//! `pacer-bundled` (C0) has a Rust entry for `<id>`, it execs
//! `pacer-core plugin run <id>`.

use crate::core_exec::exec_core;
use std::collections::HashMap;

/// True when argv after the front door is `plugin run …`.
pub fn is_plugin_run(args: &[String]) -> bool {
    args.len() >= 2 && args[0] == "plugin" && args[1] == "run"
}

/// Run `plugin run <id>`, or print usage and return 2 when the id is missing.
pub fn run(core: &[String], args: &[String], env: &HashMap<String, String>) -> i32 {
    if args.len() != 3 {
        eprintln!("usage: pacer plugin run <id>");
        return 2;
    }
    exec_core(
        core,
        &["plugin".to_string(), "run".to_string(), args[2].clone()],
        env,
    )
}
