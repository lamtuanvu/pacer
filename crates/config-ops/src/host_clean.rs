//! Native composition of the `host.clean` job and reply.
//!
//! Rust owns the published schema, the unknown-host refusal, the dry-run preview (in
//! `host_check_clean_setup_ops`) and, from this slice, the job record and its settled reply. The
//! SSH cleanup itself is an effect that still runs in Core through the host-effects bridge as
//! `host.clean.effect`; the whole operation is no longer forwarded for `host.clean`. `host.check`
//! and `host.repo.setup` still forward the whole operation until B8-2 makes them native.
#![allow(clippy::result_large_err)]
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
    fsutil::write_private,
};
use pacer_lifecycle::jobs;
use rand::RngCore;
use serde_json::{Value, json};
use std::path::PathBuf;

fn directory(ctx: &Ctx) -> PathBuf {
    ctx.pacer_home.join("state").join("jobs")
}

fn save(ctx: &Ctx, job: &Value) -> Result<(), CoreError> {
    let bytes = serde_json::to_vec(job)
        .map_err(|error| CoreError::new(Code::Internal, error.to_string()))?;
    write_private(
        &directory(ctx).join(format!("{}.json", job["id"].as_str().unwrap_or(""))),
        &bytes,
    )
    .map_err(|error| CoreError::new(Code::Internal, error.to_string()))
}

/// `crypto.randomUUID()` in `src/jobs/registry.ts`, as a v4 string.
fn uuid() -> String {
    let mut bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
    )
}

/// The running job `startJob` writes before `Clean` starts (`src/jobs/registry.ts`).
pub fn start(ctx: &Ctx, alias: &str) -> Result<Value, CoreError> {
    let job = jobs::create(
        &uuid(),
        "host.clean",
        alias,
        &["Clean".into()],
        ctx.now,
        std::process::id() as f64,
        false,
    );
    save(ctx, &job)?;
    Ok(job)
}

/// Settle the job from Core's `{removed, kept}` effect reply, with the same step detail as
/// `cleanJob` (`src/remote/hosts.ts`). A non-empty `kept` fails the single step; otherwise it
/// passes. The job's `endedAt` is Rust's clock, as `ctx.now + elapsed` is Core's.
pub fn settle(ctx: &Ctx, running: &Value, effect: &Value) -> Result<Value, CoreError> {
    let kept = effect.get("kept").and_then(Value::as_array).cloned().unwrap_or_default();
    let (state, detail) = if kept.is_empty() {
        ("passed", None)
    } else {
        let detail = kept
            .iter()
            .map(|item| {
                format!(
                    "{}: {}",
                    item["id"].as_str().unwrap_or(""),
                    item["reason"].as_str().unwrap_or("")
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        ("failed", Some(detail))
    };
    let mut updated = running.clone();
    jobs::update(&mut updated, running, "Clean", state, detail.as_deref())
        .map_err(|error| CoreError::new(Code::InvalidInput, error.message))?;
    let settled = jobs::finish(&updated, running, ctx.now, false, None);
    save(ctx, &settled)?;
    Ok(settled)
}

/// An error from the cleanup effect fails the job the way `startJob` catches a thrown `clean`.
pub fn fail(ctx: &Ctx, running: &Value, error: &CoreError) -> Result<Value, CoreError> {
    let mut updated = running.clone();
    jobs::update(&mut updated, running, "Clean", "failed", Some(&error.message))
        .map_err(|e| CoreError::new(Code::InvalidInput, e.message))?;
    let mut settled = jobs::finish(&updated, running, ctx.now, false, None);
    settled["state"] = json!("failed");
    settled["error"] = json!({"code": error.code, "message": error.message});
    save(ctx, &settled)?;
    Ok(settled)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(dir: &std::path::Path) -> Ctx {
        Ctx::with(dir.into(), dir.into(), Default::default(), 1_700_000_000.0)
    }

    #[test]
    fn job_start_matches_start_job_and_settles_removed_and_kept_paths() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(dir.path());
        let running = start(&ctx, "dev").unwrap();
        assert_eq!(running["kind"], json!("host.clean"));
        assert_eq!(running["target"], json!("dev"));
        assert_eq!(running["state"], json!("running"));
        assert_eq!(running["steps"], json!([{"name": "Clean", "state": "pending"}]));
        assert!(jobs::valid_id(running["id"].as_str().unwrap()));
        assert!(dir.path().join("state/jobs").join(format!("{}.json", running["id"].as_str().unwrap())).exists());

        let settled = settle(&ctx, &running, &json!({"removed": ["a"], "kept": []})).unwrap();
        assert_eq!(settled["state"], json!("passed"));
        assert_eq!(settled["steps"][0]["state"], json!("passed"));
        assert!(settled["endedAt"].is_number());

        let running = start(&ctx, "dev").unwrap();
        let settled = settle(&ctx, &running, &json!({
            "removed": [],
            "kept": [{"id": "task-1", "reason": "remote cleanup failed"}]
        })).unwrap();
        assert_eq!(settled["state"], json!("failed"));
        assert_eq!(settled["steps"][0]["state"], json!("failed"));
        assert_eq!(settled["steps"][0]["detail"], json!("task-1: remote cleanup failed"));
        assert_eq!(settled["error"]["message"], json!("task-1: remote cleanup failed"));
    }

    #[test]
    fn an_effect_error_fails_the_job_with_the_core_error() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(dir.path());
        let running = start(&ctx, "dev").unwrap();
        let error = CoreError::new(Code::Unavailable, "host dev is unreachable");
        let settled = fail(&ctx, &running, &error).unwrap();
        assert_eq!(settled["state"], json!("failed"));
        assert_eq!(settled["error"]["message"], json!("host dev is unreachable"));
        assert_eq!(settled["steps"][0]["state"], json!("failed"));
    }
}
