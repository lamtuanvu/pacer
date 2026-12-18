//! Native `readAccountUsage` / `refreshAccountUsage` (`src/usage/index.ts`,
//! `src/usage/refresh.ts`). Reads go through the S2 extension door and are filed in the usage
//! ledger (ADR 0035, `pacer-usage-ledger`); the account's reading is the ledger's. Every
//! process-local piece of the TypeScript broker — the memo, shared pending reads, last-good merge,
//! the 10 s race, auth marks and the single-flight refresh coordinator — is mirrored here.

#![allow(clippy::result_large_err)] // CoreError is the shared public operation ABI.

use futures::{
    FutureExt,
    future::{BoxFuture, Shared},
};
use pacer_config::strategy::load_strategy;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_plugin_ops::extension::ExtensionCalls;
use serde_json::{Map, Value, json};
use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};

use crate::{
    evidence::account_scope,
    freshness::{USAGE_MEMO_S, mark_freshness},
    marks::record_auth_reading,
    trace::StatusTimer,
    usage_spec::UsageCall,
};
use pacer_usage_ledger::{account_owners, read_account_ledger, write_ledger};

pub type UsageFuture<'a> = Pin<Box<dyn Future<Output = Result<Value, CoreError>> + Send + 'a>>;

#[derive(Clone, Copy, Debug, Default)]
pub struct ReadMode {
    pub refresh: bool,
    pub cache_only: bool,
    pub read_only: bool,
}

/// Usage readings and refresh, the names the B4/B6/B8 plan consumes (K5).
pub trait UsageReads: Send + Sync {
    /// `readAccountUsage` (`src/usage/index.ts:84-115`): one budget per account.
    fn read_account_usage<'a>(
        &'a self,
        ctx: &'a Ctx,
        account: &'a Value,
        runners: &'a [Value],
        hosts: &'a Value,
        mode: ReadMode,
    ) -> UsageFuture<'a>;

    /// `refreshAccountUsage` (`src/usage/refresh.ts:19-41`).
    fn refresh_account_usage<'a>(
        &'a self,
        ctx: &'a Ctx,
        name: &'a str,
        automatic: bool,
    ) -> UsageFuture<'a>;
}

/// A plugin call channel per request (S2 `DoorCalls`; B0c Rust-sealed calls).
pub trait PluginDoor: Send + Sync {
    fn calls(&self) -> Box<dyn ExtensionCalls + '_>;
}

type SharedReading = Shared<BoxFuture<'static, Value>>;

#[derive(Clone)]
struct Source {
    at: f64,
    value: Option<Value>,
    pending: Option<SharedReading>,
    refreshing: bool,
}

struct Inner {
    door: Arc<dyn PluginDoor>,
    sources: Mutex<HashMap<String, Source>>,
    refresh_pending: Mutex<HashMap<String, SharedReading>>,
    automatic_at: Mutex<HashMap<String, f64>>,
}

/// Removes a `refresh_pending` entry when its owner finishes or is dropped.
struct PendingEntry {
    inner: Arc<Inner>,
    key: String,
}

impl Drop for PendingEntry {
    fn drop(&mut self) {
        self.inner
            .refresh_pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.key);
    }
}

/// Clears a source's pending read when the owner is dropped before the read finished.
struct PendingRead {
    inner: Arc<Inner>,
    key: Option<String>,
}

impl Drop for PendingRead {
    fn drop(&mut self) {
        let Some(key) = self.key.take() else { return };
        if let Some(entry) = self
            .inner
            .sources
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(&key)
        {
            entry.pending = None;
            entry.refreshing = false;
            // Ask again at once rather than trusting a memo of the abandoned attempt.
            entry.at = f64::NEG_INFINITY;
        }
    }
}

