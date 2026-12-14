//! Step 3 of the write-ahead order: start `pacer _attempt <dir>`.
//!
//! The wrapper alone gets its own session (A3, `POSIX_SPAWN_SETSID`); its
//! stdio is `/dev/null`; its environment is exactly `env`; keys go on fd 3.

use crate::error::{Result, invalid};
use crate::launch::Launch;
use crate::procs::Reaper;
use crate::spawn::{Isolation, Spawn, dev_null, high, spawn};
use std::collections::BTreeMap;
use std::os::fd::{AsFd, OwnedFd};
use std::path::Path;

pub struct Started {
    pub pid: i32,
}

/// `exe` is the `pacer` binary (or the test stand-in). `dir` was written by
/// [`crate::launch::prepare`]. `secrets` must be present exactly when
/// `launch.json` says so.
pub fn start_attempt(
    exe: &Path,
    dir: &Path,
    env: &BTreeMap<String, String>,
    secrets: Option<&BTreeMap<String, String>>,
    reaper: Option<&Reaper>,
) -> Result<Started> {
    let launch = Launch::read(dir)?;
    if launch.secrets != secrets.is_some() {
        return Err(invalid("launch.json and the secrets disagree"));
    }
    let frame = secrets.map(crate::secrets::encode).transpose()?;
    let null = high(OwnedFd::from(dev_null()?))?;
    let pipe = frame.as_ref().map(|_| std::io::pipe()).transpose()?;
    let (reader, writer) = match pipe {
        Some((r, w)) => (Some(high(OwnedFd::from(r))?), Some(w)),
        None => (None, None),
    };
    let argv = vec![
        exe.display().to_string(),
        "_attempt".to_string(),
        dir.display().to_string(),
    ];
    let env: Vec<(String, String)> = env.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    let mut fds = vec![(null.as_fd(), 0), (null.as_fd(), 1), (null.as_fd(), 2)];
    if let Some(reader) = &reader {
        fds.push((reader.as_fd(), 3));
    }
    let pid = spawn(&Spawn {
        exe,
        argv: &argv,
        env: &env,
        fds: &fds,
        isolation: Isolation::Session,
    })?;
    if let (Some(frame), Some(writer)) = (frame, writer) {
        crate::secrets::write_in_background(frame, writer);
    }
    if let Some(reaper) = reaper {
        reaper.register(pid.as_raw());
    }
    Ok(Started { pid: pid.as_raw() })
}
