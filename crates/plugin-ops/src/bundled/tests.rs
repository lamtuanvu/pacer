#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
use serde_json::json;

fn ctx() -> Ctx {
    let dir = std::env::temp_dir().join("pacer-bundled-test");
    Ctx::with(dir.clone(), dir, Default::default(), 0.0)
}

fn config(disabled: &[&str], installed: Value) -> Value {
    json!({"disabled": disabled, "installed": installed})
}

#[test]
fn the_table_is_the_index_in_order_with_every_manifest_present() {
    let (index, files) = sources();
    let listed: Vec<Value> = serde_json::from_str(index).unwrap_or_default();
    let ids: Vec<&str> = listed.iter().filter_map(|r| r["id"].as_str()).collect();
    assert_eq!(ids.len(), 14);
    assert_eq!(
        rows().iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        ids
    );
    assert_eq!(files.iter().map(|(id, _)| *id).collect::<Vec<_>>(), ids);
    let mut unique = ids.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(unique.len(), ids.len());
    for row in rows() {
        assert_eq!(row.manifest["id"], row.id.as_str(), "{}", row.id);
        assert!(row.manifest["version"].is_string(), "{}", row.id);
    }
    let off: Vec<&str> = rows()
        .iter()
        .filter(|r| r.off_by_default)
        .map(|r| r.id.as_str())
        .collect();
    assert_eq!(off, ["pacer-design"]);
    let native: Vec<&str> = rows()
        .iter()
        .filter(|r| r.executable.is_some())
        .map(|r| r.id.as_str())
        .collect();
    assert_eq!(native, ["assistant-pacer"]);
}

#[test]
fn a_bundled_plugin_is_trusted_with_its_manifest_names_only() {
    assert_eq!(
        granted("pacer-classify"),
        ["net.http", "secrets.resolve", "config.get", "log"]
    );
    assert!(granted("pacer-dev").is_empty());
    assert!(granted("nope").is_empty());
}

#[test]
fn a_plugin_that_is_on_by_default_is_idle_until_disabled() {
    let row = row("pacer-usage").expect("row");
    assert_eq!(
        state_in(&ctx(), row, &config(&[], json!({}))),
        State {
            state: "idle",
            error: None
        }
    );
    assert_eq!(
        state_in(&ctx(), row, &config(&["pacer-usage"], json!({}))).state,
        "disabled"
    );
}

#[test]
fn an_off_by_default_plugin_needs_a_covering_grant() {
    let row = row("pacer-design").expect("row");
    assert_eq!(
        state_in(&ctx(), row, &config(&[], json!({}))).state,
        "disabled"
    );
    let stale = json!({"pacer-design": {"version": "0.0.1", "capabilities": ["fs.tree"]}});
    let state = state_in(&ctx(), row, &config(&[], stale));
    assert_eq!(state.state, "needs_grant");
    assert!(
        state.error.as_deref().is_some_and(
            |e| e.starts_with("needs a grant for fs.tree, canvas.projects, workflow design")
        ),
        "{state:?}"
    );
    let full = json!({"pacer-design": covering_grant("pacer-design").unwrap()});
    assert_eq!(
        state_in(&ctx(), row, &config(&[], full.clone())).state,
        "idle"
    );
    assert_eq!(
        state_in(&ctx(), row, &config(&["pacer-design"], full)).state,
        "disabled"
    );
}

#[test]
fn the_host_range_grammar_is_the_typescript_one() {
    for (range, host, ok) in [
        ("^1.6", "1.13.0", true),
        (">=1.13.0", "1.13.0", true),
        (">=1.14.0", "1.13.0", false),
        ("^2.0", "1.13.0", false),
        ("~1.13", "1.13.4", true),
        ("~1.12", "1.13.0", false),
        ("*", "1.13.0", true),
        ("1.13.0", "1.13.0", true),
        ("1.13", "1.13.0", true),
        (">=01.2", "1.13.0", false),
    ] {
        assert_eq!(host_range_accepts(range, host), ok, "{range} {host}");
    }
    for row in rows() {
        let range = row.manifest["host"].as_str().unwrap_or("");
        assert!(
            host_range_accepts(range, pacer_plugin_protocol::VERSION),
            "{}",
            row.id
        );
    }
}

