#![allow(clippy::unwrap_used)]
use crate::{
    Code, apply,
    check::{compare_versions, is_nightly_version, is_version},
    feed::{Channel, latest, latest_for, normalize_base, parse_cli_nightly, parse_latest},
    service::{js_number, launchd_number, systemd_fields},
    update_check,
};
use pacer_foundation::Ctx;
use serde_json::{Value, json};
use std::collections::HashMap;

fn ctx(dir: &std::path::Path, env: &[(&str, &str)]) -> Ctx {
    let env: HashMap<String, String> = env
        .iter()
        .map(|(k, v)| ((*k).into(), (*v).into()))
        .collect();
    Ctx::with(dir.into(), dir.join(".pacer"), env, 1_000_000.5)
}

fn run(ctx: &Ctx, params: Value) -> Result<Value, pacer_foundation::api::CoreError> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(update_check(ctx, params))
}

#[test]
fn versions_follow_semver_precedence() {
    assert!(is_version("1.2.3") && is_version("1.2.3-rc.1+build.5"));
    assert!(
        !is_version("01.2.3")
            && !is_version("1.2")
            && !is_version("1.2.3-")
            && !is_version("v1.2.3")
    );
    assert_eq!(compare_versions("1.10.0", "1.9.9"), 1);
    assert_eq!(compare_versions("1.0.0-rc.1", "1.0.0"), -1);
    assert_eq!(compare_versions("1.0.0-rc.2", "1.0.0-rc.10"), -1);
    assert_eq!(compare_versions("1.0.0-alpha", "1.0.0-1"), 1);
    assert_eq!(compare_versions("1.0.0-a", "1.0.0-a.1"), -1);
    assert_eq!(compare_versions("1.0.0+a", "1.0.0+b"), 0);
}

#[test]
fn release_bases_and_feeds_use_the_reference_messages() {
    assert_eq!(
        normalize_base(" https://example.test/r// ").unwrap(),
        "https://example.test/r"
    );
    assert_eq!(
        normalize_base("http://127.0.0.1:8080").unwrap(),
        "http://127.0.0.1:8080"
    );
    for bad in [
        "http://example.test",
        "https://u@example.test",
        "https://e.test/?q",
        "http://localhost.evil",
    ] {
        assert_eq!(
            normalize_base(bad).unwrap_err(),
            format!(
                "release base must start with https://, file://, or http://127.0.0.1 / http://localhost (got \"{bad}\")"
            )
        );
    }
    assert_eq!(
        parse_latest(&json!({"version": "v2.0.0"})).unwrap(),
        "2.0.0"
    );
    assert_eq!(
        parse_latest(&json!({})).unwrap_err(),
        "latest.json has no valid \"version\" (got null)"
    );
    assert_eq!(
        parse_latest(&json!({"version": 2})).unwrap_err(),
        "latest.json has no valid \"version\" (got 2)"
    );

    let dir = tempfile::tempdir().unwrap();
    let base = format!("file://{}", dir.path().display());
    let missing = latest(Some(&base)).unwrap_err();
    assert!(
        missing.starts_with(&format!(
            "download failed: {base}/latest.json (ENOENT: no such file or directory, open '"
        )),
        "{missing}"
    );
    std::fs::write(dir.path().join("latest.json"), "<html>").unwrap();
    assert_eq!(
        latest(Some(&base)).unwrap_err(),
        "JSON Parse error: Unrecognized token '<'"
    );
    std::fs::write(dir.path().join("latest.json"), "{\"version\":\"9.9.9\"}").unwrap();
    assert_eq!(latest(Some(&base)).unwrap(), "9.9.9");
}

