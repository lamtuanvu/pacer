#![allow(clippy::unwrap_used)]
//! Start-up job recovery: dead owners are interrupted, live owners and the
//! `update.apply` restart handover are left alone.

use pacer_foundation::{Ctx, fsutil::write_json_atomic};
use pacer_service::recover_jobs;
use serde_json::{Value, json};
use std::fs;

fn ctx(home: &std::path::Path) -> Ctx {
    Ctx::with(home.into(), home.into(), Default::default(), 1000.0)
}

fn store(ctx: &Ctx, id: &str, job: &Value) {
    write_json_atomic(
        &ctx.pacer_home.join("state/jobs").join(format!("{id}.json")),
        job,
    )
    .unwrap();
}

fn read(ctx: &Ctx, id: &str) -> Value {
    let path = ctx.pacer_home.join("state/jobs").join(format!("{id}.json"));
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

#[test]
fn recovery_is_idempotent_and_only_touches_running_jobs() {
    let home = tempfile::tempdir().unwrap();
    let ctx = ctx(home.path());
    store(
        &ctx,
        "host",
        &json!({
            "id":"host","kind":"host.check","target":"box","state":"running",
            "steps":[{"name":"Check","state":"running"}],"startedAt":10.0,
            "pid":99999999,"cancellable":false
        }),
    );
    let first = recover_jobs(&ctx).unwrap();
    assert_eq!(first, vec!["host".to_owned()]);
    let settled = read(&ctx, "host");
    assert_eq!(settled["state"], "failed");
    assert!(recover_jobs(&ctx).unwrap().is_empty());
    assert_eq!(read(&ctx, "host"), settled);
}
