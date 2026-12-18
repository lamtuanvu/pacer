#![allow(clippy::unwrap_used)]
//! B12-4: native usage reads, memo/last-good/timeout parity and the refresh
//! coordinator. The spec goldens are recorded by
//! `test/native-usage-read-parity.test.ts`.

use pacer_foundation::{
    Ctx,
    api::{Code, OpFuture},
};
use pacer_plugin_ops::extension::EntriesFuture;
use pacer_plugin_ops::public::Entry;
use pacer_status::usage::{NativeUsage, PluginDoor, ReadMode, UsageReads};
use pacer_status::usage_spec::{UsageCall, usage_call_spec};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::Duration,
};

const PLUGIN: &str = "pacer-usage";

enum Reply {
    Value(Value),
    Delayed(Value, Duration),
    Hang,
    Fail(pacer_foundation::api::CoreError),
}

struct Inner {
    entries: Vec<Entry>,
    calls: Vec<(String, String, Value)>,
    replies: VecDeque<Reply>,
}

struct FakeDoor {
    inner: Arc<Mutex<Inner>>,
}

struct FakeCalls {
    inner: Arc<Mutex<Inner>>,
}

impl PluginDoor for FakeDoor {
    fn calls(&self) -> Box<dyn pacer_plugin_ops::extension::ExtensionCalls + '_> {
        Box::new(FakeCalls {
            inner: self.inner.clone(),
        })
    }
}

impl pacer_plugin_ops::extension::ExtensionCalls for FakeCalls {
    fn entries<'a>(&'a mut self, _: &'a Ctx) -> EntriesFuture<'a> {
        let entries = self.inner.lock().unwrap().entries.clone();
        Box::pin(async move { Ok(entries) })
    }

    fn call<'a>(
        &'a mut self,
        _: &'a Ctx,
        id: &'a str,
        method: &'a str,
        params: Value,
    ) -> OpFuture<'a> {
        let reply = {
            let mut inner = self.inner.lock().unwrap();
            inner
                .calls
                .push((id.to_string(), method.to_string(), params));
            inner.replies.pop_front().unwrap_or_else(|| {
                Reply::Value(
                    json!({"reading": {"windows": [], "capturedAt": null, "stale": false}}),
                )
            })
        };
        Box::pin(async move {
            match reply {
                Reply::Value(value) => Ok(value),
                Reply::Delayed(value, delay) => {
                    tokio::time::sleep(delay).await;
                    Ok(value)
                }
                Reply::Hang => std::future::pending().await,
                Reply::Fail(error) => Err(error),
            }
        })
    }
}

fn usage_plugin() -> Entry {
    Entry {
        id: PLUGIN.to_string(),
        manifest: Some(json!({"contributes": {"usage": {
            "providers": ["claude-code", "codex", "arkcli", "metered"]
        }}})),
        bundled: true,
        off_by_default: false,
        grant: json!({}),
        state: "ready".to_string(),
        error: None,
        pid: None,
        served: vec![],
        protocol: None,
        restarts: 0,
    }
}

fn harness(replies: Vec<Reply>, entries: Vec<Entry>) -> (Arc<NativeUsage>, Arc<Mutex<Inner>>) {
    let inner = Arc::new(Mutex::new(Inner {
        entries,
        calls: Vec::new(),
        replies: VecDeque::from(replies),
    }));
    let door = Arc::new(FakeDoor {
        inner: inner.clone(),
    });
    (NativeUsage::new(door), inner)
}

fn ctx(home: &std::path::Path, now: f64) -> Ctx {
    Ctx::with(
        home.to_path_buf(),
        home.join(".pacer"),
        HashMap::from([
            ("HOME".to_string(), home.to_string_lossy().into_owned()),
            ("PATH".to_string(), "/usr/bin:/bin".to_string()),
            ("TMPDIR".to_string(), "/tmp".to_string()),
            ("LANG".to_string(), "en_US.UTF-8".to_string()),
            (
                "XDG_CONFIG_HOME".to_string(),
                home.join(".config").to_string_lossy().into_owned(),
            ),
        ]),
        now,
    )
}

fn account(kind: &str, name: &str) -> Value {
    json!({
        "name": name, "kind": kind, "source": "default", "home": null, "orcaAccount": null,
        "usage": "quota", "usageSource": "native", "quotaSource": null, "model": null,
        "weeklyUsd": null, "weeklyTokens": null, "allowPaid": false, "cooldownS": 21600,
    })
}