/// The process-wide implementation: the TypeScript `sources` memo, `pending`
/// and `automaticAt` maps. Held behind an `Arc` so a shared pending read outlives
/// the caller that started it.
pub struct NativeUsage {
    inner: Arc<Inner>,
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

fn code_name(code: &Code) -> &'static str {
    match code {
        Code::UnknownOp => "unknown_op",
        Code::UnknownTask => "unknown_task",
        Code::InvalidInput => "invalid_input",
        Code::UnknownExecutor => "unknown_executor",
        Code::Conflict => "conflict",
        Code::NotAllowed => "not_allowed",
        Code::NotFound => "not_found",
        Code::TooLarge => "too_large",
        Code::Internal => "internal",
        Code::Unavailable => "unavailable",
        Code::RateLimited => "rate_limited",
        Code::PluginTimeout => "plugin_timeout",
        Code::PluginUnavailable => "plugin_unavailable",
        Code::PluginRefused => "plugin_refused",
        Code::CapabilityDenied => "capability_denied",
        Code::UnknownPlugin => "unknown_plugin",
    }
}

fn without_error_code(mut reading: Value) -> Value {
    if let Some(object) = reading.as_object_mut() {
        object.remove("errorCode");
    }
    reading
}

fn has_windows(reading: &Value) -> bool {
    reading
        .get("windows")
        .and_then(Value::as_array)
        .is_some_and(|w| !w.is_empty())
}

fn merge_last_good(
    last_good: &Value,
    error: &Value,
    code: Option<&str>,
    availability: Option<&Value>,
) -> Value {
    let mut out = without_error_code(last_good.clone());
    out["stale"] = Value::Bool(true);
    out["error"] = error.clone();
    if let Some(code) = code {
        out["errorCode"] = Value::from(code);
    }
    if let Some(availability) = availability {
        out["availability"] = availability.clone();
    }
    out
}

