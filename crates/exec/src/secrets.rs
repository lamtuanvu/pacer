//! Keys for the agent travel on fd 3, never in `launch.json`, the journal, logs
//! or the wrapper's own environment (SEC-2).
//!
//! Frame: `pacer-core-secrets/1 <len>\n<len bytes of JSON object>`. Names must
//! be `PACER_KEY_<NAME>`; values are strings. The wrapper puts them in the
//! agent's environment only.

use crate::error::{Result, invalid};
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::time::{Duration, Instant};

const MAGIC: &str = "pacer-core-secrets/1 ";
const MAX_BODY: usize = 64 * 1024;
const READ_TIMEOUT: Duration = Duration::from_secs(10);

pub fn valid_name(name: &str) -> bool {
    name.strip_prefix("PACER_KEY_").is_some_and(|rest| {
        !rest.is_empty()
            && rest
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
    })
}

/// Encode the frame the service writes into the secrets pipe.
pub fn encode(secrets: &BTreeMap<String, String>) -> Result<Vec<u8>> {
    for (name, value) in secrets {
        if !valid_name(name) || value.contains('\0') {
            return Err(invalid("a secret has an invalid name or value"));
        }
    }
    let body = serde_json::to_vec(secrets)?;
    if body.len() > MAX_BODY {
        return Err(invalid("secrets frame is over 64 KiB"));
    }
    let mut frame = format!("{MAGIC}{}\n", body.len()).into_bytes();
    frame.extend(body);
    Ok(frame)
}

fn read_exact_by(file: &mut File, buf: &mut [u8], deadline: Instant) -> Result<()> {
    let mut at = 0;
    while at < buf.len() {
        let left = deadline.saturating_duration_since(Instant::now());
        let ms = u16::try_from(left.as_millis().min(60_000)).unwrap_or(u16::MAX);
        let mut fds = [PollFd::new(file.as_fd(), PollFlags::POLLIN)];
        if poll(&mut fds, PollTimeout::from(ms))? == 0 {
            return Err(invalid("the secrets frame did not arrive in time"));
        }
        let n = file.read(&mut buf[at..])?;
        if n == 0 {
            return Err(invalid("the secrets frame ended early"));
        }
        at += n;
    }
    Ok(())
}

/// Read one frame from `file` (opened on `/dev/fd/3`).
pub fn read(file: &mut File) -> Result<BTreeMap<String, String>> {
    let deadline = Instant::now() + READ_TIMEOUT;
    let mut header = Vec::new();
    let mut byte = [0u8; 1];
    while header.last() != Some(&b'\n') {
        if header.len() > MAGIC.len() + 8 {
            return Err(invalid("malformed secrets frame header"));
        }
        read_exact_by(file, &mut byte, deadline)?;
        header.push(byte[0]);
    }
    let header = String::from_utf8_lossy(&header);
    let len: usize = header
        .strip_prefix(MAGIC)
        .and_then(|rest| rest.trim_end().parse().ok())
        .filter(|n| (1..=MAX_BODY).contains(n))
        .ok_or_else(|| invalid("malformed secrets frame header"))?;
    let mut body = vec![0u8; len];
    read_exact_by(file, &mut body, deadline)?;
    let map: BTreeMap<String, String> =
        serde_json::from_slice(&body).map_err(|_| invalid("malformed secrets frame body"))?;
    if map.iter().any(|(k, v)| !valid_name(k) || v.contains('\0')) {
        return Err(invalid("a secret has an invalid name or value"));
    }
    Ok(map)
}

/// Write the frame to the pipe from a short-lived thread (the pipe may be
/// smaller than the frame), then close it.
pub fn write_in_background(frame: Vec<u8>, mut writer: impl Write + Send + 'static) {
    std::thread::spawn(move || {
        let _ = writer.write_all(&frame);
    });
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_and_rejects_bad_names() {
        let mut m = BTreeMap::new();
        m.insert("PACER_KEY_K".to_string(), "sekret".to_string());
        let frame = encode(&m).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        std::fs::write(&path, &frame).unwrap();
        let mut f = File::open(&path).unwrap();
        assert_eq!(read(&mut f).unwrap(), m);
        m.insert("HOME".into(), "x".into());
        assert!(encode(&m).is_err());
    }

    #[test]
    fn a_short_frame_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        std::fs::write(&path, b"pacer-core-secrets/1 50\n{}").unwrap();
        assert!(read(&mut File::open(&path).unwrap()).is_err());
    }
}