fn reading(at: f64, pct: f64) -> Value {
    json!({
        "windows": [{"name": "7d", "usedPct": pct, "resetsAt": null, "lengthS": 604800, "paced": false}],
        "capturedAt": at, "stale": false, "source": "session-log",
    })
}

fn reply(reading: Value) -> Reply {
    Reply::Value(json!({"reading": reading}))
}

fn tokens(value: &Value, home: &std::path::Path) -> Value {
    let text = serde_json::to_string(value)
        .unwrap()
        .replace("{{PACER_HOME}}", &home.join(".pacer").to_string_lossy())
        .replace("{{HOME}}", &home.to_string_lossy());
    serde_json::from_str(&text).unwrap()
}

#[test]
fn usage_call_spec_matches_typescript_goldens() {
    let cases: Vec<Value> = serde_json::from_str(include_str!(
        "../../../test/fixtures/m3/status/usage-spec.json"
    ))
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    std::fs::create_dir_all(home.join("orca/codex-accounts/team/home")).unwrap();
    std::fs::create_dir_all(home.join("accounts/team")).unwrap();
    for case in cases {
        let i = &case["input"];
        let env: HashMap<String, String> = i["env"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    tokens(v, home).as_str().unwrap_or("").to_string(),
                )
            })
            .collect();
        let ctx = Ctx::with(
            home.to_path_buf(),
            home.join(".pacer"),
            env,
            i["now"].as_f64().unwrap(),
        );
        let entries: Vec<Entry> = i["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| Entry {
                id: e["id"].as_str().unwrap().to_string(),
                manifest: Some(e["manifest"].clone()),
                bundled: e["bundled"].as_bool().unwrap_or(false),
                off_by_default: false,
                grant: json!({}),
                state: e["state"].as_str().unwrap_or("ready").to_string(),
                error: None,
                pid: None,
                served: vec![],
                protocol: None,
                restarts: 0,
            })
            .collect();
        let out = match usage_call_spec(
            &ctx,
            &i["cfg"],
            Some(&i["account"]),
            i["refresh"].as_bool().unwrap_or(false),
            i["readOnly"].as_bool().unwrap_or(false),
            &entries,
        ) {
            UsageCall::Immediate(reading) => reading,
            UsageCall::Plugin {
                plugin,
                params,
                resources,
                account_home,
            } => json!({
                "plugin": plugin, "params": params, "resources": resources, "accountHome": account_home,
            }),
        };
        assert_eq!(
            out,
            tokens(&case["expected"], home),
            "case {}",
            case["name"]
        );
    }
}

#[tokio::test]
async fn two_reads_within_the_memo_window_make_one_call() {
    let dir = tempfile::tempdir().unwrap();
    let (usage, inner) = harness(
        vec![reply(reading(1000.0, 20.0)), reply(reading(1000.0, 20.0))],
        vec![usage_plugin()],
    );
    let a = account("codex", "claude");
    let c = ctx(dir.path(), 1000.0);
    let first = usage
        .read_account_usage(&c, &a, &[], &json!({}), ReadMode::default())
        .await
        .unwrap();
    let later = ctx(dir.path(), 1059.0);
    let second = usage
        .read_account_usage(&later, &a, &[], &json!({}), ReadMode::default())
        .await
        .unwrap();
    assert_eq!(first, second);
    assert_eq!(inner.lock().unwrap().calls.len(), 1);
}

#[tokio::test]
async fn refresh_while_a_read_is_pending_waits_then_calls_again() {
    let dir = tempfile::tempdir().unwrap();
    let (usage, inner) = harness(
        vec![
            Reply::Delayed(
                json!({"reading": reading(1000.0, 20.0)}),
                Duration::from_millis(150),
            ),
            reply(reading(1100.0, 30.0)),
        ],
        vec![usage_plugin()],
    );
    let a = account("codex", "claude");
    // Both read at 1100: a capture after the reading's own clock is rejected by the ledger.
    let c = ctx(dir.path(), 1100.0);
    let usage2 = usage.clone();
    let first_account = a.clone();
    let first = tokio::spawn(async move {
        usage2
            .read_account_usage(&c, &first_account, &[], &json!({}), ReadMode::default())
            .await
    });
    tokio::task::yield_now().await;
    let current = usage
        .read_account_usage(
            &ctx(dir.path(), 1100.0),
            &a,
            &[],
            &json!({}),
            ReadMode {
                refresh: true,
                ..ReadMode::default()
            },
        )
        .await
        .unwrap();
    let first = first.await.unwrap().unwrap();
    // Both answer from the ledger, where the refresh's newer capture has replaced the older one.
    assert_eq!(first["windows"][0]["usedPct"], 30.0);
    assert_eq!(current["windows"][0]["usedPct"], 30.0);
    assert_eq!(inner.lock().unwrap().calls.len(), 2);
}

