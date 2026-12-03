//! Minimal file-backed job runtime for the native host operations.
//!
//! This is the `Jobs` seam the host.check / host.repo.setup ports need until the
//! B1/B3 job runtime lands. It writes the same `state/jobs/<id>.json` records and
//! publishes the same `job` entity events as `src/jobs/registry.ts`, so `job.get`
//! and `/v3/events` see identical bytes. It will be replaced by the shared B3
//! runtime when that slice lands.
#![allow(clippy::result_large_err)]
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
    fsutil::write_private,
    lock::{LockOptions, with_lock},
};
use pacer_lifecycle::jobs;
use serde_json::{Value, json};
use std::{fs, path::PathBuf};
use uuid::Uuid;

/// Create (or reuse) a running job, advance its steps and settle it.
///
/// Every call reads the latest stored row; a job already settled by another
/// caller is never overwritten, matching TypeScript's `getJob(...).state`
/// guard in `startJob`'s `update` and `finish`.
pub trait Jobs: Send + Sync {
    fn start(
        &self,
        ctx: &Ctx,
        kind: &str,
        target: &str,
        steps: &[&str],
    ) -> Result<(Value, bool), CoreError>;
    fn step(
        &self,
        ctx: &Ctx,
        id: &str,
        name: &str,
        state: &str,
        detail: Option<&str>,
    ) -> Result<(), CoreError>;
    fn settle(&self, ctx: &Ctx, id: &str, error: Option<&CoreError>) -> Result<(), CoreError>;
    fn get(&self, ctx: &Ctx, id: &str) -> Option<Value>;
}

/// The file-backed implementation, over the shared job files. It holds no
/// mutable state, so a job's work can run on a spawned task with a cloned `Ctx`.
#[derive(Clone, Debug, Default)]
pub struct FileJobs;

fn directory(ctx: &Ctx) -> PathBuf {
    ctx.pacer_home.join("state").join("jobs")
}

fn read(ctx: &Ctx, id: &str) -> Option<Value> {
    if !jobs::valid_id(id) {
        return None;
    }
    fs::read(directory(ctx).join(format!("{id}.json")))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
}

/// `JSON.stringify` spelling for an integral number.
fn js_number(value: f64) -> Value {
    if value.is_finite() && value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 {
        Value::from(value as i64)
    } else {
        Value::from(value)
    }
}

fn save(ctx: &Ctx, job: &Value) -> Result<(), CoreError> {
    let id = job["id"].as_str().unwrap_or_default();
    let file = directory(ctx).join(format!("{id}.json"));
    let temp = directory(ctx).join(format!("{id}.{}.tmp", Uuid::new_v4()));
    let bytes = serde_json::to_vec(job).map_err(|e| CoreError::new(Code::Internal, e.to_string()))?;
    write_private(&temp, &bytes).map_err(|e| CoreError::new(Code::Internal, e.to_string()))?;
    fs::rename(&temp, &file).map_err(|e| CoreError::new(Code::Internal, e.to_string()))
}

fn publish(ctx: &Ctx, job: &Value) {
    let Some(id) = job["id"].as_str() else {
        return;
    };
    let env = Value::Object(
        ctx.env
            .iter()
            .map(|(key, value)| (key.clone(), Value::String(value.clone())))
            .collect(),
    );
    if let Some(value) = jobs::published(job, &env) {
        let event = json!({"type":"entity","data":{"kind":"job","id":id,"value":value}});
        for error in pacer_store::publish(ctx, &[event]).errors {
            eprintln!("pacer: job publication failed: {error}");
        }
    }
}

impl Jobs for FileJobs {
    fn start(
        &self,
        ctx: &Ctx,
        kind: &str,
        target: &str,
        steps: &[&str],
    ) -> Result<(Value, bool), CoreError> {
        let options = LockOptions {
            timeout: std::time::Duration::from_secs(20),
            ..LockOptions::default()
        };
        with_lock(ctx, "jobs", options, || -> Result<(Value, bool), CoreError> {
            let mut existing = Vec::new();
            if let Ok(dir) = fs::read_dir(directory(ctx)) {
                for entry in dir.flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    let Some(id) = name.strip_suffix(".json") else {
                        continue;
                    };
                    if let Some(job) = read(ctx, id)
                        && job["state"] == "running"
                    {
                        existing.push(job);
                    }
                }
            }
            if let Some(job) = existing
                .into_iter()
                .find(|job| job["kind"] == kind && job["target"] == target)
            {
                return Ok((job, false));
            }
            let id = Uuid::new_v4().to_string();
            let names: Vec<Value> = steps.iter().map(|name| json!(*name)).collect();
            let mut job = jobs::create(&id, kind, target, &names, ctx.now, 0.0, false);
            // `process.pid` is an integer in JS JSON; an f64 would serialize as `1234.0`.
            job["pid"] = json!(std::process::id());
            job["startedAt"] = js_number(ctx.now);
            save(ctx, &job)?;
            publish(ctx, &job);
            Ok((job, true))
        })
        .map_err(|error| CoreError::new(Code::Internal, error.to_string()))?
    }

    fn step(
        &self,
        ctx: &Ctx,
        id: &str,
        name: &str,
        state: &str,
        detail: Option<&str>,
    ) -> Result<(), CoreError> {
        let Some(latest) = read(ctx, id) else {
            return Ok(());
        };
        if latest["state"] != "running" {
            return Ok(());
        }
        let options = LockOptions {
            timeout: std::time::Duration::from_secs(20),
            ..LockOptions::default()
        };
        with_lock(ctx, "jobs", options, || -> Result<(), CoreError> {
            let Some(mut job) = read(ctx, id) else {
                return Ok(());
            };
            if job["state"] != "running" {
                return Ok(());
            }
            jobs::update(&mut job, &latest, name, state, detail)
                .map_err(|error| CoreError::new(Code::InvalidInput, error.message))?;
            save(ctx, &job)?;
            publish(ctx, &job);
            Ok(())
        })
        .map_err(|error| CoreError::new(Code::Internal, error.to_string()))?
    }

    fn get(&self, ctx: &Ctx, id: &str) -> Option<Value> {
        read(ctx, id)
    }

    fn settle(&self, ctx: &Ctx, id: &str, error: Option<&CoreError>) -> Result<(), CoreError> {
        let options = LockOptions {
            timeout: std::time::Duration::from_secs(20),
            ..LockOptions::default()
        };
        with_lock(ctx, "jobs", options, || -> Result<(), CoreError> {
            let Some(latest) = read(ctx, id) else {
                return Ok(());
            };
            if latest["state"] != "running" {
                return Ok(());
            }
            let failure = error.map(|error| {
                let code = serde_json::to_value(&error.code)
                    .ok()
                    .and_then(|code| code.as_str().map(str::to_owned))
                    .unwrap_or_else(|| "failed".into());
                pacer_lifecycle::Error::new(&code, error.message.clone())
            });
            let mut job = jobs::finish(&latest, &latest, ctx.now, false, failure.as_ref());
            job["endedAt"] = js_number(ctx.now);
            save(ctx, &job)?;
            publish(ctx, &job);
            Ok(())
        })
        .map_err(|error| CoreError::new(Code::Internal, error.to_string()))?
    }
}
