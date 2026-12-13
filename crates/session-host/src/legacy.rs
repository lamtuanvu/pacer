//! Escalation for a still-live pre-native TS host (no authenticated stop channel).
use pacer_admission::WorkLease;
use pacer_sessions::{process_evidence::Evidence, version::read_session_version};
use std::{fs, io, path::Path, time::UNIX_EPOCH};

pub(crate) fn child_group(dir: &Path, host: i32) -> io::Result<i32> {
    let refused =
        || io::Error::other("Legacy child identity unavailable or changed; refusing escalation");
    let child: i32 = fs::read_to_string(dir.join("child"))?
        .trim()
        .parse()
        .map_err(|_| refused())?;
    if child <= 1 {
        return Err(refused());
    }
    // RUST-7 planner decision: the captured TS host launches exactly one agent.
    // Birth bounds cannot distinguish siblings; any second direct group leader
    // makes attribution ambiguous, even if it fails the other child checks.
    let output = std::process::Command::new("/bin/ps")
        .args(["-axo", "pid=,ppid=,pgid="])
        .output()?;
    if !output.status.success() {
        return Err(refused());
    }
    let mut leaders = Vec::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let fields = line
            .split_whitespace()
            .map(str::parse::<i32>)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| refused())?;
        if fields.len() != 3 {
            return Err(refused());
        }
        if fields[1] == host && fields[0] == fields[2] {
            leaders.push(fields[0]);
        }
    }
    if leaders != [child] {
        return Err(io::Error::other(
            "Legacy child is not the sole direct child group leader; refusing escalation",
        ));
    }
    let saved = read_session_version(dir)
        .and_then(|v| v.identity)
        .ok_or_else(refused)?;
    let current = WorkLease::process_identity(child as u32).ok_or_else(refused)?;
    let evidence = Evidence::read(child)?;
    let start: f64 = fs::read_to_string(dir.join("started"))?
        .trim()
        .parse()
        .map_err(|_| refused())?;
    let recorded = fs::metadata(dir.join("child"))?
        .modified()?
        .duration_since(UNIX_EPOCH)
        .map_err(|_| refused())?
        .as_secs_f64();
    // TS writes no exact child birth record: mirror supervisor/orphan.ts's
    // birthMatchesRun bounds, together with the TS host's recorded boot session.
    let (birth, precision) = birth_seconds(&current.2).ok_or_else(refused)?;
    if saved.pid != host as u64
        || current.1 != saved.boot_id
        || evidence.parent != host
        || evidence.group != child
        || !start.is_finite()
        || start <= 0.0
        || birth < start - precision
        || birth > recorded + precision
    {
        return Err(refused());
    }
    Ok(child)
}

#[cfg(target_os = "macos")]
fn birth_seconds(birth: &str) -> Option<(f64, f64)> {
    let (seconds, micros) = birth.split_once(':')?;
    Some((
        seconds.parse::<f64>().ok()? + micros.parse::<f64>().ok()? / 1_000_000.0,
        0.0,
    ))
}

#[cfg(target_os = "linux")]
fn birth_seconds(birth: &str) -> Option<(f64, f64)> {
    let stat = fs::read_to_string("/proc/stat").ok()?;
    let boot: f64 = stat
        .lines()
        .find_map(|l| l.strip_prefix("btime "))?
        .parse()
        .ok()?;
    let output = std::process::Command::new("getconf")
        .arg("CLK_TCK")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let ticks: f64 = String::from_utf8(output.stdout).ok()?.trim().parse().ok()?;
    if !ticks.is_finite() || ticks <= 0.0 {
        return None;
    }
    Some((boot + birth.parse::<f64>().ok()? / ticks, 1.0 + 1.0 / ticks))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn birth_seconds(_: &str) -> Option<(f64, f64)> {
    None
}
