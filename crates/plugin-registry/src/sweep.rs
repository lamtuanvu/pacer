//! Children that outlived a killed service.
//!
//! A plugin that reads its stdin ends when the service dies (stdin EOF) and the start gate
//! (S1.4) never starts one whose host is already gone. A plugin that ignores EOF would
//! survive a SIGKILL of the service, so each started child is recorded under
//! `run/plugins/<id>.json` (mode 0600, folder 0700) with its pid, its start time and its
//! entry. The next service start kills a recorded process only when the pid still has the
//! recorded start time and its command line still ends in the recorded entry, so a reused
//! pid is never signalled. Only the pid is signalled, never a process group.

use crate::guard;
use nix::{
    sys::signal::{Signal, kill},
    unistd::Pid,
};
use pacer_exec::procs;
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::Path,
};

fn path(pacer_home: &Path, id: &str) -> std::path::PathBuf {
    guard::run_dir(pacer_home).join(format!("{id}.json"))
}

/// Remember a started child. Failure to record is not a failure to start.
pub fn record(pacer_home: &Path, id: &str, pid: Option<u32>, entry: &Path) {
    let Some(pid) = pid else { return };
    let dir = guard::run_dir(pacer_home);
    let _ = fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir);
    // Without a start time the record can never be matched, so the sweep will not act on it.
    let birth = i32::try_from(pid)
        .ok()
        .and_then(procs::lookup)
        .and_then(|p| p.birth());
    let body =
        json!({"pid": pid, "birth": birth, "entry": entry.display().to_string()}).to_string();
    if let Ok(mut file) = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path(pacer_home, id))
    {
        let _ = file.write_all(body.as_bytes());
    }
}

pub fn forget(pacer_home: &Path, id: &str) {
    let _ = fs::remove_file(path(pacer_home, id));
}

pub fn forget_all(pacer_home: &Path) {
    if let Ok(listing) = fs::read_dir(guard::run_dir(pacer_home)) {
        for entry in listing.flatten() {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Kill recorded children still running; returns the ids killed.
pub fn sweep(pacer_home: &Path) -> Vec<String> {
    let mut killed = Vec::new();
    let Ok(listing) = fs::read_dir(guard::run_dir(pacer_home)) else {
        return killed;
    };
    for file in listing.flatten() {
        let name = file.file_name().to_string_lossy().into_owned();
        let Some(id) = name.strip_suffix(".json") else {
            continue;
        };
        let record: Value = fs::read(file.path())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or(Value::Null);
        let _ = fs::remove_file(file.path());
        let (Some(pid), Some(entry)) = (record["pid"].as_i64(), record["entry"].as_str()) else {
            continue;
        };
        let Ok(pid) = i32::try_from(pid) else {
            continue;
        };
        let Some(birth) = record["birth"].as_i64() else {
            continue;
        };
        if procs::lookup(pid).is_some_and(|p| {
            !p.is_dead() && p.birth() == Some(birth) && runs_entry(&p.command, entry)
        }) && kill(Pid::from_raw(pid), Signal::SIGKILL).is_ok()
        {
            killed.push(id.to_owned());
        }
    }
    killed
}

/// The command line is the entry itself, or ends in it as its own word (an interpreter
/// then the script, or the gate's last argument).
fn runs_entry(command: &str, entry: &str) -> bool {
    command == entry || command.ends_with(&format!(" {entry}"))
}
