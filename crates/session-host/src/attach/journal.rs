//! Read-only local viewer for a structured attempt. It never connects to the wrapper's
//! control socket or opens agent stdin. PTY recordings retain the existing attach path.
#![allow(clippy::result_large_err)]

use pacer_foundation::{Ctx, api::CoreError};
use pacer_sessions::dirs::{session_attempt_directory, session_directory};
use pacer_store::TaskStore;
use serde_json::Value;
use std::{
    fs::File,
    io::{self, BufRead, BufReader, Seek, Write},
    path::{Path, PathBuf},
    time::Duration,
};

pub const NO_PTY: &str = "This attempt has no PTY recording (enable execution.session: pty)";

/// A journal can still be waiting for the wrapper's first message at attach time.
pub fn available(dir: &Path) -> bool {
    if dir.join("session.log").exists() || dir.join("session.ckpt").exists() {
        return false;
    }
    dir.join("protocol.jsonl").is_file()
        || std::fs::read(dir.join("launch.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .is_some_and(|launch| launch["driver"].is_string())
}

/// Resolve the same current alias / historical attempt as session info. Unmirrored remote
/// attempts and terminals are left to the existing PTY resolver and its refusals.
pub fn directory(ctx: &Ctx, id: &str, attempt: Option<u64>) -> Result<Option<PathBuf>, CoreError> {
    if !pacer_store::is_task_id(id) {
        return Ok(None);
    }
    let dir = match attempt {
        Some(n) => session_attempt_directory(ctx, id, n)?,
        None => session_directory(ctx, id)?,
    };
    Ok(dir.filter(|dir| available(dir)))
}

/// Follow only the selected running attempt. A retry, takeover, recovery settlement or
/// removed task ends this viewer rather than silently switching it to a different journal.
pub fn live(ctx: &Ctx, id: &str, dir: &Path) -> io::Result<bool> {
    if dir.join("exit").exists() {
        return Ok(false);
    }
    let mut store = TaskStore::open(&ctx.pacer_home).map_err(io::Error::other)?;
    let Some(task) = store.read(id).map_err(io::Error::other)? else {
        return Ok(false);
    };
    if task["state"] != "running" {
        return Ok(false);
    }
    let current = session_directory(ctx, id).map_err(io::Error::other)?;
    Ok(current.as_deref() == Some(dir))
}

/// Retain a partial final line until the writer completes it. Re-encode JSON so an agent's
/// terminal escape/control characters remain escaped rather than controlling the viewer.
fn drain(reader: &mut BufReader<File>, out: &mut impl Write) -> io::Result<()> {
    loop {
        let start = reader.stream_position()?;
        let mut bytes = Vec::new();
        if reader.read_until(b'\n', &mut bytes)? == 0 {
            break;
        }
        if bytes.last() != Some(&b'\n') {
            reader.seek(io::SeekFrom::Start(start))?;
            break;
        }
        let line: Value = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
        serde_json::to_writer(&mut *out, &line).map_err(io::Error::other)?;
        out.write_all(b"\n")?;
    }
    out.flush()
}

/// Replay immediately when requested or settled; otherwise tail with a bounded polling
/// interval. The store is checked before the final drain so settlement cannot lose its tail.
pub async fn attach(
    ctx: &Ctx,
    id: &str,
    dir: &Path,
    replay: bool,
    out: &mut impl Write,
) -> io::Result<i32> {
    let mut reader = None;
    loop {
        let following = !replay && live(ctx, id, dir)?;
        if reader.is_none() {
            match File::open(dir.join("protocol.jsonl")) {
                Ok(file) => reader = Some(BufReader::new(file)),
                Err(error) if error.kind() == io::ErrorKind::NotFound && following => {}
                Err(error) => return Err(error),
            }
        }
        if let Some(reader) = &mut reader {
            drain(reader, out)?;
        }
        if !following {
            return Ok(0);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn partial_tail_is_retained_and_control_bytes_stay_escaped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("protocol.jsonl");
        std::fs::write(&path, b"{\"seq\":1,\"msg\":\"\\u001b[2J\"}\n{\"seq\":2").unwrap();
        let mut reader = BufReader::new(File::open(&path).unwrap());
        let mut out = Vec::new();
        drain(&mut reader, &mut out).unwrap();
        assert!(!out.contains(&27));
        assert_eq!(out.iter().filter(|b| **b == b'\n').count(), 1);
        let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        file.write_all(b"}\n").unwrap();
        drain(&mut reader, &mut out).unwrap();
        assert_eq!(out.iter().filter(|b| **b == b'\n').count(), 2);
        assert!(String::from_utf8(out).unwrap().ends_with("{\"seq\":2}\n"));
    }
}
