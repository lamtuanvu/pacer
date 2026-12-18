#![allow(clippy::unwrap_used)]
use super::*;
use pacer_foundation::Ctx;
use serde_json::json;
use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;

fn ctx(dir: &std::path::Path, now: f64) -> Ctx {
    Ctx::with(dir.join("home"), dir.join("pacer"), HashMap::new(), now)
}

fn owner() -> LedgerOwner {
    LedgerOwner {
        kind: "login",
        id: "a".repeat(32),
    }
}

fn weekly(used: f64) -> serde_json::Value {
    json!({"name": "weekly", "usedPct": used, "resetsAt": null, "lengthS": 604800, "paced": true})
}

#[test]
fn the_file_and_its_folders_are_private() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(dir.path(), 100.0);
    let reading = json!({"capturedAt": 90, "source": "status-line", "windows": [weekly(5.0)]});
    let filed = write_ledger(&ctx, false, LedgerAgent::Claude, &owner(), &reading, false);
    assert_eq!(filed, LedgerWrite::Written);
    let path = ledger_path(&ctx, LedgerAgent::Claude, &owner().id).unwrap();
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&path), 0o600);
    assert_eq!(mode(path.parent().unwrap()), 0o700);
    assert_eq!(mode(path.parent().unwrap().parent().unwrap()), 0o700);
}

#[test]
fn a_failed_save_is_not_a_filed_reading() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(dir.path(), 100.0);
    // A file where the usage folder should be cannot hold the ledger.
    std::fs::create_dir_all(&ctx.pacer_home).unwrap();
    std::fs::write(ctx.pacer_home.join("usage"), "x").unwrap();
    let reading = json!({"capturedAt": 90, "source": "status-line", "windows": [weekly(5.0)]});
    let filed = write_ledger(&ctx, false, LedgerAgent::Claude, &owner(), &reading, false);
    assert!(!filed.filed());
}

#[test]
fn start_up_runs_once_per_home_and_clears_the_old_files() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(dir.path(), 1_800_000_000.0);
    let cache = ctx.pacer_home.join("cache");
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(cache.join("claude-rate-limits.json"), "{}").unwrap();
    start_up_once(&ctx);
    assert!(!cache.join("claude-rate-limits.json").exists());
    std::fs::write(cache.join("claude-rate-limits.json"), "{}").unwrap();
    start_up_once(&ctx);
    assert!(cache.join("claude-rate-limits.json").exists());
}
