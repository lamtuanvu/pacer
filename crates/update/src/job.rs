//! Persistent update jobs, owned by a detached helper rather than the serving process.
use crate::{native::Native, options::Options, replace, runner};
use pacer_decisions::jobs;
use pacer_foundation::{
    Ctx,
    fsutil::write_private,
    lock::{LockOptions, with_lock},
};
use pacer_install::guard::{Guard, RealInstall};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

fn path(ctx: &Ctx, id: &str) -> Result<PathBuf, String> {
    if !jobs::valid_id(id) {
        return Err("invalid job id".into());
    }
    Ok(ctx.pacer_home.join("state/jobs").join(format!("{id}.json")))
}
fn read(ctx: &Ctx, id: &str) -> Result<Value, String> {
    serde_json::from_slice(&fs::read(path(ctx, id)?).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())
}
fn save(ctx: &Ctx, job: &Value) -> Result<(), String> {
    let id = job["id"].as_str().ok_or("job has no id")?;
    write_private(&path(ctx, id)?, job.to_string().as_bytes()).map_err(|e| e.to_string())?;
    let env = json!(ctx.env);
    if let Some(value) = jobs::published(job, &env) {
        let _ = pacer_store::publish(
            ctx,
            &[json!({"type":"entity","data":{"kind":"job","id":id,"value":value}})],
        );
    }
    Ok(())
}
fn guard_home(ctx: &Ctx) -> Result<(), String> {
    Guard::new(RealInstall::of_account().map_err(|e| e.to_string())?, false)
        .check_path(&ctx.pacer_home, "write update job")
        .map_err(|e| e.to_string())
}
fn lock_options() -> LockOptions {
    LockOptions {
        timeout: Duration::from_secs(1),
        ..LockOptions::default()
    }
}

struct Lease(Option<pacer_admission::WorkLease>);
impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(lease) = self.0.take() {
            let _ = lease.finish();
        }
    }
}