impl NativeUsage {
    pub fn new(door: Arc<dyn PluginDoor>) -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::new(Inner {
                door,
                sources: Mutex::new(HashMap::new()),
                refresh_pending: Mutex::new(HashMap::new()),
                automatic_at: Mutex::new(HashMap::new()),
            }),
        })
    }

    fn source_key(
        ctx: &Ctx,
        cfg: &Value,
        account: Option<&Value>,
        hosts: &Value,
    ) -> (String, String) {
        let source = if text(cfg, "usage") == "quota" {
            if text(cfg, "quotaSource") == "arkcli" {
                "arkcli".to_string()
            } else {
                text(cfg, "id").to_string()
            }
        } else {
            pacer_js_json::stringify(cfg)
        };
        let key = format!(
            "{}:{}:{}:{}",
            ctx.pacer_home.to_string_lossy(),
            source,
            pacer_js_json::stringify(&account.cloned().unwrap_or(Value::Null)),
            pacer_js_json::stringify(hosts)
        );
        (source, key)
    }

    /// One plugin call, with the host-derived spec in the private body.
    async fn base(
        &self,
        ctx: &Ctx,
        cfg: &Value,
        account: Option<&Value>,
        refresh: bool,
        read_only: bool,
    ) -> Result<Value, CoreError> {
        let mut calls = self.inner.door.calls();
        let entries = calls.entries(ctx).await?;
        let spec =
            crate::usage_spec::usage_call_spec(ctx, cfg, account, refresh, read_only, &entries);
        let UsageCall::Plugin {
            plugin,
            params,
            resources,
            account_home,
        } = spec
        else {
            let UsageCall::Immediate(reading) = spec else {
                unreachable!()
            };
            return Ok(reading);
        };
        let body = json!({
            "account": account.map(|a| a.get("name").cloned().unwrap_or(Value::Null)).unwrap_or(Value::Null),
            "cfg": cfg,
            "refresh": refresh,
            "spec": {"params": params, "resources": resources, "accountHome": account_home},
        });
        let reply = calls.call(ctx, &plugin, "usage.read", body).await?;
        if let Some(reading) = reply.get("reading") {
            return Ok(reading.clone());
        }
        // A `{thrown, errorCode}` reply is the TS catch branch: the plugin's
        // failure is an error string in a reading, never a host error.
        let thrown = reply
            .get("thrown")
            .and_then(Value::as_str)
            .unwrap_or("plugin error");
        let mut reading =
            json!({"windows": [], "capturedAt": null, "stale": false, "error": thrown});
        if let Some(code) = reply.get("errorCode").and_then(Value::as_str) {
            reading["errorCode"] = Value::from(code);
        }
        Ok(reading)
    }

    #[allow(clippy::too_many_arguments)]
    async fn read_once(
        &self,
        ctx: Ctx,
        cfg: Value,
        account: Option<Value>,
        hosts: Value,
        source: String,
        key: String,
        mode: ReadMode,
        hit: Option<Source>,
        last_good: Option<Value>,
    ) -> Value {
        let mut timer = StatusTimer::new(&ctx);
        let scope = account.as_ref().map(|a| account_scope(a, &hosts));
        let record = |this: &Self, reading: &Value| {
            if let (Some(account), Some(scope)) = (&account, &scope) {
                let _ = record_auth_reading(
                    &ctx,
                    text(account, "name"),
                    reading,
                    Some(scope),
                    mode.read_only,
                );
            }
            let _ = this;
        };
        let mut transient = false;
        let raced = tokio::time::timeout(
            Duration::from_secs(10),
            self.base(&ctx, &cfg, account.as_ref(), mode.refresh, mode.read_only),
        )
        .await;
        let value = match raced {
            Ok(Ok(reading)) => {
                let reading = without_error_code(reading);
                record(self, &reading);
                let replaces = matches!(
                    reading
                        .get("availability")
                        .and_then(|a| a.get("reason"))
                        .and_then(Value::as_str),
                    Some("authentication_failed" | "subscription_missing")
                );
                let prior = hit.as_ref().and_then(|h| h.value.as_ref());
                if replaces {
                    reading
                } else if let (Some(error), Some(good)) = (
                    reading.get("error"),
                    last_good.as_ref().filter(|good| has_windows(good)),
                ) {
                    merge_last_good(good, error, None, reading.get("availability"))
                } else if let Some(prior) = prior.filter(|p| {
                    p.get("capturedAt")
                        .and_then(Value::as_f64)
                        .is_some_and(|at| {
                            reading
                                .get("capturedAt")
                                .and_then(Value::as_f64)
                                .is_none_or(|new| new < at)
                        })
                }) {
                    prior.clone()
                } else {
                    reading
                }
            }
            Ok(Err(error)) => {
                let code = code_name(&error.code);
                // B1: a missing link (`unavailable`) is transient. It is shown, but never
                // memoized, never recorded as an auth fact and never saved.
                transient = matches!(error.code, Code::Unavailable);
                let reading = json!({
                    "windows": [], "capturedAt": null, "stale": false,
                    "error": format!("CoreError: {}", error.message),
                    "errorCode": code,
                });
                if !transient {
                    record(self, &reading);
                }
                match last_good.as_ref().filter(|good| has_windows(good)) {
                    Some(good) => merge_last_good(good, &reading["error"], Some(code), None),
                    None => reading,
                }
            }
            Err(_) => {
                let reading = json!({
                    "windows": [], "capturedAt": null, "stale": false,
                    "error": format!("Error: usage source {source} timed out"),
                });
                record(self, &reading);
                match last_good.as_ref().filter(|good| has_windows(good)) {
                    Some(good) => merge_last_good(good, &reading["error"], None, None),
                    None => reading,
                }
            }
        };
        timer.phase(&format!(
            "usage.{}",
            if text(&cfg, "quotaSource") == "arkcli" {
                "arkcli"
            } else {
                text(&cfg, "id")
            }
        ));
        // Remember when the source was asked: a failure is an observation of that moment, however
        // often it is read back.
        let mut value = value;
        value["collectedAt"] = Value::from(ctx.now);
        {
            let mut sources = self.inner.sources.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = sources.get_mut(&key) {
                if !transient {
                    entry.value = Some(value.clone());
                } else {
                    // Forget the attempt so the next read asks again at once.
                    entry.at = f64::NEG_INFINITY;
                }
                entry.pending = None;
            }
        }
        value
    }

    async fn cached_base_owned(
        &self,
        ctx: Ctx,
        cfg: Value,
        account: Option<Value>,
        hosts: Value,
        mode: ReadMode,
    ) -> Value {
        let (source, key) = Self::source_key(&ctx, &cfg, account.as_ref(), &hosts);
        let hit = self
            .inner
            .sources
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .cloned();
        if mode.cache_only {
            let reading = hit.as_ref().and_then(|h| h.value.clone());
            return match reading {
                Some(reading) => mark_freshness(&reading, ctx.now),
                None => json!({"windows": [], "capturedAt": null, "stale": true}),
            };
        }
        if let Some(pending) = hit.as_ref().and_then(|h| h.pending.clone()) {
            if !mode.refresh || hit.as_ref().is_some_and(|h| h.refreshing) {
                return pending.await;
            }
            let _ = pending.await;
            let next = ReadMode {
                refresh: true,
                ..mode
            };
            return Box::pin(self.cached_base_owned(ctx, cfg, account, hosts, next)).await;
        }
        if !mode.refresh
            && let Some(hit) = hit.as_ref()
            && let Some(value) = hit.value.as_ref()
            && (0.0..USAGE_MEMO_S).contains(&(ctx.now - hit.at))
        {
            return value.clone();
        }
        let last_good = hit
            .as_ref()
            .and_then(|h| h.value.as_ref())
            .filter(|v| has_windows(v))
            .cloned();
        let shared = {
            let mut sources = self.inner.sources.lock().unwrap_or_else(|e| e.into_inner());
            let entry = sources.entry(key.clone()).or_insert(Source {
                at: ctx.now,
                value: None,
                pending: None,
                refreshing: false,
            });
            entry.at = ctx.now;
            entry.refreshing = mode.refresh;
            let this = NativeUsage {
                inner: self.inner.clone(),
            };
            let read_key = key.clone();
            let future: BoxFuture<'static, Value> = Box::pin(async move {
                this.read_once(
                    ctx, cfg, account, hosts, source, read_key, mode, hit, last_good,
                )
                .await
            });
            let shared = future.shared();
            entry.pending = Some(shared.clone());
            shared
        };
        // A cancelled owner stops driving the read; leaving it registered would make every
        // later read of the source wait on a future nobody polls.
        let mut guard = PendingRead {
            inner: self.inner.clone(),
            key: Some(key),
        };
        let value = shared.await;
        guard.key = None;
        value
    }
}

