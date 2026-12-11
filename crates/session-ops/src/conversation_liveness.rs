//! TS `supervise.ts` requires two missing observations. Probe errors are unknown,
//! and a lost PID file is recovered from the task or a complete process table.
#![allow(clippy::result_large_err)]
use pacer_foundation::{Ctx, api::CoreError, fsutil::write_private};
use std::{
    path::Path,
    process::{Command, Stdio},
};

pub(crate) fn confirmed_dead(ctx: &Ctx, dir: &Path, pid: Option<i64>) -> Result<bool, CoreError> {
    let marker = dir.join("conversation-missing");
    let output = Command::new("ps")
        .args(["-ww", "-axo", "pid=,command="])
        .env_clear()
        .envs(&ctx.env)
        .stdin(Stdio::null())
        .output();
    let missing = match output {
        Ok(output) if output.status.success() => {
            let table = String::from_utf8_lossy(&output.stdout);
            // A known PID still present may be between fork and exec. For a lost
            // PID, identify the wrapper by its run directory, as TS does.
            !table.lines().any(|line| {
                let line = line.trim();
                let Some((number, command)) = line.split_once(char::is_whitespace) else {
                    return false;
                };
                pid.is_some_and(|pid| number.parse::<i64>().ok() == Some(pid))
                    || command.contains(dir.join("run.sh").to_string_lossy().as_ref())
                    || command
                        .trim_end()
                        .ends_with(&format!("_session {}", dir.display()))
            })
        }
        _ => {
            // An unsuccessful probe breaks the consecutive-dead sequence.
            remove_marker(&marker)?;
            return Ok(false);
        }
    };
    if !missing {
        remove_marker(&marker)?;
        return Ok(false);
    }
    let key = pid.map_or_else(|| "missing".into(), |pid| pid.to_string());
    if std::fs::read_to_string(&marker).ok().as_deref() == Some(&key) {
        return Ok(true);
    }
    write_private(&marker, key.as_bytes()).map_err(super::conversation::internal)?;
    Ok(false)
}
fn remove_marker(path: &Path) -> Result<(), CoreError> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(super::conversation::internal(e)),
    }
}