pub fn start(ctx: &Ctx, target: &Path, current: &str) -> Result<Value, String> {
    guard_home(ctx)?;
    replace::guard_target(target)?;
    let id = uuid::Uuid::new_v4().to_string();
    let work = pacer_admission::begin_work(
        &ctx.pacer_home,
        pacer_admission::Blocker {
            kind: pacer_admission::BlockerKind::Operation,
            id: id.clone(),
            label: "update.apply".into(),
        },
    )
    .map_err(|e| e.to_string())?;
    let lease_id = work.id().to_owned();
    let mut lease = Lease(Some(work));
    let mut spawned = false;
    let job = with_lock(ctx, "jobs", lock_options(), || {
        if let Ok(entries) = fs::read_dir(ctx.pacer_home.join("state/jobs")) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let Some(existing) = name
                    .to_str()
                    .and_then(|n| n.strip_suffix(".json"))
                    .filter(|id| jobs::valid_id(id))
                else {
                    continue;
                };
                let Ok(mut job) = read(ctx, existing) else {
                    continue;
                };
                if job["kind"] != "update.apply" || job["state"] != "running" {
                    continue;
                }
                if alive(&job) {
                    return Ok(job);
                }
                fail(
                    ctx,
                    &mut job,
                    "interrupted",
                    "pacer restarted while this was running",
                )?;
            }
        }
        let steps: Vec<_> = runner::STEPS.iter().map(|s| json!(s)).collect();
        let mut job = jobs::create(
            &id,
            "update.apply",
            "pacer",
            &steps,
            ctx.now,
            f64::from(std::process::id()),
            false,
        );
        save(ctx, &job)?;
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let child = Command::new(exe)
            .args(["_update-apply", &id])
            .arg(target)
            .arg(current)
            .env_clear()
            .envs(&ctx.env)
            .env("HOME", &ctx.home)
            .env("PACER_HOME", &ctx.pacer_home)
            .env("PACER_LOGIN_ENV", "off")
            .env("PACER_UPDATE_JOB_LEASE", &lease_id)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn();
        let mut child = match child {
            Ok(child) => child,
            Err(e) => {
                fail(ctx, &mut job, "failed", &e.to_string())?;
                return Err(e.to_string());
            }
        };
        job["pid"] = json!(child.id());
        if let Err(e) = save(ctx, &job) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
        spawned = true;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(job)
    })
    .map_err(|e| e.to_string())??;
    if !spawned {
        return Ok(job);
    }
    // Reply only once the helper claimed admission. Its pending lease must not be
    // reclaimed when the service dies immediately after answering this operation.
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let mut latest = read(ctx, &id)?;
        if latest["steps"][0]["state"] != "pending" || latest["state"] != "running" {
            lease.0.take();
            return Ok(latest);
        }
        if !alive(&latest) {
            fail(
                ctx,
                &mut latest,
                "interrupted",
                "update helper exited before claiming its job",
            )?;
            return Err("update helper exited before claiming its job".into());
        }
        if Instant::now() >= deadline {
            return Err("update helper did not claim its job in time".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
fn alive(job: &Value) -> bool {
    job["pid"]
        .as_i64()
        .and_then(|p| i32::try_from(p).ok())
        .filter(|p| *p > 0)
        .is_some_and(|pid| {
            !matches!(
                nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None),
                Err(nix::errno::Errno::ESRCH)
            )
        })
}
fn fail(ctx: &Ctx, job: &mut Value, code: &str, message: &str) -> Result<(), String> {
    job["state"] = "failed".into();
    job["endedAt"] = json!(ctx.now);
    job["error"] = json!({"code":code,"message":message});
    settle(job);
    save(ctx, job)
}
fn settle(job: &mut Value) {
    let failed = job["state"] == "failed";
    if let Some(steps) = job["steps"].as_array_mut() {
        for step in steps {
            if step["state"] == "running" {
                step["state"] = if failed { "failed" } else { "skipped" }.into();
            }
            if step["state"] == "pending" {
                step["state"] = "skipped".into();
            }
        }
    }
}

/// Private CLI entry point. Refuse protected targets even if the job id is missing or forged.
pub fn child(ctx: &Ctx, args: &[String]) -> Result<(), String> {
    let [id, target, current] = args else {
        return Err("usage: pacer _update-apply <job> <target> <current>".into());
    };
    let target = Path::new(target);
    replace::guard_target(target)?;
    guard_home(ctx)?;
    crate::runner::preflight(ctx)?;
    if !crate::is_version(current) {
        return Err("invalid current version".into());
    }
    // Parent publishes this child's pid under jobs before releasing the lock.
    // A replay or another child cannot take ownership of an active job.
    let mut job = with_lock(ctx, "jobs", lock_options(), || {
        let job = read(ctx, id)?;
        if job["kind"] != "update.apply"
            || job["state"] != "running"
            || job["target"] != "pacer"
            || job["pid"].as_u64() != Some(u64::from(std::process::id()))
        {
            return Err("update job is not owned by this helper".to_owned());
        }
        Ok(job)
    })
    .map_err(|e| e.to_string())??;
    // A new session survives service-process-group shutdown. process_group(0) made this
    // process a group leader, so setsid can fail with EPERM; it is already isolated then.
    let _ = nix::unistd::setsid();
    let lease_id = ctx
        .env
        .get("PACER_UPDATE_JOB_LEASE")
        .ok_or("update helper has no admission lease")?;
    let work = pacer_admission::WorkLease::resume(&ctx.pacer_home, lease_id);
    if let Err(e) = work.claim() {
        fail(ctx, &mut job, "not_allowed", &e.to_string())?;
        return Err(e.to_string());
    }
    let _lease = Lease(Some(work));
    job["steps"][0]["state"] = "running".into();
    save(ctx, &job)?;
    let result = with_lock(ctx, "binary-update", lock_options(), || {
        runner::run(
            ctx,
            &Options::default(),
            current,
            &mut Native::new(ctx, target.into()),
            &mut |name, state, detail| {
                let latest = read(ctx, id)?;
                if latest["state"] != "running" {
                    return Err("update job was settled".into());
                }
                jobs::update(&mut job, &latest, name, state, detail).map_err(|e| e.to_string())?;
                save(&ctx.at_now(), &job)
            },
        )
    })
    .map_err(|e| e.to_string())
    .and_then(|r| r);
    let latest = read(ctx, id)?;
    let err = result
        .as_ref()
        .err()
        .map(|e| pacer_decisions::Error::new("failed", format!("pacer update: {e}")));
    job = jobs::finish(&job, &latest, ctx.at_now().now, false, err.as_ref());
    save(&ctx.at_now(), &job)?;
    result.map(|_| ())
}