#[test]
fn update_check_caches_the_feed_and_honours_the_opt_out() {
    let dir = tempfile::tempdir().unwrap();
    let feed = dir.path().join("feed");
    std::fs::create_dir(&feed).unwrap();
    std::fs::write(feed.join("latest.json"), "{\"version\":\"999.0.0\"}").unwrap();
    let base = format!("file://{}", feed.display());
    let ctx = ctx(dir.path(), &[("PACER_RELEASE_BASE", &base)]);
    let first = run(&ctx, json!({})).unwrap();
    assert_eq!(first["latest"], "999.0.0");
    assert_eq!(first["available"], true);
    assert_eq!(first["plugin"], Value::Null);
    let cache = std::fs::read_to_string(ctx.pacer_home.join("update-check.json")).unwrap();
    assert!(
        cache.starts_with("{\"checkedAt\":1000000.5,\"latest\":\"999.0.0\",\"current\":"),
        "{cache}"
    );
    assert!(cache.ends_with("}\n"));

    std::fs::remove_file(feed.join("latest.json")).unwrap();
    assert_eq!(run(&ctx, json!({})).unwrap(), first);
    let forced = run(&ctx, json!({"force": true})).unwrap();
    assert_eq!(forced["latest"], "999.0.0");
    assert!(forced["error"].as_str().unwrap().contains("ENOENT"));
    assert_eq!(
        run(&ctx, json!({"force": 1})).unwrap_err().message,
        "force: Invalid input: expected boolean, received number"
    );

    let off = ctx_off(dir.path());
    let disabled = run(&off, json!({})).unwrap();
    assert_eq!(disabled["disabled"], true);
    assert_eq!(disabled["latest"], Value::Null);
}

#[test]
fn nightly_versions_and_the_channel_setting_follow_the_reference_patterns() {
    for v in ["0.16.0-nightly.202611171700", "10.0.1-nightly.999999999999"] {
        assert!(is_nightly_version(v), "{v}");
    }
    for v in [
        "0.16.0",
        "0.16.0-nightly.02611171700",
        "0.16.0-nightly.2026111717001",
        "0.16.0-nightly.20261117170a",
        "01.16.0-nightly.202611171700",
        "0.16-nightly.202611171700",
        "0.16.0-rc.1",
        "0.16.0-nightly.202611171700+b",
    ] {
        assert!(!is_nightly_version(v), "{v}");
    }
    assert_eq!(
        parse_cli_nightly(&json!({"version": "v0.16.0-nightly.202611171700"})).unwrap(),
        "0.16.0-nightly.202611171700"
    );
    assert_eq!(
        parse_cli_nightly(&json!({"version": "0.15.2"})).unwrap_err(),
        "cli-nightly.json has no valid nightly \"version\" (got \"0.15.2\")"
    );
}

#[test]
fn latest_for_takes_the_newest_of_both_feeds_and_falls_back_to_the_other() {
    let dir = tempfile::tempdir().unwrap();
    let base = format!("file://{}", dir.path().display());
    let write = |name: &str, body: &str| std::fs::write(dir.path().join(name), body).unwrap();
    write("latest.json", "{\"version\":\"0.15.1\"}");
    write(
        "cli-nightly.json",
        "{\"version\":\"0.16.0-nightly.202611170000\"}",
    );
    assert_eq!(
        latest_for(Some(&base), Channel::Nightly).unwrap(),
        ("0.16.0-nightly.202611170000".into(), None)
    );
    assert_eq!(
        latest_for(Some(&base), Channel::Stable).unwrap(),
        ("0.15.1".into(), None)
    );
    write("latest.json", "{\"version\":\"0.16.0\"}");
    assert_eq!(
        latest_for(Some(&base), Channel::Nightly).unwrap().0,
        "0.16.0"
    );
    write("cli-nightly.json", "<html>");
    assert_eq!(
        latest_for(Some(&base), Channel::Nightly).unwrap(),
        (
            "0.16.0".into(),
            Some("nightly feed failed: JSON Parse error: Unrecognized token '<'".into())
        )
    );
    write(
        "cli-nightly.json",
        "{\"version\":\"0.16.0-nightly.202611170000\"}",
    );
    std::fs::remove_file(dir.path().join("latest.json")).unwrap();
    let (version, error) = latest_for(Some(&base), Channel::Nightly).unwrap();
    assert_eq!(version, "0.16.0-nightly.202611170000");
    let error = error.unwrap();
    assert!(error.starts_with("stable feed failed: "), "{error}");
    assert!(error.contains("latest.json (ENOENT"));
    write("cli-nightly.json", "");
    assert_eq!(
        latest_for(Some(&base), Channel::Nightly).unwrap_err(),
        "JSON Parse error: Unexpected EOF"
    );
    assert!(
        latest_for(Some("http://example.test"), Channel::Nightly)
            .unwrap_err()
            .starts_with("release base must start with")
    );
}