impl UsageReads for NativeUsage {
    fn read_account_usage<'a>(
        &'a self,
        ctx: &'a Ctx,
        account: &'a Value,
        runners: &'a [Value],
        hosts: &'a Value,
        mode: ReadMode,
    ) -> UsageFuture<'a> {
        let inner = self.inner.clone();
        let ctx = ctx.clone();
        let account = account.clone();
        let runners = runners.to_vec();
        let hosts = hosts.clone();
        Box::pin(async move {
            let this = NativeUsage { inner };
            Ok(this
                .read_filed(&ctx, &account, &runners, &hosts, mode)
                .await)
        })
    }

    fn refresh_account_usage<'a>(
        &'a self,
        ctx: &'a Ctx,
        name: &'a str,
        automatic: bool,
    ) -> UsageFuture<'a> {
        let inner = self.inner.clone();
        let ctx = ctx.clone();
        let name = name.to_string();
        Box::pin(async move {
            let this = NativeUsage { inner };
            this.refresh_owned(&ctx, &name, automatic).await
        })
    }
}

const NO_CLAUDE_READING: &str =
    "no Claude rate-limit data yet (the Claude Code status line writes it)";

fn is_set(reading: &Value, key: &str) -> bool {
    reading.get(key).is_some_and(truthy)
}

fn unix(reading: &Value) -> Option<f64> {
    reading.get("capturedAt").and_then(Value::as_f64)
}

