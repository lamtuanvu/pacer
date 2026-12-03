//! Port of `src/supervisor/run.ts:34-41, 105-137` (`RunState`, `wrapperAlive`, `readRun`).
use crate::{reports::read_report, version::read_session_version};
use serde::Serialize;
use std::{
    fs,
    path::Path,
    process::{Command, Stdio},
};

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunState {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub controller: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_minor: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interactive: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report: Option<serde_json::Value>,
    #[serde(serialize_with = "crate::json_number::serialize_optional_js_f64")]
    pub last_input_at: Option<f64>,
    #[serde(serialize_with = "crate::json_number::serialize_optional_js_f64")]
    pub last_human_input_at: Option<f64>,
    pub pid: Option<i64>,
    #[serde(serialize_with = "crate::json_number::serialize_optional_js_f64")]
    pub started_at: Option<f64>,
    pub exit: Option<i64>,
    pub stdout_bytes: u64,
    pub stderr_bytes: u64,
    #[serde(serialize_with = "crate::json_number::serialize_optional_js_f64")]
    pub last_output_at: Option<f64>,
    pub alive: bool,
}

fn read_finite_f64(path: &Path) -> Option<f64> {
    let text = fs::read_to_string(path).ok()?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let value: f64 = trimmed.parse().ok()?;
    value.is_finite().then_some(value)
}

fn read_integral_i64(path: &Path) -> Option<i64> {
    let value = read_finite_f64(path)?;
    if value.fract() == 0.0 && value >= i64::MIN as f64 && value <= i64::MAX as f64 {
        Some(value as i64)
    } else {
        None
    }
}

fn file_size(path: &Path) -> u64 {
    fs::metadata(path).map_or(0, |meta| meta.len())
}

fn file_mtime_secs(path: &Path) -> Option<f64> {
    let meta = fs::metadata(path).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // Match Node/Bun `statSync(path).mtimeMs / 1000` floating-point calculation.
        Some((meta.mtime() as f64 * 1000.0 + meta.mtime_nsec() as f64 / 1_000_000.0) / 1000.0)
    }
    #[cfg(not(unix))]
    {
        use std::time::UNIX_EPOCH;
        meta.modified()
            .ok()?
            .duration_since(UNIX_EPOCH)
            .ok()
            .map(|d| d.as_secs_f64())
    }
}

/// True only when `pid` is alive AND its command line matches this run's wrapper.
pub fn wrapper_alive(pid: i64, dir: &Path) -> bool {
    #[cfg(unix)]
    {
        let Some(raw) = i32::try_from(pid).ok().filter(|&p| p > 0) else {
            return false;
        };
        match nix::sys::signal::kill(nix::unistd::Pid::from_raw(raw), None) {
            Ok(()) | Err(nix::errno::Errno::EPERM) => {}
            Err(_) => return false,
        }
    }
    #[cfg(not(unix))]
    if pid <= 0 {
        return false;
    }
    let pid_text = pid.to_string();
    let Ok(output) = Command::new("ps")
        .args(["-o", "command=", "-p", &pid_text])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    let command = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let run_sh = dir.join("run.sh");
    let session_suffix = format!("_session {}", dir.to_string_lossy());
    command.contains(run_sh.to_string_lossy().as_ref()) || command.ends_with(&session_suffix)
}

pub fn read_run(dir: &Path) -> RunState {
    let pid = read_integral_i64(&dir.join("pid"));
    let exit = read_integral_i64(&dir.join("exit"));
    let out = dir.join("stdout");
    let err = dir.join("stderr");
    let stdout_bytes = file_size(&out);
    let stderr_bytes = file_size(&err);
    let last_output_at = [
        (stdout_bytes > 0).then(|| file_mtime_secs(&out)).flatten(),
        (stderr_bytes > 0).then(|| file_mtime_secs(&err)).flatten(),
        file_mtime_secs(&dir.join("session.activity")),
    ]
    .into_iter()
    .flatten()
    .reduce(f64::max);

    let raw_controller = fs::read_to_string(dir.join("session.state"))
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|state| state.get("controller")?.as_str().map(str::to_owned));

    let is_interactive = dir.join("interactive.json").exists();
    let controller = raw_controller.filter(|c| is_interactive && !c.is_empty());
    let session_minor = if is_interactive {
        read_session_version(dir)
            .map(|v| v.versions[1])
            .filter(|m| *m > 0)
    } else {
        None
    };
    let (interactive, report) = if is_interactive {
        let report_value = match read_report(dir) {
            Some(r) => serde_json::to_value(r).unwrap_or(serde_json::Value::Null),
            None => serde_json::Value::Null,
        };
        (Some(true), Some(report_value))
    } else {
        (None, None)
    };
    let alive = exit.is_none() && pid.is_some_and(|p| wrapper_alive(p, dir));

    RunState {
        controller,
        session_minor,
        interactive,
        report,
        last_input_at: read_mtime_field(dir, "session.input"),
        last_human_input_at: read_mtime_field(dir, "session.human-input"),
        pid,
        started_at: read_finite_f64(&dir.join("started")),
        exit,
        stdout_bytes,
        stderr_bytes,
        last_output_at,
        alive,
    }
}

fn read_mtime_field(dir: &Path, name: &str) -> Option<f64> {
    file_mtime_secs(&dir.join(name))
}
