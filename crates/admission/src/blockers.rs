//! Stored work that blocks a desktop update besides the leases: `storedBlockers` in
//! `src/update/desktop/blockers.ts`, read from raw evidence only (no task-status side
//! effects). D2 keeps the TypeScript rule: every running task record, every unfinished
//! run directory and every running operation blocks the reservation.
use crate::{
    liveness::run_finished,
    work::{Blocker, BlockerKind},
};
use serde_json::Value;
use std::{fs, path::Path};

/// `QUEUE_REASONS` in `packages/view-model/src/wire/task.ts`.
const QUEUE_REASONS: [&str; 6] = [
    "no_slot",
    "paused",
    "host_down",
    "waiting_retry",
    "machine_memory_pressure",
    "machine_load",
];
const TASK_STATES: [&str; 8] = [
    "queued",
    "running",
    "done",
    "partial",
    "failed",
    "limit",
    "stopped",
    "needs_input",
];
const JOB_KINDS: [&str; 5] = [
    "host.check",
    "runner.check",
    "host.repo.setup",
    "host.clean",
    "update.apply",
];
const JOB_STATES: [&str; 4] = ["running", "passed", "failed", "cancelled"];
/// Margin for clock steps between boot and a run's last write.
const BOOT_MARGIN_S: f64 = 300.0;
const MAX_SAFE: f64 = 9_007_199_254_740_991.0;