/// `recordInLedger`: file a successful provider reading in the usage ledger under the account's
/// local owner. Claude readings are written where they are captured (status line, stream), not here.
fn record_in_ledger(
    ctx: &Ctx,
    read_only: bool,
    account: &Value,
    reading: &Value,
    asked: bool,
) -> bool {
    let source = reading.get("source").and_then(Value::as_str);
    let Some(captured_at) = unix(reading) else {
        return false;
    };
    if text(account, "kind") == "claude"
        || is_set(reading, "error")
        || is_set(reading, "stale")
        || is_set(reading, "remoteHost")
        || matches!(source, Some("reactive" | "unmetered"))
    {
        return false;
    }
    let Some(own) = account_owners(ctx, account, &json!({}))
        .into_iter()
        .find(|candidate| candidate.host.is_none())
    else {
        return false;
    };
    let without_limit = |reading: &Value| -> Vec<Value> {
        reading["windows"]
            .as_array()
            .map(|w| w.iter().filter(|w| w["name"] != "limit").cloned().collect())
            .unwrap_or_default()
    };
    // Earlier samples the source also returned go in first, oldest first, so a window only they
    // carry is kept by the ledger's own rule for omitted windows.
    let mut earlier: Vec<&Value> = reading["alternatives"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|r| {
                    !is_set(r, "remoteHost")
                        && !is_set(r, "error")
                        && unix(r).is_some_and(|at| at < captured_at)
                })
                .collect()
        })
        .unwrap_or_default();
    earlier.sort_by(|a, b| {
        unix(a)
            .unwrap_or_default()
            .total_cmp(&unix(b).unwrap_or_default())
    });
    // The ledger is a record of what the provider said; failing to save it never fails the read.
    for sample in earlier {
        let entry = json!({
            "capturedAt": unix(sample),
            "source": sample.get("source").and_then(Value::as_str).or(source).unwrap_or("provider-cli"),
            "windows": without_limit(sample),
        });
        write_ledger(ctx, read_only, own.agent, &own.owner, &entry, false);
    }
    let entry = json!({
        "capturedAt": captured_at,
        "source": source.unwrap_or("provider-cli"),
        "windows": without_limit(reading),
        "spendUsd": reading.get("spendUsd").cloned().unwrap_or(Value::Null),
    });
    write_ledger(ctx, read_only, own.agent, &own.owner, &entry, asked)
        != pacer_usage_ledger::LedgerWrite::Skipped
}

/// `undatedReading`: a reading with windows but no time, as it is shown. What a failing source said
/// about the account (signed out, out of credits) was observed when it was asked: an undated reading
/// has no time to lend it, and a fact without a time excludes nothing, so it travels as a reading
/// of its own time.
fn undated_reading(collected: &Value, now: f64) -> Value {
    let mut undated = collected.clone();
    let asked = undated
        .as_object_mut()
        .and_then(|o| {
            o.remove("alternatives");
            o.remove("collectedAt")
        })
        .and_then(|v| v.as_f64());
    if !is_set(collected, "error")
        || (!is_set(collected, "availability") && !is_set(collected, "spending"))
    {
        return undated;
    }
    let Some(object) = undated.as_object_mut() else {
        return undated;
    };
    let availability = object.remove("availability").filter(truthy);
    let spending = object.remove("spending").filter(truthy);
    let mut observed = json!({"windows": [], "capturedAt": asked.unwrap_or(now), "stale": false});
    if let Some(source) = collected.get("source").filter(|s| truthy(s)) {
        observed["source"] = source.clone();
    }
    if let Some(availability) = availability {
        observed["availability"] = availability;
    }
    if let Some(spending) = spending {
        observed["spending"] = spending;
    }
    object.insert("alternatives".into(), json!([observed]));
    undated
}

