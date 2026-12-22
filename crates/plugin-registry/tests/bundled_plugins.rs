//! M3 N6a1: the bundled plugin rows of the registry and the host-routed calls to a built-in.
//! Everything runs in a temporary home; no child process is started for a bundled plugin.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::result_large_err)]
mod support;
use pacer_foundation::{Ctx, api::CoreError};
use pacer_plugin_host::{host_range_accepts, parse_manifest};
use pacer_plugin_ops::{
    bundled::{self, Builtin, BuiltinCaps},
    config::edit_config,
};
use pacer_plugin_registry::{CallError, CallSeal};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use support::Fx;

const T: Duration = Duration::from_secs(10);

#[test]
fn every_embedded_manifest_passes_the_host_parser_and_the_range_check_agrees() {
    for row in bundled::rows() {
        let parsed = parse_manifest(row.manifest.clone())
            .unwrap_or_else(|e| panic!("{} does not parse: {e:?}", row.id));
        assert_eq!(parsed.id.as_str(), row.id);
        let range = row.manifest["host"].as_str().unwrap();
        assert!(
            host_range_accepts(range, pacer_plugin_protocol::VERSION),
            "{}",
            row.id
        );
    }
    assert_eq!(bundled::rows().len(), 14);
}

#[test]
fn the_snapshot_lists_the_bundled_rows_first_with_the_state_the_table_gives() {
    let fx = Fx::new();
    fx.install("fx-one");
    let host = fx.host();
    let entries = host.snapshot(&fx.ctx).unwrap();
    let ids: Vec<&str> = entries.iter().map(|e| e.id.as_str()).collect();
    let table: Vec<&str> = bundled::rows().iter().map(|r| r.id.as_str()).collect();
    assert_eq!(&ids[..14], &table[..]);
    assert_eq!(ids[14], "fx-one");
    for entry in &entries[..14] {
        assert!(entry.bundled, "{}", entry.id);
        assert_eq!(
            (entry.pid, entry.restarts, entry.served.len()),
            (None, 0, 0)
        );
        assert_eq!(entry.protocol, None);
    }
    let state = |id: &str| entries.iter().find(|e| e.id == id).unwrap().state.clone();
    assert_eq!(state("pacer-usage"), "idle");
    assert_eq!(state("pacer-design"), "disabled");
    assert_eq!(state("assistant-pacer"), "refused");
    assert_eq!(state("fx-one"), "needs_grant");
    assert!(!entries.iter().find(|e| e.id == "fx-one").unwrap().bundled);
}

#[test]
fn a_folder_with_a_bundled_id_is_dropped_and_logged_once() {
    let fx = Fx::new();
    fx.install("pacer-ssh");
    let host = fx.host();
    for _ in 0..3 {
        let entries = host.snapshot(&fx.ctx).unwrap();
        let rows: Vec<_> = entries.iter().filter(|e| e.id == "pacer-ssh").collect();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].bundled);
        assert_eq!(rows[0].manifest.as_ref().unwrap()["version"], "0.1.0");
    }
    let log = fs::read_to_string(fx.ctx.pacer_home.join("logs/plugins/pacer-ssh.log")).unwrap();
    assert_eq!(
        log.matches("installed folder shadows the bundled plugin pacer-ssh")
            .count(),
        1,
        "{log}"
    );
    // The folder is gone and comes back: logged again.
    fs::remove_dir_all(fx.dir("pacer-ssh")).unwrap();
    host.snapshot(&fx.ctx).unwrap();
    fx.install("pacer-ssh");
    host.snapshot(&fx.ctx).unwrap();
    let log = fs::read_to_string(fx.ctx.pacer_home.join("logs/plugins/pacer-ssh.log")).unwrap();
    assert_eq!(
        log.matches("shadows the bundled plugin").count(),
        2,
        "{log}"
    );
    assert_eq!(host.state(&fx.ctx, "pacer-ssh"), Some("idle"));
}

/// A built-in that exercises the broker: each method reports what the call could reach.
#[derive(Default)]
struct Probe {
    running: AtomicUsize,
    peak: AtomicUsize,
}