#[tokio::test]
async fn a_failed_refresh_keeps_the_last_good_reading_and_reports_the_failure_beside_it() {
    let dir = tempfile::tempdir().unwrap();
    let (usage, _) = harness(
        vec![
            reply(reading(1000.0, 20.0)),
            Reply::Value(json!({"thrown": "CoreError: provider offline", "errorCode": null})),
        ],
        vec![usage_plugin()],
    );
    let a = account("codex", "claude");
    usage
        .read_account_usage(
            &ctx(dir.path(), 1000.0),
            &a,
            &[],
            &json!({}),
            ReadMode::default(),
        )
        .await
        .unwrap();
    let out = usage
        .read_account_usage(
            &ctx(dir.path(), 1100.0),
            &a,
            &[],
            &json!({}),
            ReadMode {
                refresh: true,
                ..ReadMode::default()
            },
        )
        .await
        .unwrap();
    // The failure is reported next to the ledger's reading and never ages it (ADR 0035).
    assert_eq!(out["stale"], false);
    assert_eq!(out["error"], "CoreError: provider offline");
    assert_eq!(out["windows"][0]["usedPct"], 20.0);
    assert_eq!(out["capturedAt"], 1000.0);
}

#[tokio::test]
async fn authentication_failure_replaces_history() {
    let dir = tempfile::tempdir().unwrap();
    let fresh = json!({
        "windows": [{"name": "7d", "usedPct": 42, "resetsAt": null, "lengthS": 604800, "paced": false}],
        "capturedAt": 1100, "stale": false, "source": "session-log",
        "availability": {"reason": "authentication_failed"},
    });
    let (usage, _) = harness(
        vec![reply(reading(1000.0, 20.0)), reply(fresh.clone())],
        vec![usage_plugin()],
    );
    let a = account("codex", "claude");
    usage
        .read_account_usage(
            &ctx(dir.path(), 1000.0),
            &a,
            &[],
            &json!({}),
            ReadMode::default(),
        )
        .await
        .unwrap();
    let out = usage
        .read_account_usage(
            &ctx(dir.path(), 1100.0),
            &a,
            &[],
            &json!({}),
            ReadMode {
                refresh: true,
                ..ReadMode::default()
            },
        )
        .await
        .unwrap();
    // The reading just filed, with what the source said about the account beside it.
    assert_eq!(
        pacer_js_json::stringify(&out),
        pacer_js_json::stringify(&fresh)
    );
}

