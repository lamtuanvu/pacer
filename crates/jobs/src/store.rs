//! The shared job files in `state/jobs/<id>.json` (`src/jobs/registry.ts`). The format is the
//! TypeScript one: the desktop, the CLI and the other runtime read the same files.
use pacer_foundation::{Ctx, fsutil::write_private};
use pacer_lifecycle::jobs;
use serde_json::Value;
use std::{fs, io, path::PathBuf};

pub fn directory(ctx: &Ctx) -> PathBuf {
    ctx.pacer_home.join("state").join("jobs")
}

/// `JSON.stringify` spelling of a time: whole values have no fraction.
pub fn num(value: f64) -> Value {
    if value.is_finite() && value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 {
        Value::from(value as i64)
    } else {
        Value::from(value)
    }
}

/// One job, or `None` when it is missing, unreadable or not a job object.
pub fn read(ctx: &Ctx, id: &str) -> Option<Value> {
    if !jobs::valid_id(id) {
        return None;
    }
    let bytes = fs::read(directory(ctx).join(format!("{id}.json"))).ok()?;
    serde_json::from_slice::<Value>(&bytes)
        .ok()
        .filter(Value::is_object)
}

/// Every readable job, newest first (same order as `job.list`).
pub fn list(ctx: &Ctx) -> Vec<Value> {
    let Ok(dir) = fs::read_dir(directory(ctx)) else {
        return vec![];
    };
    let mut found: Vec<Value> = dir
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let id = name.strip_suffix(".json")?.to_owned();
            read(ctx, &id)
        })
        .filter(|job| job["startedAt"].is_number())
        .collect();
    found.sort_by(|a, b| {
        let t = |j: &Value| j["startedAt"].as_f64().unwrap_or(0.0);
        t(b).partial_cmp(&t(a))
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
    });
    found
}

/// Writes the file atomically (mode 0600) and publishes the `job` entity, best effort.
pub fn save(ctx: &Ctx, job: &Value) -> io::Result<()> {
    let id = job["id"].as_str().unwrap_or_default();
    if !jobs::valid_id(id) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid job id",
        ));
    }
    let bytes = serde_json::to_vec(job).map_err(io::Error::other)?;
    write_private(&directory(ctx).join(format!("{id}.json")), &bytes)?;
    let env = Value::Object(
        ctx.env
            .iter()
            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
            .collect(),
    );
    if let Some(value) = jobs::published(job, &env) {
        let event =
            serde_json::json!({"type":"entity","data":{"kind":"job","id":id,"value":value}});
        for error in pacer_store::publish(ctx, &[event]).errors {
            eprintln!("pacer: job publication failed: {error}");
        }
    }
    Ok(())
}

/// Removes finished jobs older than a day (`job.list` does the same when it reads).
pub fn reap(ctx: &Ctx) {
    let Ok(dir) = fs::read_dir(directory(ctx)) else {
        return;
    };
    for entry in dir.filter_map(Result::ok) {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(id) = name.strip_suffix(".json") else {
            continue;
        };
        if let Some(job) = read(ctx, id)
            && !jobs::retained(&job, ctx.now)
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}