impl Builtin for Probe {
    fn served(&self) -> &'static [&'static str] {
        &[]
    }
    fn call<'a>(
        &'a self,
        _ctx: &'a Ctx,
        method: &'a str,
        params: Value,
        caps: &'a mut dyn BuiltinCaps,
    ) -> Pin<Box<dyn Future<Output = Result<Value, CoreError>> + Send + 'a>> {
        Box::pin(async move {
            match method {
                "t.capability" => {
                    let name = params["name"].as_str().unwrap_or_default();
                    Ok(match caps.capability(name, params["args"].clone()).await {
                        Ok(value) => json!({"ok": value}),
                        Err((code, message)) => json!({"code": code, "message": message}),
                    })
                }
                "t.sleep" => {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    Ok(json!({}))
                }
                "t.panic" => panic!("probe panics"),
                "t.fail" => Err(CoreError::new(
                    pacer_foundation::api::Code::InvalidInput,
                    "no such project",
                )),
                "t.turn" => {
                    let now = self.running.fetch_add(1, Ordering::SeqCst) + 1;
                    self.peak.fetch_max(now, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    self.running.fetch_sub(1, Ordering::SeqCst);
                    Ok(json!({"peak": self.peak.load(Ordering::SeqCst)}))
                }
                _ => Ok(json!({"method": method})),
            }
        })
    }
}

fn register(fx: &Fx, ids: &[&'static str]) -> (Arc<pacer_plugin_registry::Host>, Arc<Probe>) {
    let host = fx.host();
    let probe = Arc::new(Probe::default());
    host.set_builtins(
        ids.iter()
            .map(|id| (*id, probe.clone() as Arc<dyn Builtin>))
            .collect::<HashMap<_, _>>(),
    );
    (host, probe)
}

async fn call(
    host: &pacer_plugin_registry::Host,
    fx: &Fx,
    id: &str,
    method: &str,
    params: Value,
    deadline: Duration,
) -> Result<Value, CallError> {
    host.call_sealed(&fx.ctx, id, method, params, deadline, CallSeal::default())
        .await
}

fn activity(fx: &Fx) -> String {
    fs::read_to_string(fx.ctx.pacer_home.join("state/activity.jsonl")).unwrap_or_default()
}

#[tokio::test]
async fn an_undeclared_capability_is_denied_and_recorded_like_an_installed_plugins() {
    let fx = Fx::new();
    let (host, _) = register(&fx, &["pacer-notify"]);
    let out = call(
        &host,
        &fx,
        "pacer-notify",
        "t.capability",
        json!({"name": "capability.net.http", "args": {"url": "http://127.0.0.1:1/"}}),
        T,
    )
    .await
    .unwrap();
    assert_eq!(out["code"], "capability_denied", "{out}");
    assert!(activity(&fx).contains("pacer-notify"), "{}", activity(&fx));
    // A declared and granted capability with no issued resource: `log` has none to issue.
    let out = call(
        &host,
        &fx,
        "pacer-notify",
        "t.capability",
        json!({"name": "capability.log", "args": {"level": "info", "message": "hello"}}),
        T,
    )
    .await
    .unwrap();
    assert_eq!(out["ok"]["ok"], true, "{out}");
    let log = fs::read_to_string(fx.ctx.pacer_home.join("logs/plugins/pacer-notify.log")).unwrap();
    assert!(log.contains("hello"), "{log}");
}

#[tokio::test]
async fn a_declared_capability_with_no_issued_resource_is_still_denied() {
    let fx = Fx::new();
    let (host, _) = register(&fx, &["pacer-design"]);
    // pacer-design is off until a covering grant is stored; give it one.
    let grant = bundled::covering_grant("pacer-design").unwrap();
    edit_config(&fx.ctx, "pacer-design", None, Some(Some(grant))).unwrap();
    let out = call(
        &host,
        &fx,
        "pacer-design",
        "t.capability",
        json!({"name": "capability.fs.tree.list", "args": {"tree": "project-x", "path": "."}}),
        T,
    )
    .await
    .unwrap();
    assert!(out["code"].is_string(), "{out}");
    assert!(out.get("ok").is_none(), "{out}");
}

#[tokio::test]
async fn a_call_that_outlasts_its_deadline_times_out() {
    let fx = Fx::new();
    let (host, _) = register(&fx, &["pacer-dev"]);
    let err = call(
        &host,
        &fx,
        "pacer-dev",
        "t.sleep",
        json!({}),
        Duration::from_millis(200),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, CallError::Timeout(_)), "{err:?}");
}