#[test]
fn a_missing_native_sibling_refuses_the_row() {
    let row = row("assistant-pacer").expect("row");
    let state = state_in(&ctx(), row, &config(&[], json!({})));
    assert_eq!(state.state, "refused");
    assert_eq!(
        state.error.as_deref(),
        Some("native executable pacer-assistant-pacer is not installed next to pacer-core")
    );
    let dir = std::env::temp_dir().join(format!("pacer-sibling-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let bin = dir.join("pacer-assistant-pacer");
    std::fs::write(&bin, b"").expect("file");
    let mut ctx = ctx();
    ctx.env
        .insert(SIBLING_ENV.into(), bin.display().to_string());
    assert_eq!(state_in(&ctx, row, &config(&[], json!({}))).state, "idle");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_outdated_or_current_sibling_next_to_pacer_core_is_judged_by_its_version() {
    use std::os::unix::fs::PermissionsExt;
    let row = row("assistant-pacer").expect("row");
    let dir = std::env::temp_dir().join(format!("pacer-sibling-ver-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let bin = dir.join("pacer-assistant-pacer");
    let mut ctx = ctx();
    ctx.env.insert(
        "PACER_CORE_ARGV".into(),
        json!([dir.join("pacer-core").display().to_string()]).to_string(),
    );
    let write = |version: &str| {
        let _ = std::fs::remove_file(&bin);
        std::fs::write(&bin, format!("#!/bin/sh\necho pacer {version}\n")).expect("file");
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).expect("mode");
    };
    write("0.0.1");
    let old = state_in(&ctx, row, &config(&[], json!({})));
    assert_eq!(old.state, "refused");
    assert_eq!(
        old.error,
        Some(format!(
            "native executable pacer-assistant-pacer is outdated (reports 0.0.1, pacer is {})",
            current_version()
        ))
    );
    write(current_version());
    assert_eq!(state_in(&ctx, row, &config(&[], json!({}))).state, "idle");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A folder with a `pacer-assistant-pacer` script beside a named `pacer-core`, and its context.
fn with_sibling(script: &str) -> (tempfile::TempDir, std::path::PathBuf, Ctx) {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("dir");
    let bin = dir.path().join("pacer-assistant-pacer");
    std::fs::write(&bin, format!("#!/bin/sh\n{script}\n")).expect("file");
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).expect("mode");
    let mut ctx = Ctx::with(
        dir.path().into(),
        dir.path().into(),
        Default::default(),
        0.0,
    );
    ctx.env.insert(
        "PACER_CORE_ARGV".into(),
        json!([dir.path().join("pacer-core").display().to_string()]).to_string(),
    );
    (dir, bin, ctx)
}

#[test]
fn a_hung_sibling_is_killed_after_five_seconds_and_asked_once() {
    let (dir, _, ctx) = with_sibling("echo $$ >> \"$0.pids\"\nexec sleep 600");
    let row = row("assistant-pacer").expect("row");
    let config = config(&[], json!({}));
    let started = std::time::Instant::now();
    // Two callers at once share one check.
    let states: Vec<State> = std::thread::scope(|scope| {
        let calls: Vec<_> = (0..2)
            .map(|_| scope.spawn(|| state_in(&ctx, row, &config)))
            .collect();
        calls.into_iter().map(|c| c.join().expect("join")).collect()
    });
    assert!(
        started.elapsed() >= SIBLING_TIMEOUT,
        "{:?}",
        started.elapsed()
    );
    assert!(
        started.elapsed() < SIBLING_TIMEOUT * 2,
        "{:?}",
        started.elapsed()
    );
    for state in states {
        assert_eq!(state.state, "refused");
        assert_eq!(
            state.error,
            Some(format!(
                "native executable pacer-assistant-pacer is outdated (reports unknown, pacer is {})",
                current_version()
            ))
        );
    }
    // The answer is remembered, and the hung process is gone.
    let again = std::time::Instant::now();
    assert_eq!(state_in(&ctx, row, &config).state, "refused");
    assert!(
        again.elapsed() < SIBLING_TIMEOUT / 2,
        "{:?}",
        again.elapsed()
    );
    let pids =
        std::fs::read_to_string(dir.path().join("pacer-assistant-pacer.pids")).expect("pids");
    let pids: Vec<i32> = pids.lines().filter_map(|p| p.parse().ok()).collect();
    assert_eq!(pids.len(), 1, "{pids:?}");
    let alive = || {
        let mut probe = std::process::Command::new("/bin/kill");
        probe.args(["-0", &pids[0].to_string()]);
        probe.output().is_ok_and(|o| o.status.success())
    };
    let deadline = std::time::Instant::now() + SIBLING_TIMEOUT;
    while alive() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!alive(), "the hung sibling is still running");
}

#[test]
fn a_sibling_that_could_not_be_started_is_asked_again() {
    use std::os::unix::fs::PermissionsExt;
    let (_dir, bin, ctx) = with_sibling(&format!("echo pacer {}", current_version()));
    let row = row("assistant-pacer").expect("row");
    let mode = |mode| {
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(mode)).expect("mode");
    };
    // Changing the mode changes neither the size nor the modification time the cache goes by.
    mode(0o644);
    let state = state_in(&ctx, row, &config(&[], json!({})));
    assert_eq!(state.state, "refused");
    assert!(state.error.is_some_and(|e| e.contains("reports unknown")));
    mode(0o755);
    assert_eq!(state_in(&ctx, row, &config(&[], json!({}))).state, "idle");
}

#[test]
fn a_sibling_that_leaves_its_output_open_does_not_hold_the_caller() {
    let (_dir, bin, _) = with_sibling("sleep 5 &\necho pacer 1.2.3");
    let started = std::time::Instant::now();
    assert_eq!(version_output(&bin, Duration::from_secs(2)).unwrap(), None);
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn is_on_reads_the_strategy_file() {
    let dir = std::env::temp_dir().join(format!("pacer-bundled-on-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let ctx = Ctx::with(dir.clone(), dir.clone(), Default::default(), 0.0);
    assert!(is_on(&ctx, "pacer-planners"));
    assert!(!is_on(&ctx, "pacer-design"));
    assert!(!is_on(&ctx, "not-bundled"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A strategy file that does not parse and that lists the plugins as disabled.
fn unreadable() -> (tempfile::TempDir, Ctx) {
    let dir = tempfile::tempdir().expect("dir");
    std::fs::write(
        dir.path().join("strategy.yaml"),
        "plugins:\n  disabled: [pacer-ssh, pacer-endpoints\nplanner: {{{\n",
    )
    .expect("strategy");
    let ctx = Ctx::with(
        dir.path().into(),
        dir.path().into(),
        Default::default(),
        0.0,
    );
    (dir, ctx)
}

#[test]
fn an_unreadable_strategy_switches_every_bundled_plugin_off() {
    let (_dir, ctx) = unreadable();
    for row in rows() {
        let id = row.id.as_str();
        let read = state(&ctx, id).expect_err(id);
        assert!(!is_on(&ctx, id), "{id}");
        assert!(is_disabled(&ctx, id), "{id}");
        assert_eq!(unavailable(&ctx, id), Some(read.message.clone()), "{id}");
        // The read error itself, not `plugin_unavailable`: `pluginsConfig` throws it.
        for got in [call_gate(&ctx, id), require(&ctx, id, NO_ENDPOINTS)] {
            let got = got.expect_err(id);
            assert_eq!(got.code, read.code, "{id}");
            assert_eq!(got.message, read.message, "{id}");
        }
    }
}

#[test]
fn an_unreadable_strategy_makes_remote_hosts_unavailable() {
    let (_dir, ctx) = unreadable();
    let reason = ssh_unavailable_reason(&ctx).expect("a reason");
    assert!(
        reason
            .starts_with("SSH plugin availability check failed: StrategyError: invalid strategy "),
        "{reason}"
    );
}