impl NativeUsage {
    /// `readAccountUsage` (ADR 0035): an account's usage straight from the ledger. Collecting from
    /// a provider and showing a reading are separate: this first lets the account's source file what
    /// it has (Codex logs, a plan command, measured spend; nothing for Claude, whose sessions file
    /// their own), then returns the ledger's reading. A source that fails adds `error` and changes
    /// nothing else.
    async fn read_filed(
        &self,
        ctx: &Ctx,
        account: &Value,
        runners: &[Value],
        known_hosts: &Value,
        mode: ReadMode,
    ) -> Value {
        // A Codex account also reads the folders it has on hosts; a caller that does not pass them
        // gets the configured ones.
        let hosts = if known_hosts.is_object() {
            known_hosts.clone()
        } else if text(account, "kind") == "codex" {
            load_strategy(&ctx.pacer_home)
                .map(|s| s["hosts"].clone())
                .unwrap_or_else(|_| json!({}))
        } else {
            json!({})
        };
        let usage = text(account, "usage");
        if usage == "reactive" || usage == "unmetered" || mode.cache_only {
            return read_account_ledger(ctx, account, &hosts);
        }
        if text(account, "kind") == "claude" {
            let mut filed = read_account_ledger(ctx, account, &hosts);
            if filed["capturedAt"].is_null() {
                filed["error"] = Value::from(NO_CLAUDE_READING);
            }
            return filed;
        }
        let collected = self
            .read_unrecorded(ctx, account, runners, &hosts, mode)
            .await;
        if matches!(
            collected.get("source").and_then(Value::as_str),
            Some("reactive" | "unmetered")
        ) {
            let mut contract = collected;
            if let Some(object) = contract.as_object_mut() {
                object.remove("collectedAt");
            }
            return contract;
        }
        let recorded = record_in_ledger(ctx, mode.read_only, account, &collected, mode.refresh);
        let filed = read_account_ledger(ctx, account, &hosts);
        let collected_at = unix(&collected);
        // A read-only context (a strategy preview) files nothing; it shows what the source just
        // said when that is newer.
        if !recorded
            && mode.read_only
            && !is_set(&collected, "error")
            && !is_set(&collected, "stale")
            && collected_at
                .is_some_and(|at| at <= ctx.now && at > unix(&filed).unwrap_or(f64::NEG_INFINITY))
        {
            let mut unfiled = collected;
            if let Some(object) = unfiled.as_object_mut() {
                object.remove("alternatives");
                object.remove("collectedAt");
            }
            return unfiled;
        }
        // A source that reports windows without saying when (a log line with no timestamp) cannot
        // be filed. It is shown as a reading of unknown age, unless the ledger already has a dated
        // one. A later collection that fails keeps it, with the failure beside it.
        if unix(&filed).is_none() && collected_at.is_none() && has_windows(&collected) {
            return undated_reading(&collected, ctx.now);
        }
        // What the source said about the account itself (signed out, no subscription, credits) was
        // observed when it was collected. When that is the reading just filed, it belongs to it.
        // When the collection failed or filed nothing, it travels as a reading of its own time, so
        // an account that just lost its subscription is excluded at once and never borrows an
        // older reading's time.
        let mut said = Map::new();
        for key in ["availability", "spending"] {
            if is_set(&collected, key) {
                said.insert(key.into(), collected[key].clone());
            }
        }
        let mut failure = Map::new();
        if is_set(&collected, "error") {
            failure.insert("error".into(), collected["error"].clone());
            if is_set(&collected, "errorCode") {
                failure.insert("errorCode".into(), collected["errorCode"].clone());
            }
        }
        let with = |mut base: Value, extra: &Map<String, Value>| {
            if let Some(object) = base.as_object_mut() {
                for (k, v) in extra {
                    object.insert(k.clone(), v.clone());
                }
            }
            base
        };
        if !is_set(&collected, "availability") && !is_set(&collected, "spending") {
            return with(filed, &failure);
        }
        if !is_set(&collected, "error") && unix(&filed).is_some() && unix(&filed) == collected_at {
            return with(filed, &said);
        }
        // Stamped with the moment the source was asked (at most once a minute), not with each read
        // of that answer.
        let asked = collected
            .get("collectedAt")
            .and_then(Value::as_f64)
            .unwrap_or(ctx.now);
        let observed_at = if is_set(&collected, "error") {
            asked
        } else {
            collected_at.unwrap_or(asked)
        };
        let mut observed = json!({"windows": [], "capturedAt": observed_at, "stale": false});
        if is_set(&collected, "source") {
            observed["source"] = collected["source"].clone();
        }
        let observed = with(observed, &said);
        let mut alternatives = vec![observed];
        if let Some(existing) = filed["alternatives"].as_array() {
            alternatives.extend(existing.iter().cloned());
        }
        let mut out = filed;
        out["alternatives"] = Value::Array(alternatives);
        with(out, &failure)
    }