#[tokio::test]
async fn a_panic_is_unavailable_and_an_error_carries_its_message() {
    let fx = Fx::new();
    let (host, _) = register(&fx, &["pacer-dev"]);
    let err = call(&host, &fx, "pacer-dev", "t.panic", json!({}), T)
        .await
        .unwrap_err();
    assert!(matches!(err, CallError::Unavailable(_)), "{err:?}");
    let err = call(&host, &fx, "pacer-dev", "t.fail", json!({}), T)
        .await
        .unwrap_err();
    assert_eq!(err.message(), "plugin pacer-dev: no such project");
    // The host still answers afterwards.
    let ok = call(&host, &fx, "pacer-dev", "t.other", json!({}), T)
        .await
        .unwrap();
    assert_eq!(ok["method"], "t.other");
}

#[tokio::test]
async fn a_plugin_that_is_not_reentrant_takes_one_call_at_a_time() {
    let fx = Fx::new();
    let (host, probe) = register(&fx, &["pacer-notify", "pacer-dev"]);
    let run = |id: &'static str| {
        let (host, ctx) = (host.clone(), fx.ctx.clone());
        async move {
            let mut tasks = Vec::new();
            for _ in 0..3 {
                let (host, ctx) = (host.clone(), ctx.clone());
                tasks.push(tokio::spawn(async move {
                    host.call_sealed(&ctx, id, "t.turn", json!({}), T, CallSeal::default())
                        .await
                        .unwrap()
                }));
            }
            for task in tasks {
                task.await.unwrap();
            }
        }
    };
    run("pacer-notify").await;
    assert_eq!(probe.peak.load(Ordering::SeqCst), 1);
    run("pacer-dev").await;
    assert!(probe.peak.load(Ordering::SeqCst) > 1);
}

#[tokio::test]
async fn a_row_that_is_not_on_answers_with_the_state_text_typescript_gives() {
    let fx = Fx::new();
    let (host, _) = register(&fx, &["pacer-dev", "pacer-design"]);
    let err = call(&host, &fx, "pacer-design", "t.other", json!({}), T)
        .await
        .unwrap_err();
    assert_eq!(err.message(), "plugin pacer-design is disabled");
    edit_config(&fx.ctx, "pacer-dev", Some(true), None).unwrap();
    let err = call(&host, &fx, "pacer-dev", "t.other", json!({}), T)
        .await
        .unwrap_err();
    assert_eq!(err.message(), "plugin pacer-dev is disabled");
    let err = call(
        &host,
        &fx,
        "assistant-pacer",
        "diagnostic.ping",
        json!({}),
        T,
    )
    .await
    .unwrap_err();
    assert!(
        err.message()
            .starts_with("plugin assistant-pacer is refused: native executable"),
        "{err}"
    );
}

#[tokio::test]
async fn every_on_row_answers_diagnostic_ping_and_nothing_else_without_an_implementation() {
    let fx = Fx::new();
    let host = fx.host();
    for id in [
        "pacer-usage",
        "pacer-classify",
        "pacer-ssh",
        "pacer-planners",
    ] {
        assert_eq!(
            call(&host, &fx, id, "diagnostic.ping", json!({}), T)
                .await
                .unwrap(),
            json!({})
        );
        let err = call(&host, &fx, id, "usage.read", json!({}), T)
            .await
            .unwrap_err();
        assert!(matches!(err, CallError::Unavailable(_)), "{err:?}");
    }
    assert!(!host.has_builtin("pacer-usage"));
}
