//! Native command implementations. Each returns a `CmdResult` for the write rule.

pub use crate::client::{ApiError, Client, ConnectOpts};

use pacer_foundation::Ctx;
use std::{collections::HashMap, path::PathBuf};

pub mod api;
pub mod ask;
pub mod attachment;
pub mod accounts;
pub mod bench;
pub mod config;
pub mod doctor;
pub mod install;
pub mod internal;
pub mod mcp;
pub mod open;
pub mod orca;
pub mod plugin;
pub mod service;
pub mod setup;
pub mod strategy;
pub mod update;
pub mod delegate;
pub mod delegation;
pub mod desktop_update;
pub mod discovery;
pub mod dispatch;
pub mod executor;
pub mod hosts;
pub mod limits;
pub mod machine;
pub mod msg;
pub mod project;
pub mod route;
pub mod session;
pub mod session_io;
pub mod tasks;
pub mod transport;
pub mod watch;

#[cfg(test)]
mod tests;

pub type Env = HashMap<String, String>;

/// Build an explicit context from the connection environment (never process env).
pub fn ctx(env: &Env) -> Ctx {
    let home = env
        .get("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"));
    let pacer_home = env
        .get("PACER_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".pacer"));
    Ctx::with(
        home,
        pacer_home,
        env.clone(),
        pacer_foundation::ctx::unix_now(),
    )
}

pub fn connect(env: &Env, opts: ConnectOpts) -> Result<Client, ApiError> {
    Client::connect(&ctx(env), opts)
}

/// `explain` (`src/cli.ts:152-158`) for API errors: `pacer: <message>`.
pub fn explain(error: &ApiError) -> String {
    format!("pacer: {}", error.message)
}

/// The API-error form used by the dispatch command (`src/cli.ts:104`).
pub fn explain_error(error: &ApiError) -> crate::output::CmdResult {
    crate::output::CmdResult::fail(2, format!("pacer: {}", error.message))
}

/// A v4 request ID, read from the OS RNG with a time-based fallback.
pub fn uuid() -> String {
    let mut bytes = [0u8; 16];
    if std::fs::File::open("/dev/urandom")
        .and_then(|mut file| std::io::Read::read_exact(&mut file, &mut bytes))
        .is_err()
    {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        bytes[..std::mem::size_of_val(&nanos).min(16)]
            .copy_from_slice(&nanos.to_le_bytes()[..16.min(std::mem::size_of_val(&nanos))]);
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15]
    )
}

fn is_task_id(value: &str) -> bool {
    // `t-YYYYMMDD-HHMMSS-hhhh`: 2 + 8 + 1 + 6 + 1 + 4 = 22 bytes.
    let bytes = value.as_bytes();
    bytes.len() == 22
        && &bytes[..2] == b"t-"
        && bytes[10] == b'-'
        && bytes[17] == b'-'
        && bytes[2..10].iter().all(u8::is_ascii_digit)
        && bytes[11..17].iter().all(u8::is_ascii_digit)
        && bytes[18..].iter().all(u8::is_ascii_hexdigit)
}

fn executor_session_in(env: &Env, cwd: &std::path::Path) -> bool {
    if env
        .get("PACER_ROLE")
        .is_some_and(|role| role == "orchestrator")
    {
        return false;
    }
    if env.get("PACER_ROLE").is_some_and(|role| role == "executor") {
        return true;
    }
    let cwd = cwd.to_string_lossy();
    if let Some(home) = env.get("PACER_HOME") {
        let own = format!("{}/worktrees/", home.trim_end_matches('/'));
        // TS: p.slice(own.length).split("/")[1] — the worktree path is
        // `<home>/worktrees/<repo>/<taskId>`.
        if let Some(rest) = cwd.strip_prefix(&own)
            && let Some(id) = rest.split('/').nth(1)
            && is_task_id(id)
        {
            return true;
        }
    }
    const ORCA: &str = "/orca/workspaces/";
    if let Some(index) = cwd.find(ORCA) {
        let mut parts = cwd[index + ORCA.len()..].split('/');
        let _ = parts.next();
        if let Some(dir) = parts.next()
            && let Some(id) = dir.strip_prefix("pacer-")
            && id.len() > 22
            && id.as_bytes()[22] == b'-'
            && is_task_id(&id[..22])
        {
            return true;
        }
    }
    false
}

/// `isExecutorSession` (`src/install/role.ts:18-30`). The owner bearer carries
/// no caller role, so the CLI must also recognise task and Orca worktrees.
pub fn is_executor_session(env: &Env) -> bool {
    executor_session_in(env, &std::env::current_dir().unwrap_or_default())
}

/// `assertCallerCanInvoke` (`src/api/caller-policy.ts:41-72`), scoped to the
/// operations these commands can issue. The refusal is returned before connect.
pub fn caller_refusal(env: &Env, op: &str) -> Option<&'static str> {
    if env
        .get("PACER_RUN_GRANT")
        .is_some_and(|grant| !grant.is_empty())
        || env
            .get("PACER_ROLE")
            .is_some_and(|role| role == "orchestrator")
    {
        return Some(
            "PACER_ROLE=orchestrator: only run-grant operations are allowed on this turn.",
        );
    }
    if !is_executor_session(env) {
        return None;
    }
    match op {
        "desktop.update.status" => None,
        name if name.starts_with("desktop.update.") => {
            Some("PACER_ROLE=executor: upgrades are not allowed from a delegated task.")
        }
        "machine.set" | "machine.rotate" => Some(
            "PACER_ROLE=executor: renaming or rotating this machine is for the operator, not executor sessions.",
        ),
        "discovery.set" | "discovery.respond" | "discovery.network.set" => Some(
            "PACER_ROLE=executor: pairing and LAN discovery settings are for the operator, not executor sessions.",
        ),
        "session.create" | "session.resume" => Some(
            "PACER_ROLE=executor: pacer executors cannot delegate onward; complete the assigned task directly.",
        ),
        _ => None,
    }
}
