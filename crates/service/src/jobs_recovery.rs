//! Start-up recovery of interrupted jobs (`src/jobs/registry.ts:119-140`).
//!
//! The Rust service runs this once, before the Core child starts, so a job whose
//! serving process died during a restart is settled before Core can observe it.
//! `update.apply` jobs whose `Restart` step names this version are left alone:
//! the narrowed TypeScript `recoverJobs` handles that upgrade handover.
//!
//! Writes use the same `jobs` lock, the same 0600 atomic replace and the same
//! redacted `job` entity publication as the TypeScript registry.

use pacer_foundation::{
    Ctx,
    lock::{LockOptions, with_lock},
};
use pacer_lifecycle::jobs::{self, Recovery};
use serde_json::{Value, json};
use std::{fs, path::Path};

/// The build define first, then the workspace `package.json` (`currentVersion()`).
fn current_version() -> &'static str {
    static VERSION: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    VERSION
        .get_or_init(|| {
            option_env!("PACER_BUILD_VERSION")
                .map(str::to_owned)
                .or_else(|| {
                    serde_json::from_str::<Value>(include_str!("../../../package.json"))
                        .ok()
                        .and_then(|pkg| pkg["version"].as_str().map(str::to_owned))
                })
                .unwrap_or_else(|| "0.0.0-dev".into())
        })
        .as_str()
}

fn directory(ctx: &Ctx) -> std::path::PathBuf {
    ctx.pacer_home.join("state").join("jobs")
}

fn pid_alive(pid: f64) -> bool {
    if !jobs::query_pid(pid) {
        return false;
    }
    #[cfg(unix)]
    {
        use nix::sys::signal::kill;
        use nix::unistd::Pid;
        let Ok(pid) = i32::try_from(pid as i64) else {
            return false;
        };
        match kill(Pid::from_raw(pid), None) {
            Ok(()) => true,
            // EPERM means the process exists but belongs to another user.
            Err(nix::errno::Errno::EPERM) => true,
            Err(_) => false,
        }
    }
    #[cfg(not(unix))]
    {
        false
    }
}

fn read_jobs(ctx: &Ctx) -> Vec<(String, Value, std::path::PathBuf)> {
    let dir = directory(ctx);
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(id) = name.strip_suffix(".json") else {
            continue;
        };
        if !jobs::valid_id(id) {
            continue;
        }
        let Ok(bytes) = fs::read(&dir.join(&name)) else {
            continue;
        };
        let Ok(job) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        if !job.is_object() || !job["startedAt"].is_number() {
            continue;
        }
        out.push((id.to_owned(), job, entry.path()));
    }
    out
}

fn publish_change(ctx: &Ctx, job: &Value) {
    let env = json!(ctx.env);
    let Some(value) = jobs::published(job, &env) else {
        return;
    };
    let report = pacer_store::publish(
        ctx,
        &[json!({"type":"entity","data":{"kind":"job","id":job["id"],"value":value}})],
    );
    for error in report.errors {
        eprintln!("pacer: job recovery publication failed: {error}");
    }
}

fn save(ctx: &Ctx, path: &Path, job: &Value) -> Result<(), crate::LoopError> {
    let _ = ctx;
    pacer_foundation::fsutil::write_json_atomic(path, job)
        .map_err(|error| crate::LoopError::other(error.to_string()))
}

/// One recovery pass. Returns the ids that were marked failed/interrupted.
pub fn recover_jobs(ctx: &Ctx) -> Result<Vec<String>, crate::LoopError> {
    let ctx = ctx.clone();
    let version = current_version().to_owned();
    let result = with_lock(&ctx, "jobs", LockOptions::default(), || {
        let mut interrupted = Vec::new();
        for (id, job, path) in read_jobs(&ctx) {
            if job["state"] != "running" {
                continue;
            }
            // `after_restart` makes a matching update.apply restart a Handover:
            // Rust leaves it for Core's narrowed `recoverJobs` to finish.
            let (next, outcome) =
                jobs::recover(&job, ctx.now, &version, pid_alive(num(&job["pid"])), true);
            match outcome {
                Recovery::Unchanged | Recovery::Handover => continue,
                Recovery::Save => (),
            }
            save(&ctx, &path, &next)?;
            publish_change(&ctx, &next);
            interrupted.push(id);
        }
        Ok(interrupted)
    });
    result.map_err(crate::LoopError::from)?
}