/// Directory entries; a missing directory has none, any other failure is an error.
fn entries(path: &Path) -> std::io::Result<Vec<String>> {
    match fs::read_dir(path) {
        Ok(read) => Ok(read
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

fn int(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .filter(|n| value.is_number() && n.is_finite() && n.fract() == 0.0 && n.abs() <= MAX_SAFE)
}

fn positive(value: &Value) -> bool {
    int(value).is_some_and(|n| n > 0.0)
}

fn finite(value: &Value) -> bool {
    value.as_f64().is_some_and(f64::is_finite)
}

fn optional(value: Option<&Value>, check: impl Fn(&Value) -> bool) -> bool {
    value.is_none_or(check)
}

fn nullish(value: Option<&Value>, check: impl Fn(&Value) -> bool) -> bool {
    value.is_none_or(|v| v.is_null() || check(v))
}

/// The zod `storedTask` shape: only the fields the decision reads, checked as strictly.
fn stored_task(task: &Value) -> bool {
    let brief = &task["brief"];
    task["id"].is_string()
        && task["state"]
            .as_str()
            .is_some_and(|s| TASK_STATES.contains(&s))
        && brief.is_object()
        && brief["goal"].is_string()
        && brief["repo"].is_string()
        && task["attempts"].is_array()
        && optional(task.get("title"), Value::is_string)
        && optional(task.get("queue"), |q| {
            q["reason"]
                .as_str()
                .is_some_and(|r| QUEUE_REASONS.contains(&r))
                && finite(&q["since"])
                && positive(&q["position"])
        })
        && nullish(task.get("run"), |r| {
            r["dir"].as_str().is_some_and(|d| !d.is_empty()) && positive(&r["attempt"])
        })
        && nullish(task.get("stopPending"), |s| positive(&s["attempt"]))
        && optional(task.get("runnerPid"), |p| int(p).is_some())
        && optional(task.get("childPid"), |p| int(p).is_some())
}

fn pid_alive(pid: f64) -> bool {
    pid > 1.0
        && pid <= f64::from(i32::MAX)
        && nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid as i32), None).is_ok_or_eperm()
}

trait OkOrEperm {
    fn is_ok_or_eperm(&self) -> bool;
}

impl OkOrEperm for nix::Result<()> {
    fn is_ok_or_eperm(&self) -> bool {
        matches!(self, Ok(()) | Err(nix::errno::Errno::EPERM))
    }
}

/// `isRecordedStopPending`: a stop whose attempt outcome is already on the record, with no
/// live runner or child.
pub fn recorded_stop_pending(task: &Value) -> bool {
    let Some(pending) = task.get("stopPending").filter(|p| !p.is_null()) else {
        return false;
    };
    if task["state"] != "running" {
        return false;
    }
    let recorded = task["attempts"].as_array().map_or(0, Vec::len) as f64;
    if pending["attempt"].as_f64().unwrap_or(0.0) > recorded {
        return false;
    }
    if task["run"]["attempt"]
        .as_f64()
        .is_some_and(|a| a > recorded)
    {
        return false;
    }
    let alive = |key: &str| task[key].as_f64().is_some_and(pid_alive);
    !(alive("runnerPid") || alive("childPid"))
}

/// Wall-clock seconds when this machine booted, or `None` when it cannot be read. Read on
/// every call: a stepped wall clock moves the value.
pub fn system_boot_time() -> Option<f64> {
    #[cfg(target_os = "macos")]
    {
        let out = std::process::Command::new("/usr/sbin/sysctl")
            .args(["-n", "kern.boottime"])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let rest = text.split("sec = ").nth(1)?;
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        digits.parse().ok()
    }
    #[cfg(target_os = "linux")]
    {
        let stat = fs::read_to_string("/proc/stat").ok()?;
        stat.lines()
            .find_map(|l| l.strip_prefix("btime "))
            .and_then(|s| s.trim().parse().ok())
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

fn mtime_s(path: &Path) -> Option<f64> {
    let modified = fs::metadata(path).ok()?.modified().ok()?;
    let since = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some(since.as_secs_f64())
}

/// A run whose files were all last written before this boot cannot still have a live
/// process. Within the clock-step margin every recorded pid must also be gone.
fn run_predates_boot(dir: &Path, boot: Option<f64>) -> bool {
    let Some(boot) = boot.filter(|b| b.is_finite()) else {
        return false;
    };
    let Ok(names) = entries(dir) else {
        return false;
    };
    if names.is_empty() {
        return false;
    }
    let mut newest = f64::MIN;
    for name in &names {
        match mtime_s(&dir.join(name)) {
            Some(m) => newest = newest.max(m),
            None => return false,
        }
    }
    if newest >= boot {
        return false;
    }
    if newest < boot - BOOT_MARGIN_S {
        return true;
    }
    let recorded: Vec<&str> = ["pid", "child"]
        .into_iter()
        .filter(|n| names.iter().any(|x| x == n))
        .collect();
    !recorded.is_empty()
        && recorded.iter().all(|name| {
            // A plain pid, or the native wrapper's JSON `child` record (as R46's lease probe).
            let pid = fs::read_to_string(dir.join(name))
                .ok()
                .and_then(|t| crate::liveness::recorded_pid(&t))
                .map(|p| p as f64);
            pid.is_some_and(|p| p.fract() == 0.0 && p > 1.0 && p <= MAX_SAFE && !pid_alive(p))
        })
}

fn blocker(kind: BlockerKind, id: impl Into<String>, label: impl Into<String>) -> Blocker {
    Blocker {
        kind,
        id: id.into(),
        label: label.into(),
    }
}

fn stored_job(job: &Value) -> bool {
    job["id"].is_string()
        && job["kind"].as_str().is_some_and(|k| JOB_KINDS.contains(&k))
        && job["state"]
            .as_str()
            .is_some_and(|s| JOB_STATES.contains(&s))
        && positive(&job["pid"])
        && finite(&job["startedAt"])
        && job["steps"].is_array()
}

/// Stored blockers under `home`, using `boot` (seconds) to discard runs from before this boot.
/// An unreadable task or job record blocks as "needs recovery"; an unreadable directory is an
/// error, so the caller refuses rather than reserving over evidence it could not read.
pub fn stored_blockers_at(home: &Path, boot: Option<f64>) -> std::io::Result<Vec<Blocker>> {
    let mut out = Vec::new();
    let tasks = home.join("tasks");
    for name in entries(&tasks)? {
        let Some(id) = name.strip_suffix(".json") else {
            continue;
        };
        let parsed = fs::read(tasks.join(&name))
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .filter(|t| stored_task(t) && t["id"] == id);
        let Some(task) = parsed else {
            out.push(blocker(BlockerKind::Task, id, "Task state needs recovery"));
            continue;
        };
        if recorded_stop_pending(&task) {
            continue;
        }
        let state = task["state"].as_str().unwrap_or("");
        if state == "running" || (state == "queued" && task.get("queue").is_none()) {
            let label = task["title"].as_str().unwrap_or(id).to_owned();
            out.push(blocker(BlockerKind::Task, id, label));
        }
    }
    let runs = home.join("runs");
    for task in entries(&runs)? {
        let root = runs.join(&task);
        if !root.is_dir() {
            continue;
        }
        for attempt in entries(&root)? {
            // A workflow run's evidence and artifact files are agent data, never attempts.
            if task.starts_with("run_") && (attempt == "evidence" || attempt == "artifacts") {
                continue;
            }
            let dir = root.join(&attempt);
            if run_finished(&dir) || run_predates_boot(&dir, boot) {
                continue;
            }
            if dir.join("pid").exists() || dir.join("session.json").exists() {
                out.push(blocker(
                    BlockerKind::Session,
                    format!("{task}/{attempt}"),
                    format!("Session {task}"),
                ));
            }
        }
    }
    let jobs = home.join("state").join("jobs");
    for name in entries(&jobs)? {
        let Some(id) = name.strip_suffix(".json") else {
            continue;
        };
        let parsed = fs::read(jobs.join(&name))
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .filter(|j| stored_job(j) && j["id"] == id);
        match parsed {
            None => out.push(blocker(
                BlockerKind::Operation,
                id,
                "Operation state needs recovery",
            )),
            Some(job) if job["state"] == "running" => {
                let kind = job["kind"].as_str().unwrap_or(id).to_owned();
                out.push(blocker(BlockerKind::Operation, id, kind));
            }
            Some(_) => {}
        }
    }
    Ok(out)
}

/// [`stored_blockers_at`] with this machine's boot time.
pub fn stored_blockers(home: &Path) -> std::io::Result<Vec<Blocker>> {
    stored_blockers_at(home, system_boot_time())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn home() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    fn write(path: &Path, value: &Value) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, value.to_string()).unwrap();
    }

    fn task(id: &str, state: &str, extra: Value) -> Value {
        let mut t = json!({"id": id, "state": state,
            "brief": {"goal": "g", "repo": "r"}, "attempts": []});
        t.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        t
    }

    #[test]
    fn running_and_unqueued_tasks_block_and_bad_records_need_recovery() {
        let h = home();
        let dir = h.path().join("tasks");
        write(
            &dir.join("a.json"),
            &task("a", "running", json!({"title": "A"})),
        );
        write(&dir.join("b.json"), &task("b", "queued", json!({})));
        write(
            &dir.join("c.json"),
            &task(
                "c",
                "queued",
                json!({"queue": {"reason": "no_slot", "since": 1, "position": 1}}),
            ),
        );
        write(&dir.join("d.json"), &task("d", "done", json!({})));
        write(&dir.join("e.json"), &task("other", "running", json!({})));
        fs::write(dir.join("f.json"), "{").unwrap();
        let mut got: Vec<(String, String)> = stored_blockers_at(h.path(), None)
            .unwrap()
            .into_iter()
            .map(|b| (b.id, b.label))
            .collect();
        got.sort();
        assert_eq!(
            got,
            vec![
                ("a".into(), "A".into()),
                ("b".into(), "b".into()),
                ("e".into(), "Task state needs recovery".into()),
                ("f".into(), "Task state needs recovery".into()),
            ]
        );
    }

    #[test]
    fn a_recorded_stop_does_not_block() {
        let h = home();
        write(
            &h.path().join("tasks/a.json"),
            &task(
                "a",
                "running",
                json!({"attempts": [{}], "stopPending": {"attempt": 1}}),
            ),
        );
        assert!(stored_blockers_at(h.path(), None).unwrap().is_empty());
    }

    #[test]
    fn unfinished_runs_block_until_their_receipt_and_workflow_evidence_never_does() {
        let h = home();
        let run = h.path().join("runs/t-1/1");
        fs::create_dir_all(&run).unwrap();
        fs::write(run.join("pid"), "999999").unwrap();
        fs::create_dir_all(h.path().join("runs/run_x/evidence")).unwrap();
        fs::write(h.path().join("runs/run_x/evidence/pid"), "1").unwrap();
        let got = stored_blockers_at(h.path(), None).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].kind, BlockerKind::Session);
        assert_eq!(got[0].id, "t-1/1");
        fs::write(run.join("exit"), "0").unwrap();
        assert!(stored_blockers_at(h.path(), None).unwrap().is_empty());
    }

    #[test]
    fn a_run_written_long_before_this_boot_does_not_block() {
        let h = home();
        let run = h.path().join("runs/t-1/1");
        fs::create_dir_all(&run).unwrap();
        fs::write(run.join("session.json"), "{}").unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        assert!(
            stored_blockers_at(h.path(), Some(now + 10_000.0))
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            stored_blockers_at(h.path(), Some(now - 10_000.0))
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn a_native_run_written_just_before_this_boot_with_its_processes_gone_does_not_block() {
        // N4: within the clock-step margin every recorded pid must be gone; the native
        // wrapper's `child` is a JSON record and is read like R46's lease probe reads it.
        let h = home();
        let run = h.path().join("runs/t-1/1");
        fs::create_dir_all(&run).unwrap();
        fs::write(run.join("pid"), "999999").unwrap();
        fs::write(
            run.join("child"),
            r#"{"pid":999998,"pgid":999998,"birth":1,"lstart":"x","at":1}"#,
        )
        .unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        // Booted 60 s after the files were written: inside the margin.
        assert!(
            stored_blockers_at(h.path(), Some(now + 60.0))
                .unwrap()
                .is_empty()
        );
        // A live agent named by the record still blocks.
        fs::write(
            run.join("child"),
            format!(r#"{{"pid":{},"birth":1}}"#, std::process::id()),
        )
        .unwrap();
        assert_eq!(
            stored_blockers_at(h.path(), Some(now + 60.0))
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn running_jobs_block_and_bad_jobs_need_recovery() {
        let h = home();
        let jobs = h.path().join("state/jobs");
        let job = |id: &str, state: &str| {
            json!({"id": id, "kind": "host.check", "state": state, "pid": 5,
                "startedAt": 1.5, "steps": []})
        };
        write(&jobs.join("j1.json"), &job("j1", "running"));
        write(&jobs.join("j2.json"), &job("j2", "passed"));
        fs::write(jobs.join("j3.json"), "[]").unwrap();
        let mut got: Vec<(String, String)> = stored_blockers_at(h.path(), None)
            .unwrap()
            .into_iter()
            .map(|b| (b.id, b.label))
            .collect();
        got.sort();
        assert_eq!(
            got,
            vec![
                ("j1".into(), "host.check".into()),
                ("j3".into(), "Operation state needs recovery".into()),
            ]
        );
    }

    #[test]
    fn boot_time_is_in_the_past() {
        if let Some(boot) = system_boot_time() {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs_f64();
            assert!(boot > 0.0 && boot < now);
        }
    }
}