#[test]
fn update_check_follows_the_channel_and_drops_the_other_channels_cache() {
    let dir = tempfile::tempdir().unwrap();
    let feed = dir.path().join("feed");
    std::fs::create_dir(&feed).unwrap();
    std::fs::write(feed.join("latest.json"), "{\"version\":\"998.0.0\"}").unwrap();
    std::fs::write(
        feed.join("cli-nightly.json"),
        "{\"version\":\"999.0.0-nightly.202611170000\"}",
    )
    .unwrap();
    let base = format!("file://{}", feed.display());
    let ctx = ctx(dir.path(), &[("PACER_RELEASE_BASE", &base)]);
    std::fs::create_dir_all(&ctx.pacer_home).unwrap();
    assert_eq!(run(&ctx, json!({})).unwrap()["latest"], "998.0.0");
    let cache = || std::fs::read_to_string(ctx.pacer_home.join("update-check.json")).unwrap();
    assert!(
        cache().ends_with(",\"channel\":\"stable\"}\n"),
        "{}",
        cache()
    );
    let strategy = ctx.pacer_home.join("strategy.yaml");
    std::fs::write(&strategy, "update_channel: nightly\n").unwrap();
    assert_eq!(
        run(&ctx, json!({})).unwrap()["latest"],
        "999.0.0-nightly.202611170000"
    );
    assert!(
        cache().ends_with(",\"channel\":\"nightly\"}\n"),
        "{}",
        cache()
    );
    std::fs::write(&strategy, "update_channel: stable\n").unwrap();
    std::fs::remove_file(feed.join("latest.json")).unwrap();
    let stable = run(&ctx, json!({})).unwrap();
    assert_eq!(stable["latest"], Value::Null);
    assert!(stable["error"].as_str().unwrap().contains("ENOENT"));
}

fn ctx_off(dir: &std::path::Path) -> Ctx {
    ctx(dir, &[("PACER_NO_UPDATE_CHECK", "1")])
}

#[test]
fn service_manager_output_parses_like_the_reference() {
    let launchd =
        "gui/501/com.pacer.serve = {\n\tstate = running\n\tpid = 4242\n\tlast exit code = 0\n}\n";
    assert_eq!(launchd_number(launchd, "pid"), Some(4242.0));
    assert_eq!(launchd_number("\tpid = 12x\n", "pid"), None);
    assert_eq!(launchd_number("\tpid = -3 \n", "pid"), Some(-3.0));

    let data = systemd_fields("ActiveState=active\r\nSubState=running\nMainPID=77\nweird\n");
    assert_eq!(data["ActiveState"], "active");
    assert_eq!(data["SubState"], "running");
    assert_eq!(data["MainPID"], "77");
    assert_eq!(data["weir"], "weird");
    assert_eq!(js_number("0x10"), Some(16.0));
    assert_eq!(js_number(" 12 "), Some(12.0));
    assert_eq!(js_number(""), Some(0.0));
    assert_eq!(js_number("12abc"), None);
}

#[derive(Default)]
struct Effects(Vec<Value>);

impl apply::UpdateEffects for Effects {
    fn call(&mut self, request: Value) -> pacer_foundation::api::OpFuture<'_> {
        self.0.push(request);
        Box::pin(async { Ok(json!({"job": {"id": "j-1"}})) })
    }
}

fn apply_update(
    env: &[(&str, &str)],
    params: Value,
) -> (Result<Value, pacer_foundation::api::CoreError>, Vec<Value>) {
    let dir = tempfile::tempdir().unwrap();
    let mut effects = Effects::default();
    let result = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(apply::update_apply(
            &ctx(dir.path(), env),
            params,
            &mut effects,
        ));
    (result, effects.0)
}

