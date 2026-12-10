//! What keeps the assistant's tables and run directories honest, as one pass the service's scheduler runs
//! (the `assistant` loop in `pacer-server`): retention, settling of turns that were interrupted, and pruning of
//! conversation directories whose conversation is gone. It runs on a timer, never on a read or an ask.
use super::with_db;
use pacer_foundation::{Ctx, api::CoreError};
use pacer_store::assistant;
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

/// What one pass did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// Conversations removed by retention, with their turns and journal items. Usage rows stay.
    pub retained: usize,
    /// Turns that were `running` past the limit with no live process, now settled as interrupted.
    pub settled: usize,
    /// Conversation directories removed.
    pub pruned: usize,
}

/// Whether a process with this id exists. A process this one may not signal exists all the same.
fn pid_alive(pid: i64) -> bool {
    use nix::{errno::Errno, sys::signal::kill, unistd::Pid};
    let Ok(raw) = i32::try_from(pid) else {
        return false;
    };
    if raw <= 0 {
        return false;
    }
    matches!(kill(Pid::from_raw(raw), None), Ok(()) | Err(Errno::EPERM))
}

/// Where the executor backend keeps one working directory per conversation.
pub fn conversations_dir(ctx: &Ctx) -> PathBuf {
    ctx.pacer_home
        .join("runs")
        .join("assistant")
        .join("conversations")
}

/// A conversation id that can name a directory.
fn plain_name(name: &str) -> bool {
    (1..=128).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Removes one path without following a link out of the tree.
fn remove(path: &Path) -> bool {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(path).is_ok(),
        Ok(_) => std::fs::remove_file(path).is_ok(),
        Err(_) => false,
    }
}

/// The directories of conversations that no longer exist. A running ask-mode check keeps its own directory
/// (`selftest-*`) without a conversation row.
fn prune(ctx: &Ctx, live: &HashSet<String>) -> usize {
    let Ok(entries) = std::fs::read_dir(conversations_dir(ctx)) else {
        return 0;
    };
    entries
        .flatten()
        .filter_map(|entry| Some((entry.file_name().into_string().ok()?, entry.path())))
        .filter(|(name, _)| !live.contains(name) && !name.starts_with("selftest-"))
        .filter(|(_, path)| remove(path))
        .count()
}

/// The directories that go with `assistant.delete`: one conversation's, or all of them.
pub fn remove_dirs(ctx: &Ctx, id: Option<&str>) {
    match id {
        Some(id) if plain_name(id) => {
            remove(&conversations_dir(ctx).join(id));
        }
        Some(_) => {}
        None => {
            remove(&conversations_dir(ctx));
        }
    }
}

/// One pass at `ctx.now`, with the process-liveness test of this host.
///
/// # Errors
/// The store cannot be read or written, or the stored settings are not valid.
pub fn run(ctx: &Ctx) -> Result<Report, CoreError> {
    run_with(ctx, &pid_alive)
}

/// One pass with an injected liveness test.
///
/// # Errors
/// The store cannot be read or written, or the stored settings are not valid.
pub fn run_with(ctx: &Ctx, alive: &dyn Fn(i64) -> bool) -> Result<Report, CoreError> {
    let now = (ctx.now * 1000.0).floor() / 1000.0;
    let (retained, settled, live) = with_db(ctx, |db| {
        let settings = assistant::read_settings(db)?;
        let retained = match &settings {
            Some(s) => assistant::enforce_retention(
                db,
                now,
                s.retention("days"),
                s.retention("conversations"),
            )?,
            None => 0,
        };
        if retained > 0 {
            assistant::checkpoint(db);
        }
        let settled =
            assistant::settle_interrupted(db, now, assistant::INTERRUPTED_AFTER_S, alive)?;
        let live: HashSet<String> = assistant::conversation_ids(db)?.into_iter().collect();
        Ok((retained, settled.len(), live))
    })?;
    Ok(Report {
        retained,
        settled,
        pruned: prune(ctx, &live),
    })
}

/// The turn that holds the home's one live slot, if any (`running` and owned by a live process).
///
/// # Errors
/// The store cannot be read.
pub fn live_turn(ctx: &Ctx) -> Result<Option<String>, CoreError> {
    with_db(ctx, |db| {
        assistant::live_turn(db, ctx.now, assistant::INTERRUPTED_AFTER_S, pid_alive)
    })
}