#[tokio::test]
async fn a_regressed_captured_at_keeps_the_previous_reading() {
    let dir = tempfile::tempdir().unwrap();
    let (usage, _) = harness(
        vec![reply(reading(1000.0, 20.0)), reply(reading(900.0, 5.0))],
        vec![usage_plugin()],
    );
    let a = account("codex", "claude");
    let first = usage
        .read_account_usage(
            &ctx(dir.path(), 1000.0),
            &a,
            &[],
            &json!({}),
            ReadMode::default(),
        )
        .await
        .unwrap();
    let second = usage
        .read_account_usage(
            &ctx(dir.path(), 1100.0),
            &a,
            &[],
            &json!({}),
            ReadMode {
                refresh: true,
                ..ReadMode::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(second, first);
}

#[tokio::test(start_paused = true)]
async fn a_call_that_never_answers_times_out_after_ten_seconds() {
    let dir = tempfile::tempdir().unwrap();
    let (usage, _) = harness(vec![Reply::Hang], vec![usage_plugin()]);
    let a = account("codex", "codex");
    let out = usage
        .read_account_usage(
            &ctx(dir.path(), 1000.0),
            &a,
            &[],
            &json!({}),
            ReadMode::default(),
        )
        .await
        .unwrap();
    assert_eq!(out["error"], "Error: usage source codex timed out");
    assert_eq!(out["stale"], false);
    assert_eq!(out["windows"], json!([]));
}

#[tokio::test]
async fn cache_only_reads_the_ledger_and_makes_no_call() {
    let dir = tempfile::tempdir().unwrap();
    let (usage, inner) = harness(vec![], vec![usage_plugin()]);
    let a = account("codex", "claude");
    let out = usage
        .read_account_usage(
            &ctx(dir.path(), 1000.0),
            &a,
            &[],
            &json!({}),
            ReadMode {
                cache_only: true,
                ..ReadMode::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        out,
        json!({"windows": [], "capturedAt": null, "stale": false})
    );
    assert_eq!(inner.lock().unwrap().calls.len(), 0);
}

#[tokio::test]
async fn read_only_files_nothing_and_shows_what_the_source_said() {
    let dir = tempfile::tempdir().unwrap();
    let (usage, _) = harness(
        vec![
            Reply::Value(json!({"reading": {
                "windows": [], "capturedAt": null, "stale": false,
                "error": "not logged in", "source": "status-line",
            }})),
            reply(reading(990.0, 25.0)),
        ],
        vec![usage_plugin()],
    );
    let a = account("codex", "claude");
    let read_only = ReadMode {
        read_only: true,
        ..ReadMode::default()
    };
    usage
        .read_account_usage(&ctx(dir.path(), 1000.0), &a, &[], &json!({}), read_only)
        .await
        .unwrap();
    // A later read, past the memo, finds a reading. A strategy preview files nothing but shows it.
    let out = usage
        .read_account_usage(&ctx(dir.path(), 1100.0), &a, &[], &json!({}), read_only)
        .await
        .unwrap();
    assert_eq!(out["windows"][0]["usedPct"], 25.0);
    assert!(!dir.path().join(".pacer/usage").exists(), "filed");
    assert!(!dir.path().join(".pacer/state/auth-failed.json").exists());
}

#[tokio::test]
async fn metered_readings_aggregate_per_model() {
    let dir = tempfile::tempdir().unwrap();
    let (usage, inner) = harness(
        vec![
            reply(
                json!({"windows": [{"name": "7d", "usedPct": 20, "resetsAt": null, "lengthS": 604800, "paced": false}],
                "capturedAt": 1000.0, "stale": false, "spendUsd": 1.0, "source": "metered"}),
            ),
            reply(
                json!({"windows": [{"name": "7d", "usedPct": 30, "resetsAt": null, "lengthS": 604800, "paced": false}],
                "capturedAt": 900.0, "stale": false, "spendUsd": 2.0, "source": "metered"}),
            ),
        ],
        vec![usage_plugin()],
    );
    let a = json!({
        "name": "api", "kind": "endpoint", "source": "opencode", "home": null, "orcaAccount": null,
        "usage": "metered", "usageSource": "metered", "quotaSource": null, "model": null,
        "weeklyUsd": null, "weeklyTokens": null, "allowPaid": false, "cooldownS": 0,
    });
    let runners = vec![json!({"model": "public/a"}), json!({"model": "public/b"})];
    let out = usage
        .read_account_usage(
            &ctx(dir.path(), 1000.0),
            &a,
            &runners,
            &json!({}),
            ReadMode::default(),
        )
        .await
        .unwrap();
    assert_eq!(inner.lock().unwrap().calls.len(), 2);
    assert_eq!(out["windows"][0]["usedPct"], 50.0);
    assert_eq!(out["spendUsd"], 3.0);
    assert_eq!(out["capturedAt"], 900.0);
}

#[tokio::test]
async fn the_newest_of_the_local_and_host_readings_in_the_ledger_is_the_account_reading() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(dir.path(), 1300.0);
    let a = account("codex", "codex");
    let hosts =
        json!({"remote": {"alias": "remote", "ssh": null, "accounts": {"codex": {"home": null}}}});
    // A host probe filed a newer reading under the account's folder on that host.
    let remote = pacer_usage_ledger::account_owners(&c, &a, &hosts)
        .into_iter()
        .find(|o| o.host.as_deref() == Some("remote"))
        .unwrap();
    let filed = pacer_usage_ledger::write_ledger(
        &c,
        false,
        remote.agent,
        &remote.owner,
        &reading(1200.0, 70.0),
        false,
    );
    assert_eq!(filed, pacer_usage_ledger::LedgerWrite::Written);
    let (usage, inner) = harness(vec![reply(reading(1000.0, 20.0))], vec![usage_plugin()]);
    let out = usage
        .read_account_usage(&c, &a, &[], &hosts, ReadMode::default())
        .await
        .unwrap();
    assert_eq!(inner.lock().unwrap().calls.len(), 1);
    assert_eq!(out["capturedAt"], 1200.0);
    assert_eq!(out["remoteHost"], "remote");
    assert_eq!(out["windows"][0]["usedPct"], 70.0);
    // The local reading was filed under the local folder and is still there.
    let local = pacer_usage_ledger::account_owners(&c, &a, &hosts)
        .into_iter()
        .find(|o| o.host.is_none())
        .unwrap();
    let kept = pacer_usage_ledger::read_ledger(&c, local.agent, &local.owner.id).unwrap();
    assert_eq!(kept.captured_at, 1000.0);
}

fn strategy(dir: &std::path::Path, accounts: Value, runners: Value) {
    let mut all = json!({"claude": {"kind": "claude"}});
    if let Some(extra) = accounts.as_object() {
        for (name, value) in extra {
            all[name.as_str()] = value.clone();
        }
    }
    let mut all_runners = json!({"claude-code": {"agent": "claude-code", "account": "claude"}});
    if let Some(extra) = runners.as_object() {
        for (name, value) in extra {
            all_runners[name.as_str()] = value.clone();
        }
    }
    std::fs::create_dir_all(dir.join(".pacer")).unwrap();
    std::fs::write(
        dir.join(".pacer/strategy.yaml"),
        pacer_js_json::stringify(&json!({
            "planner": {"agent": "claude-code", "account": "claude"},
            "accounts": all,
            "runners": all_runners,
            "routing": [],
        })),
    )
    .unwrap();
}

#[tokio::test]
async fn refresh_rejects_an_unknown_account_with_a_hint() {
    let dir = tempfile::tempdir().unwrap();
    strategy(dir.path(), json!({}), json!({}));
    let (usage, inner) = harness(vec![], vec![usage_plugin()]);
    let error = usage
        .refresh_account_usage(&ctx(dir.path(), 1000.0), "x", false)
        .await
        .unwrap_err();
    assert_eq!(error.code, Code::InvalidInput);
    assert_eq!(error.message, "Unknown account x");
    assert_eq!(
        error.hint.as_deref(),
        Some("Run pacer account list to see configured accounts.")
    );
    assert_eq!(inner.lock().unwrap().calls.len(), 0);
}

#[tokio::test]
async fn refresh_of_an_unavailable_capability_makes_no_call() {
    let dir = tempfile::tempdir().unwrap();
    strategy(
        dir.path(),
        json!({"idle": {"name": "idle", "kind": "cursor", "usage": "reactive", "source": "default"}}),
        json!({}),
    );
    let (usage, inner) = harness(vec![], vec![usage_plugin()]);
    let out = usage
        .refresh_account_usage(&ctx(dir.path(), 1000.0), "idle", false)
        .await
        .unwrap();
    assert_eq!(out["outcome"], "unsupported");
    assert_eq!(out["capability"], "unavailable");
    assert_eq!(inner.lock().unwrap().calls.len(), 0);
}

#[tokio::test]
async fn automatic_refresh_twice_within_fifteen_minutes_is_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    strategy(
        dir.path(),
        json!({"team": {"name": "team", "kind": "codex", "source": "default", "usage": "quota", "usageSource": "native"}}),
        json!({}),
    );
    let (usage, inner) = harness(
        vec![
            reply(reading(1000.0, 30.0)), // first refresh; the prior reads the ledger and calls nothing
            reply(reading(1050.0, 40.0)), // second refresh, suppressed
        ],
        vec![usage_plugin()],
    );
    let first = usage
        .refresh_account_usage(&ctx(dir.path(), 1000.0), "team", true)
        .await
        .unwrap();
    let second = usage
        .refresh_account_usage(&ctx(dir.path(), 1060.0), "team", true)
        .await
        .unwrap();
    assert_eq!(first["outcome"], "updated");
    assert_eq!(second["outcome"], "unchanged");
    assert_eq!(inner.lock().unwrap().calls.len(), 1);
}

#[tokio::test]
async fn two_concurrent_refreshes_share_one_job() {
    let dir = tempfile::tempdir().unwrap();
    strategy(
        dir.path(),
        json!({"team": {"name": "team", "kind": "codex", "source": "default", "usage": "quota", "usageSource": "native"}}),
        json!({}),
    );
    let (usage, inner) = harness(
        vec![
            Reply::Delayed(
                json!({"reading": {"windows": [], "capturedAt": null, "stale": true}}),
                Duration::from_millis(150),
            ),
            reply(reading(1100.0, 30.0)),
        ],
        vec![usage_plugin()],
    );
    let c = ctx(dir.path(), 1000.0);
    let one = usage.clone();
    let first = tokio::spawn(async move { one.refresh_account_usage(&c, "team", false).await });
    tokio::task::yield_now().await;
    let second = usage
        .refresh_account_usage(&ctx(dir.path(), 1000.0), "team", false)
        .await
        .unwrap();
    let first = first.await.unwrap().unwrap();
    assert_eq!(first, second);
    assert_eq!(inner.lock().unwrap().calls.len(), 1);
}

#[tokio::test]
async fn a_missing_core_link_is_not_memoized_or_saved() {
    use pacer_foundation::api::CoreError;
    let dir = tempfile::tempdir().unwrap();
    let (usage, inner) = harness(
        vec![
            Reply::Fail(CoreError::new(
                Code::Unavailable,
                "core plugin channel is not ready",
            )),
            reply(reading(1000.0, 20.0)),
        ],
        vec![usage_plugin()],
    );
    let a = account("codex", "claude");
    let first = usage
        .read_account_usage(
            &ctx(dir.path(), 1000.0),
            &a,
            &[],
            &json!({}),
            ReadMode::default(),
        )
        .await
        .unwrap();
    assert!(first["error"].as_str().unwrap().contains("not ready"));
    assert!(!dir.path().join(".pacer/usage").exists(), "filed");
    // Ten seconds later, well inside the 60 s memo: it asks again and gets the reading.
    let second = usage
        .read_account_usage(
            &ctx(dir.path(), 1010.0),
            &a,
            &[],
            &json!({}),
            ReadMode::default(),
        )
        .await
        .unwrap();
    assert_eq!(second["windows"][0]["usedPct"], 20.0);
    assert_eq!(inner.lock().unwrap().calls.len(), 2);
}

#[tokio::test]
async fn a_cancelled_refresh_owner_leaves_no_pending_entry() {
    let dir = tempfile::tempdir().unwrap();
    strategy(
        dir.path(),
        json!({"team": {"name": "team", "kind": "codex", "source": "default", "usage": "quota", "usageSource": "native"}}),
        json!({}),
    );
    let (usage, inner) = harness(
        vec![Reply::Hang, reply(reading(1000.0, 30.0))],
        vec![usage_plugin()],
    );
    let c = ctx(dir.path(), 1000.0);
    let one = usage.clone();
    let owner = tokio::spawn(async move { one.refresh_account_usage(&c, "team", false).await });
    while inner.lock().unwrap().calls.is_empty() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    owner.abort();
    let _ = owner.await;
    // A leftover entry would hand this caller the hung read; it must make its own.
    let waited = tokio::time::timeout(
        Duration::from_secs(5),
        usage.refresh_account_usage(&ctx(dir.path(), 1000.0), "team", false),
    )
    .await;
    // A later refresh must not wait on the cancelled owner.
    assert!(
        waited.is_ok(),
        "a later refresh waited on the cancelled owner"
    );
    let next = waited.unwrap().unwrap();
    assert_eq!(next["outcome"], "updated", "{next}");
    assert_eq!(inner.lock().unwrap().calls.len(), 2);
}

#[test]
fn claude_code_quota_names_no_plugin_call_because_sessions_file_their_own_readings() {
    // ADR 0035: the ledger holds Claude Code's readings, so the call spec is an empty reading
    // with no plugin, no cache file and no account folder, even when a usage plugin is enabled.
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(dir.path(), 1000.0);
    let cfg = json!({"id": "claude-code", "usage": "quota"});
    let account = account("claude", "claude");
    match usage_call_spec(&c, &cfg, Some(&account), true, false, &[usage_plugin()]) {
        UsageCall::Immediate(reading) => {
            assert_eq!(
                reading,
                json!({"windows": [], "capturedAt": null, "stale": false})
            );
        }
        UsageCall::Plugin { .. } => panic!("a Claude Code reading is never asked of a plugin"),
    }
}