    /// `readAccountUsageUnrecorded`: ask the source (through the memo), file nothing.
    async fn read_unrecorded(
        &self,
        ctx: &Ctx,
        account: &Value,
        runners: &[Value],
        hosts: &Value,
        mode: ReadMode,
    ) -> Value {
        let source = crate::usage_spec::provider_cfg(account, runners);
        let mode = ReadMode {
            cache_only: false,
            ..mode
        };
        if text(&source, "usage") != "metered" {
            return self
                .cached_base_owned(
                    ctx.clone(),
                    source,
                    Some(account.clone()),
                    hosts.clone(),
                    mode,
                )
                .await;
        }
        let mut models: Vec<Value> = Vec::new();
        for runner in runners {
            let model = runner.get("model").cloned().unwrap_or(Value::Null);
            if !models.contains(&model) {
                models.push(model);
            }
        }
        if models.is_empty() {
            return self
                .cached_base_owned(
                    ctx.clone(),
                    source,
                    Some(account.clone()),
                    hosts.clone(),
                    mode,
                )
                .await;
        }
        let mut readings = Vec::new();
        for model in &models {
            let mut cfg = source.clone();
            cfg["model"] = model.clone();
            readings.push(
                self.cached_base_owned(
                    ctx.clone(),
                    cfg,
                    Some(account.clone()),
                    hosts.clone(),
                    mode,
                )
                .await,
            );
        }
        aggregate_metered(&readings)
    }
}

/// The metered per-model merge from `src/usage/index.ts:102-114`.
fn aggregate_metered(readings: &[Value]) -> Value {
    let first = readings.first().cloned().unwrap_or(Value::Null);
    let mut out = first.clone();
    let every: fn(&Value, &str) -> bool = |r, key| r.get(key).is_some_and(|v| !v.is_null());
    let errors: Vec<&str> = readings
        .iter()
        .filter_map(|r| {
            r.get("error")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        })
        .collect();
    if readings.iter().all(|r| every(r, "spendUsd")) {
        let sum: f64 = readings.iter().filter_map(|r| r["spendUsd"].as_f64()).sum();
        out["spendUsd"] = Value::from(sum);
    } else {
        if let Some(object) = out.as_object_mut() {
            object.remove("spendUsd");
        }
    }
    if let Some(windows) = first.get("windows").and_then(Value::as_array).cloned() {
        let merged: Vec<Value> = windows
            .iter()
            .map(|w| {
                let name = w.get("name").and_then(Value::as_str).unwrap_or("");
                let incomplete = readings.iter().any(|r| {
                    r.get("error").is_some_and(truthy)
                        || r["windows"]
                            .as_array()
                            .and_then(|ws| ws.iter().find(|v| v["name"] == name))
                            .and_then(|v| v.get("usedPct"))
                            .is_none_or(Value::is_null)
                });
                let mut out = w.clone();
                out["usedPct"] = if incomplete {
                    Value::Null
                } else {
                    let sum: f64 = readings
                        .iter()
                        .filter_map(|r| {
                            r["windows"]
                                .as_array()
                                .and_then(|ws| ws.iter().find(|v| v["name"] == name))
                                .and_then(|v| v["usedPct"].as_f64())
                        })
                        .sum();
                    Value::from(sum)
                };
                out
            })
            .collect();
        out["windows"] = Value::Array(merged);
    }
    out["capturedAt"] = if readings
        .iter()
        .all(|r| r.get("capturedAt").is_some_and(|v| !v.is_null()))
    {
        Value::from(
            readings
                .iter()
                .filter_map(|r| r["capturedAt"].as_f64())
                .fold(f64::INFINITY, f64::min),
        )
    } else {
        Value::Null
    };
    out["stale"] = Value::Bool(
        readings
            .iter()
            .any(|r| r["stale"].as_bool().unwrap_or(false) || r.get("error").is_some_and(truthy)),
    );
    if errors.is_empty() {
        if let Some(object) = out.as_object_mut() {
            object.remove("error");
        }
    } else {
        out["error"] = Value::from(errors.join("; "));
    }
    if let Some(code) = readings.iter().find_map(|r| {
        if r.get("error").is_some_and(truthy) {
            r["errorCode"].as_str().map(str::to_string)
        } else {
            None
        }
    }) {
        out["errorCode"] = Value::from(code);
    }
    out
}