fn num(value: &Value) -> f64 {
    value.as_f64().unwrap_or(f64::NAN)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use pacer_foundation::fsutil::write_json_atomic;
    use std::os::unix::fs::PermissionsExt;

    fn ctx(home: &std::path::Path) -> Ctx {
        Ctx::with(home.into(), home.into(), Default::default(), 1000.0)
    }

    fn store(ctx: &Ctx, id: &str, job: &Value) {
        write_json_atomic(&directory(ctx).join(format!("{id}.json")), job).unwrap();
    }

    fn read(ctx: &Ctx, id: &str) -> Value {
        let bytes = fs::read(directory(ctx).join(format!("{id}.json"))).unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[test]
    fn dead_pid_is_marked_interrupted_and_steps_settled() {
        let home = tempfile::tempdir().unwrap();
        let ctx = ctx(home.path());
        store(
            &ctx,
            "dead",
            &json!({
                "id":"dead","kind":"host.check","target":"box","state":"running",
                "steps":[{"name":"Check","state":"running"},{"name":"Report","state":"pending"}],
                "startedAt":10.0,"pid":99999999,"cancellable":false
            }),
        );
        assert_eq!(recover_jobs(&ctx).unwrap(), vec!["dead".to_owned()]);
        let job = read(&ctx, "dead");
        assert_eq!(job["state"], "failed");
        assert_eq!(job["error"]["code"], "interrupted");
        assert_eq!(
            job["error"]["message"],
            "pacer restarted while this was running"
        );
        assert_eq!(job["steps"][0]["state"], "failed");
        assert_eq!(job["steps"][1]["state"], "skipped");
        assert_eq!(job["endedAt"], json!(1000.0));
        let mode = fs::metadata(directory(&ctx).join("dead.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn live_pid_and_settled_jobs_are_untouched() {
        let home = tempfile::tempdir().unwrap();
        let ctx = ctx(home.path());
        let live = json!({
            "id":"live","kind":"host.check","target":"box","state":"running",
            "steps":[{"name":"Check","state":"running"}],"startedAt":10.0,
            "pid":std::process::id(),"cancellable":false
        });
        store(&ctx, "live", &live);
        let passed = json!({
            "id":"passed","kind":"host.check","target":"box","state":"passed",
            "steps":[{"name":"Check","state":"passed"}],"startedAt":10.0,
            "endedAt":20.0,"pid":99999999,"cancellable":false
        });
        store(&ctx, "passed", &passed);
        assert!(recover_jobs(&ctx).unwrap().is_empty());
        assert_eq!(read(&ctx, "live"), live);
        assert_eq!(read(&ctx, "passed"), passed);
    }

    #[test]
    fn update_restart_handover_is_left_to_core() {
        let home = tempfile::tempdir().unwrap();
        let ctx = ctx(home.path());
        let job = json!({
            "id":"upgrade","kind":"update.apply","target":"self","state":"running",
            "steps":[{"name":"Restart","state":"running","detail":current_version()}],
            "startedAt":10.0,"pid":99999999,"cancellable":false
        });
        store(&ctx, "upgrade", &job);
        assert!(recover_jobs(&ctx).unwrap().is_empty());
        assert_eq!(read(&ctx, "upgrade"), job);
    }

    #[test]
    fn secrets_are_redacted_in_the_published_entity() {
        let home = tempfile::tempdir().unwrap();
        let mut env = std::collections::HashMap::new();
        env.insert("MY_TOKEN".into(), "super-secret".into());
        let ctx = Ctx::with(home.path().into(), home.path().into(), env, 1000.0);
        let job = json!({
            "id":"secret","kind":"host.check","target":"box","state":"running",
            "steps":[{"name":"Check","state":"running","detail":"using super-secret"}],
            "startedAt":10.0,"pid":99999999,"cancellable":false
        });
        let published = jobs::published(&job, &json!(ctx.env)).unwrap();
        assert!(
            !serde_json::to_string(&published)
                .unwrap()
                .contains("super-secret")
        );
    }
}
