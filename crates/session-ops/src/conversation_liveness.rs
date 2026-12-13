//! One fail-closed liveness decision for end, recovery and resume.
#![allow(clippy::result_large_err)]
use pacer_foundation::{Ctx, api::CoreError, fsutil::write_private};
use std::{
    path::Path,
    process::{Command, Stdio},
};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Liveness {
    Alive(i64),
    Dead,
    Unknown,
}

pub(crate) fn observe(ctx: &Ctx, dir: &Path, pid: Option<i64>) -> Result<Liveness, CoreError> {
    let marker = dir.join("conversation-missing");
    let output = Command::new("ps")
        .args(["-ww", "-axo", "pid=,command="])
        .env_clear()
        .envs(&ctx.env)
        .stdin(Stdio::null())
        .output();
    let output = match output {
        Ok(output) if output.status.success() => output,
        _ => {
            remove_marker(&marker)?;
            return Ok(Liveness::Unknown);
        }
    };
    let table = String::from_utf8_lossy(&output.stdout);
    let mut saved_present = false;
    for line in table.lines() {
        let Some((number, command)) = line.trim().split_once(char::is_whitespace) else {
            continue;
        };
        let Some(found) = number.parse::<i64>().ok() else {
            continue;
        };
        saved_present |= pid == Some(found);
        if command.contains(dir.join("run.sh").to_string_lossy().as_ref())
            || command
                .trim_end()
                .ends_with(&format!("_session {}", dir.display()))
        {
            remove_marker(&marker)?;
            return Ok(Liveness::Alive(found));
        }
    }
    // A saved PID with another command may be between fork and exec or reused.
    if saved_present {
        remove_marker(&marker)?;
        return Ok(Liveness::Unknown);
    }
    let key = pid.map_or_else(|| "missing".into(), |pid| pid.to_string());
    if std::fs::read_to_string(&marker).ok().as_deref() == Some(&key) {
        return Ok(Liveness::Dead);
    }
    write_private(&marker, key.as_bytes()).map_err(super::conversation::internal)?;
    Ok(Liveness::Unknown)
}
fn remove_marker(path: &Path) -> Result<(), CoreError> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(super::conversation::internal(e)),
    }
}