fn truthy(value: &Value) -> bool {
    pacer_js_json::js_semantics::truthy(value)
}

impl NativeUsage {
    async fn refresh_owned(
        &self,
        ctx: &Ctx,
        name: &str,
        automatic: bool,
    ) -> Result<Value, CoreError> {
        let strategy = load_strategy(&ctx.pacer_home)
            .map_err(|e| CoreError::new(Code::Internal, format!("load strategy: {e}")))?;
        let Some(account) = strategy["accounts"].get(name) else {
            let mut error = CoreError::new(Code::InvalidInput, format!("Unknown account {name}"));
            error.hint = Some("Run pacer account list to see configured accounts.".to_string());
            return Err(error);
        };
        let hosts = strategy["hosts"].clone();
        let key = format!(
            "{}:{}:{}",
            ctx.pacer_home.to_string_lossy(),
            pacer_js_json::stringify(account),
            pacer_js_json::stringify(&hosts)
        );
        let running = {
            self.inner
                .refresh_pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&key)
                .cloned()
        };
        if let Some(running) = running {
            return Ok(running.await);
        }
        let capability = crate::refresh::refresh_capability(account);
        if capability == "unavailable" {
            return Ok(
                json!({"account": name, "capability": capability, "outcome": "unsupported",
                "capturedAt": null, "source": null, "error": null}),
            );
        }
        let runners: Vec<Value> = strategy["runners"]
            .as_object()
            .map(|runners| {
                runners
                    .values()
                    .filter(|runner| runner.get("account").and_then(Value::as_str) == Some(name))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let this = self.inner.clone();
        let ctx = ctx.clone();
        let account = account.clone();
        let name = name.to_string();
        let capability = capability.to_string();
        let job_key = key.clone();
        let future: BoxFuture<'static, Value> = Box::pin(async move {
            let this = NativeUsage { inner: this };
            let prior: Value = this
                .read_filed(
                    &ctx,
                    &account,
                    &runners,
                    &hosts,
                    ReadMode {
                        cache_only: true,
                        ..ReadMode::default()
                    },
                )
                .await;
            let suppressed = automatic
                && ctx.now
                    - this
                        .inner
                        .automatic_at
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get(&job_key)
                        .copied()
                        .unwrap_or(f64::NEG_INFINITY)
                    < crate::refresh::AUTOMATIC_INTERVAL_S;
            let (outcome, reading) = if suppressed {
                ("unchanged", prior)
            } else {
                this.inner
                    .automatic_at
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(job_key.clone(), ctx.now);
                let current: Value = this
                    .read_filed(
                        &ctx,
                        &account,
                        &runners,
                        &hosts,
                        ReadMode {
                            refresh: true,
                            ..ReadMode::default()
                        },
                    )
                    .await;
                let outcome = crate::refresh::refresh_outcome(&capability, &prior, &current);
                (outcome, current)
            };
            json!({
                "account": name,
                "capability": capability,
                "outcome": outcome,
                "capturedAt": reading.get("capturedAt").cloned().unwrap_or(Value::Null),
                "source": reading.get("source").cloned().unwrap_or(Value::Null),
                "error": reading.get("error").cloned().unwrap_or(Value::Null),
            })
        });
        let shared = future.shared();
        self.inner
            .refresh_pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.clone(), shared.clone());
        // The entry goes even when this owner is cancelled mid-read: a stale entry would hand
        // every later refresh of the account the first call's result.
        let _entry = PendingEntry {
            inner: self.inner.clone(),
            key,
        };
        Ok(shared.await)
    }
}
