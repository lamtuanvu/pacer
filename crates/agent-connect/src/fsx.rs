//! Hashing, backup names and shell quoting, as `src/install/fsx.ts`.
use sha2::{Digest, Sha256};
use std::process::Command;

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(64), |mut out, b| {
            out.push_str(&format!("{b:02x}"));
            out
        })
}

/// `s.length` in JavaScript: UTF-16 code units. Snapshot sizes are recorded this way.
pub fn js_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `YYYYMMDD` and `HHMMSS` of `now` (Unix seconds) in local wall-clock time.
fn local_stamp(now: i64) -> (String, String) {
    let (flag, arg) = if cfg!(target_os = "macos") {
        ("-r", now.to_string())
    } else {
        ("-d", format!("@{now}"))
    };
    let out = Command::new("/bin/date")
        .args([flag, &arg, "+%Y%m%d-%H%M%S"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| s.len() == 15 && s.as_bytes()[8] == b'-');
    match out {
        Some(s) => (s[..8].to_string(), s[9..].to_string()),
        None => utc_stamp(now),
    }
}

fn utc_stamp(now: i64) -> (String, String) {
    let days = now.div_euclid(86_400);
    let secs = now.rem_euclid(86_400);
    // Civil-from-days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (
        format!("{y:04}{m:02}{d:02}"),
        format!("{:02}{:02}{:02}", secs / 3600, secs % 3600 / 60, secs % 60),
    )
}

/// `<path>.pacer-bak-YYYYMMDD-HHMMSS`, then `-2`, `-3`, ... while `exists` says taken.
pub fn backup_path(path: &str, now: i64, exists: &dyn Fn(&str) -> bool) -> String {
    let (day, time) = local_stamp(now);
    let base = format!("{path}.pacer-bak-{day}-{time}");
    let mut candidate = base.clone();
    let mut suffix = 2;
    while exists(&candidate) {
        candidate = format!("{base}-{suffix}");
        suffix += 1;
    }
    candidate
}

pub fn shq(s: &str) -> String {
    let plain = !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_/.:=@%+-".contains(&b));
    if plain {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

pub fn shell_command(argv: &[String]) -> String {
    argv.iter().map(|a| shq(a)).collect::<Vec<_>>().join(" ")
}