#[test]
fn update_apply_requests_one_core_update_job() {
    for params in [json!({}), json!(null), json!({"force": true})] {
        let (result, effects) = apply_update(&[], params);
        assert_eq!(result.unwrap(), json!({"job": {"id": "j-1"}}));
        assert_eq!(effects, vec![json!({"kind": "apply"})]);
    }
}

#[test]
fn update_apply_refusals_and_schema_issues_never_reach_core() {
    let error = |env: &[(&str, &str)], params: Value| {
        let (result, effects) = apply_update(env, params);
        assert!(effects.is_empty());
        let error = result.unwrap_err();
        (error.code, error.message)
    };
    assert_eq!(
        error(&[], json!(false)),
        (
            Code::InvalidInput,
            "params: Invalid input: expected object, received boolean".to_owned()
        )
    );
    assert_eq!(
        error(
            &[("PACER_ROLE", "executor"), ("PACER_ENFORCEMENT_TOKEN", "t")],
            json!([])
        ),
        (
            Code::NotAllowed,
            "PACER_ROLE=executor: upgrades are not allowed from a delegated task.".to_owned()
        )
    );
    assert_eq!(
        error(&[("PACER_ENFORCEMENT_TOKEN", "t")], json!([])),
        (
            Code::NotAllowed,
            "Enforcement identity only reports a native child denial".to_owned()
        )
    );
    let dir = tempfile::tempdir().unwrap();
    assert!(apply::stays_forwarded(&ctx(
        dir.path(),
        &[("PACER_WORK_GRANT", "g")]
    )));
    assert!(!apply::stays_forwarded(&ctx(dir.path(), &[])));
}

#[test]
fn managers_follow_the_install_method_and_the_desktop_owner() {
    let dir = tempfile::tempdir().unwrap();
    let exe = |rel: &str| {
        let path = dir.path().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "x").unwrap();
        path.to_string_lossy().into_owned()
    };
    let by = |env: &[(&str, &str)]| crate::update_manager(&ctx(dir.path(), env)).map(|m| m.by);
    let brew = exe("Cellar/pacer/1.0.0/bin/pacer");
    assert_eq!(by(&[("PACER_BIN", &brew)]), Some("homebrew"));
    let bundled = exe("pacer.app/Contents/Resources/pacer");
    assert_eq!(by(&[("PACER_BIN", &bundled)]), Some("desktop"));
    let plain = exe("bin/pacer");
    assert_eq!(by(&[("PACER_BIN", &plain)]), None);
    assert_eq!(
        by(&[("PACER_BIN", &plain), ("PACER_INSTALL_METHOD", "npm")]),
        Some("npm")
    );
    let prefix = dir.path().join("bin").to_string_lossy().into_owned();
    assert_eq!(
        by(&[("PACER_BIN", &plain), ("HOMEBREW_PREFIX", &prefix)]),
        Some("homebrew")
    );
    std::fs::create_dir_all(dir.path().join(".pacer")).unwrap();
    std::fs::write(
        dir.path().join(".pacer/owner.json"),
        r#"{"schema":1,"owner":"desktop","executable":"/Applications/pacer.app/Contents/Resources/pacer","at":1}"#,
    )
    .unwrap();
    assert_eq!(by(&[("PACER_BIN", &plain)]), Some("desktop"));
}

#[test]
fn a_managed_running_executable_counts_even_when_pacer_bin_is_not() {
    // The test binary itself lives outside any bundle, so only PACER_BIN can make it managed;
    // the reverse (PACER_BIN plain, current exe managed) is covered by install_manager directly.
    let dir = tempfile::tempdir().unwrap();
    let managed = dir.path().join("Cellar/pacer/1.0.0/bin/pacer");
    std::fs::create_dir_all(managed.parent().unwrap()).unwrap();
    std::fs::write(&managed, "x").unwrap();
    let c = ctx(dir.path(), &[]);
    assert_eq!(
        crate::install_manager(&c, &managed, false).map(|m| m.by),
        Some("homebrew")
    );
}
