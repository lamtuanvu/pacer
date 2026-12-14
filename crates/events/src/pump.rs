//! The link pump (`pumpOnce` in `src/link/pump.ts`, R59).
//!
//! One tick reads the change log since the durable cursor plus the active set (or every task on
//! a reconcile), turns what changed into events, publishes them in one outbox transaction with
//! a receipt, then commits the checkpoint (ledger rows and cursor) in one SQLite transaction. A
//! failure at any boundary leaves the old checkpoint, so the next tick reconciles. Ticks are
//! blocking and run on the supervised scheduler; the pump never holds a lock across a call to
//! the inputs.
//!
//! Not ported here: terminal liveness and Orca terminals (S5), the `agent-sessions` config event
//! (S5), session data on task events (S5) and the task-resolution pre-pass (cleanup). The queue
//! drain is its own loop (S1.9a).
use crate::{
    EntityRow, PassView, PumpInputs, alerts, entities, journal, ledger, notifier, pause, phase,
    status_events, task_data,
};
use notifier::Notifier;
use pacer_foundation::{Ctx, fsutil};
use pacer_store::{
    PublishReport, TaskStore, publish, publish_with_hooks, read_latest, rotate_activity,
};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::Path,
    sync::{Arc, Mutex},
};

/// A cheap change poll runs between full passes this often.
pub const STRATEGY_PASS_S: f64 = 15.0;
/// A full reconcile runs at least this often (and at start, on a cursor gap, on request).
pub const RECONCILE_S: f64 = 600.0;
const RECONCILE_PAGE: i64 = 200;
const CHANGES_PAGE: i64 = 500;
/// The status cache's answer before its first refresh; the pump waits instead of alerting.
pub const WARMING_UP: &str = "status is warming up";
const HOST_PROBE_S: f64 = 300.0;
const ENTITY_COUNTS_COALESCE_S: f64 = 1.0;

#[derive(Debug, thiserror::Error)]
pub enum PumpError {
    #[error("pump model read failed; skipped notification/entity pass, retrying next tick: {0}")]
    Inputs(String),
    #[error("task store: {0}")]
    Store(String),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("ledger: {0}")]
    Sql(#[from] rusqlite::Error),
}

#[derive(Clone, Copy, Debug, Default)]
pub struct TickOpts {
    /// Cheap change/active-set poll between periodic passes.
    pub poll: bool,
    /// Walk every task.
    pub reconcile: bool,
}

#[derive(Default)]
struct Memo {
    pass_at: Option<f64>,
    status: Option<Value>,
}

pub struct Pump {
    inputs: Arc<dyn PumpInputs>,
    notifier: Arc<dyn Notifier>,
    memo: Mutex<Memo>,
}

fn read_map<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    fsutil::read_json(path)
}

fn data_equal(prev: &Value, next: &Value) -> bool {
    let (Some(a), Some(b)) = (prev.as_object(), next.as_object()) else {
        return prev == next;
    };
    a.keys().chain(b.keys()).all(|k| a.get(k) == b.get(k))
}

impl Pump {
    pub fn new(inputs: Arc<dyn PumpInputs>, notifier: Arc<dyn Notifier>) -> Self {
        Self {
            inputs,
            notifier,
            memo: Mutex::new(Memo::default()),
        }
    }

    fn memo(&self) -> std::sync::MutexGuard<'_, Memo> {
        self.memo.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn full_tasks(&self, db: &rusqlite::Connection) -> Result<Vec<Value>, PumpError> {
        let mut all = Vec::new();
        let mut seen = HashSet::new();
        let mut before: Option<String> = None;
        loop {
            let page = ledger::id_page(db, before.as_deref(), RECONCILE_PAGE)?;
            let Some(last) = page.last().cloned() else {
                break;
            };
            for task in ledger::records(db, &page)? {
                if seen.insert(task["id"].as_str().unwrap_or("").to_owned()) {
                    all.push(task);
                }
            }
            before = Some(last);
        }
        Ok(all)
    }

    /// One pass. Returns the events this tick published or recovered.
    pub fn tick(&self, ctx: &Ctx, opts: TickOpts) -> Result<Vec<Value>, PumpError> {
        let mut store =
            TaskStore::open(&ctx.pacer_home).map_err(|e| PumpError::Store(e.to_string()))?;
        let db = store
            .connection()
            .map_err(|e| PumpError::Store(e.to_string()))?;
        ledger::ensure(db)?;
        let recovered = journal::recover(ctx, db)?;
        let recovered_notifications = journal::pending_notifications(ctx)?;

        let (last_pass, memo_status) = {
            let memo = self.memo();
            (memo.pass_at, memo.status.clone())
        };
        let task_only = opts.poll
            && !opts.reconcile
            && memo_status.is_some()
            && last_pass.is_some_and(|last| ctx.now >= last && ctx.now - last < STRATEGY_PASS_S);
        let cursor = ledger::read_cursor(db)?;
        // A quiet poll decodes no task, refreshes no status and publishes nothing.
        if task_only
            && recovered_notifications.is_empty()
            && Some(ledger::changes_head(db)?) == cursor
            && ledger::non_terminal_ids(db)?.is_empty()
            && ledger::live_ids(db)?.is_empty()
            && ledger::registry_ids(db)?.is_empty()
        {
            return Ok(recovered);
        }
        let lifecycle = recovered.clone();
        let mut expired: Vec<Value> = pause::expire(ctx).into_iter().collect();
        if !task_only {
            let _ = rotate_activity(ctx);
        }
        let latest = read_latest(ctx);
        let mut out: Vec<Value> = Vec::new();
        let status = if task_only {
            memo_status.unwrap_or(Value::Null)
        } else {
            match self.inputs.status(ctx) {
                Ok(status) => status,
                // The service's status cache is still on its first refresh: nothing to publish.
                Err(message) if message == WARMING_UP => {
                    let mut all = lifecycle;
                    all.append(&mut expired);
                    return Ok(all);
                }
                Err(message) => {
                    if let Some(event) = status_events::status_error(ctx, &latest, &message) {
                        publish(ctx, std::slice::from_ref(&event));
                        out.push(event);
                    }
                    let mut all = lifecycle;
                    all.append(&mut expired);
                    all.extend(out);
                    return Ok(all);
                }
            }
        };
        if !task_only {
            self.memo().status = Some(status.clone());
        }
        let budget = status_events::budget(&status);
        if !task_only {
            let _ = status_events::mode_hold_ended(ctx, &status);
            let _ = status_events::status_activity(ctx, &status);
            if status_events::budget_key(&budget) != status_events::budget_key(&latest["budget"]) {
                out.push(json!({"type":"budget","data":budget}));
            }
            out.extend(status_events::mode_events(ctx, &budget, &latest));
        }

        // Selection: change-log rows since the cursor plus the active set; a full reconcile is
        // the safety net (first tick, cursor gap, request, ten minutes, a full page).
        let changes = ledger::changes_since(db, cursor.unwrap_or(0), CHANGES_PAGE)?;
        let last_reconcile = ledger::read_reconcile_at(db)?;
        let reconcile = opts.reconcile
            || changes.gap
            || changes.task_ids.len() as i64 >= CHANGES_PAGE
            || last_reconcile.is_none_or(|at| ctx.now < at || ctx.now - at >= RECONCILE_S)
            || (cursor.is_none() && ledger::is_empty(db)?);
        let mut selected: HashSet<String> = HashSet::new();
        if !reconcile {
            for event in &recovered_notifications {
                if let Some(id) = event["data"]["id"].as_str() {
                    selected.insert(id.to_owned());
                }
            }
            selected.extend(changes.task_ids.iter().cloned());
            selected.extend(ledger::non_terminal_ids(db)?);
            selected.extend(ledger::live_ids(db)?);
            selected.extend(ledger::registry_ids(db)?);
        }
        let pass_after = if opts.poll {
            STRATEGY_PASS_S
        } else {
            STRATEGY_PASS_S - 1.0
        };
        let pass = !task_only
            && (reconcile || last_pass.is_none_or(|at| ctx.now < at || ctx.now - at >= pass_after));
        if pass {
            self.memo().pass_at = Some(ctx.now);
        }
        let mut fetch: Vec<String> = selected.iter().cloned().collect();
        if pass && !reconcile {
            for id in ledger::snapshot_ids(db, ctx.now)? {
                if !selected.contains(&id) {
                    fetch.push(id);
                }
            }
        }
        let all = if reconcile {
            self.full_tasks(db)?
        } else {
            ledger::records(db, &fetch)?
        };
        let records: Vec<&Value> = all
            .iter()
            .filter(|t| reconcile || !pass || selected.contains(t["id"].as_str().unwrap_or("")))
            .collect();

        // FIX13: running tasks with no progress for no_progress_min.
        let no_progress = self.inputs.no_progress_s(ctx);
        let mut stalls: BTreeMap<String, f64> = BTreeMap::new();
        for task in &all {
            if let Some(since) = phase::stalled_since(task, no_progress, ctx.now) {
                stalls.insert(task["id"].as_str().unwrap_or("").to_owned(), since);
            }
        }

        let ids: Vec<String> = records
            .iter()
            .map(|t| t["id"].as_str().unwrap_or("").to_owned())
            .collect();
        let prior = ledger::read(db, &ids)?;
        let mut known: HashMap<String, String> = HashMap::new();
        let mut times: HashMap<String, f64> = HashMap::new();
        let mut seen_data: HashMap<String, Value> = HashMap::new();
        for row in prior.values() {
            if let Some(state) = &row.state {
                known.insert(row.id.clone(), state.clone());
            }
            if let Some(at) = row.event_at {
                times.insert(row.id.clone(), at);
            }
            if let Some(data) = &row.data {
                seen_data.insert(row.id.clone(), data.clone());
            }
        }
        let mut state_rows: HashSet<String> = HashSet::new();
        let mut data_rows: HashSet<String> = HashSet::new();
        let mut next_data: HashMap<String, Value> = HashMap::new();
        let mut states_changed = false;
        let mut keep_sessions = Vec::new();
        let mut drop_sessions = Vec::new();
        for task in &records {
            let id = task["id"].as_str().unwrap_or("").to_owned();
            let mut data = task_data::task_data(task, self.inputs.as_ref());
            if let Some(session) = pacer_sessions::link::task_session(ctx, &id) {
                if session["live"] == true {
                    keep_sessions.push(id.clone());
                } else {
                    drop_sessions.push(id.clone());
                }
                data["session"] = session;
                data["terminalPresent"] = json!(false);
            } else {
                drop_sessions.push(id.clone());
            }
            if stalls.contains_key(&id) {
                phase::mark_stalled(&mut data);
            }
            let state = data["state"].as_str().unwrap_or("").to_owned();
            let prev = latest["tasks"]
                .as_array()
                .and_then(|tasks| tasks.iter().find(|x| x["id"] == id.as_str()))
                .cloned()
                .or_else(|| seen_data.get(&id).cloned());
            let before = known.get(&id).cloned().or_else(|| {
                prev.as_ref()
                    .and_then(|p| p["state"].as_str().map(str::to_owned))
            });
            if known.get(&id) != Some(&state) {
                known.insert(id.clone(), state.clone());
                states_changed = true;
                state_rows.insert(id.clone());
            }
            if let Some(prev) = &prev {
                if data_equal(prev, &data) {
                    continue;
                }
                // Coalesce progress and live-attempt changes (FIX14); a state change always
                // publishes at once.
                if prev["state"] == data["state"]
                    && phase::only_progress_differs(prev, &data)
                    && ctx.now - times.get(&id).copied().unwrap_or(f64::NEG_INFINITY)
                        < ENTITY_COUNTS_COALESCE_S
                {
                    continue;
                }
            }
            out.push(json!({"type":"task","data":data}));
            times.insert(id.clone(), ctx.now);
            data_rows.insert(id.clone());
            let settled = task_data::is_terminal(&state)
                && state != "needs_input"
                && before.as_deref() != Some(state.as_str())
                && (before.is_some() || latest["seq"].as_f64().unwrap_or(0.0) > 0.0);
            if settled {
                alerts::settled_activity(ctx, self.inputs.as_ref(), task, &data);
                let next = (state != "done")
                    .then(|| self.inputs.retry_target(ctx, task, &status))
                    .flatten();
                out.extend(alerts::settled_alerts(ctx, task, &data, next.as_deref()));
            }
            next_data.insert(id, data);
        }

        // Quota alerts compare the fresh budget with the published one on every status refresh.
        let quota_path = ctx.pacer_home.join("link/quota-alerts.json");
        let mut quota_seen: BTreeMap<String, f64> = if task_only {
            BTreeMap::new()
        } else {
            read_map(&quota_path).unwrap_or_default()
        };
        let mut quota_changed = false;
        if !task_only {
            let (events, changed) = alerts::quota_alerts(ctx, &budget, &latest, &mut quota_seen);
            out.extend(events);
            quota_changed = changed;
        }
        let strategy_seen_path = ctx.pacer_home.join("link/strategy-seen.json");
        let mut strategy_next = None;
        let mut strategy_previous = None;
        if pass {
            let files = self.inputs.strategies(ctx);
            let (events, next, previous) = alerts::strategy_alerts(ctx, &files);
            out.extend(events);
            strategy_next = Some(next);
            strategy_previous = previous;
        }

        let report: Option<PublishReport> = if out.is_empty() {
            None
        } else {
            let before = |entries: &[Value]| {
                journal::prepare(ctx, entries)?;
                seam(ctx, "after_prepare");
                Ok(())
            };
            let mid = |_: &[Value]| {
                seam(ctx, "before_latest");
                Ok(())
            };
            let report = publish_with_hooks(ctx, &out, Some(&before), Some(&mid));
            seam(ctx, "after_append");
            Some(report)
        };
        let report_ok = report
            .as_ref()
            .is_none_or(|r| r.transports.contains(&"outbox"));
        // Ledger data and cursor form one checkpoint. Session membership is S5's.
        if report_ok {
            ledger::transaction(db, || {
                if states_changed || !data_rows.is_empty() {
                    let mut rows: HashMap<String, ledger::Row> = HashMap::new();
                    for id in &state_rows {
                        rows.insert(
                            id.clone(),
                            ledger::Row {
                                id: id.clone(),
                                state: known.get(id).cloned(),
                                ..Default::default()
                            },
                        );
                    }
                    for id in &data_rows {
                        let row = rows.entry(id.clone()).or_insert_with(|| ledger::Row {
                            id: id.clone(),
                            ..Default::default()
                        });
                        row.data = next_data.get(id).cloned();
                        row.event_at = times.get(id).copied();
                    }
                    let rows: Vec<ledger::Row> = rows.into_values().collect();
                    ledger::write(db, &rows)?;
                }
                let next_cursor = if reconcile {
                    changes.head
                } else {
                    changes.last_seq.unwrap_or(changes.head)
                };
                ledger::write_sessions(db, &keep_sessions, &drop_sessions)?;
                if cursor != Some(next_cursor) {
                    ledger::write_cursor(db, next_cursor)?;
                }
                if reconcile {
                    ledger::write_reconcile_at(db, ctx.now)?;
                }
                Ok(())
            })?;
        }

        let mut notification_events: Vec<Value> = recovered.clone();
        notification_events.extend(recovered_notifications.iter().cloned());
        notification_events.extend(out.iter().cloned());
        let changed_task = report_ok && notification_events.iter().any(|e| e["type"] == "task");
        if pass || changed_task {
            if pass {
                let probe = ctx.pacer_home.join("state/host-probe-at.json");
                let last: Option<f64> = read_map(&probe);
                if last.is_none_or(|at| ctx.now < at || ctx.now - at >= HOST_PROBE_S) {
                    self.inputs.probe_hosts(ctx);
                    let _ = fsutil::write_json_atomic(&probe, &ctx.now);
                }
            }
            let first_view = PassView {
                tasks: &all,
                status: &status,
                stalls: &stalls,
                pass,
                attention: &[],
            };
            let mut items = self
                .inputs
                .attention_checked(ctx, &first_view)
                .map_err(|error| {
                    self.memo().pass_at = None;
                    PumpError::Inputs(error)
                })?;
            // FIX13: a stalled delegated task raises an item that interrupts at the default level.
            for (id, since) in &stalls {
                let key = format!("stalled:{id}");
                // A liveness item with the same id stays, but FIX13 still interrupts.
                if let Some(existing) = items.iter_mut().find(|i| i["id"] == key.as_str()) {
                    existing["notify"] = json!("important");
                    continue;
                }
                if let Some(task) = all.iter().find(|t| t["id"] == id.as_str()) {
                    let data = task_data::task_data(task, self.inputs.as_ref());
                    items.push(phase::stalled_item(&data, &task["repo"], *since, ctx.now));
                }
            }
            let view = PassView {
                attention: &items,
                ..first_view
            };
            // Resolve every fallible model input before acknowledging notifications.
            // Like TS buildReadModel throwing, an unavailable source never becomes
            // an authoritative empty set for entityDiff.
            let rows = if pass {
                self.inputs.entities_checked(ctx, &view).map_err(|error| {
                    self.memo().pass_at = None;
                    PumpError::Inputs(error)
                })?
            } else {
                Vec::new()
            };
            let sent = notifier::dispatch_checked(
                ctx,
                &items,
                &notification_events,
                &self.notifier,
                || {
                    if report_ok {
                        journal::finish_notifications(ctx);
                    }
                },
            )?;
            out.extend(sent);
            if pass {
                self.publish_entities(ctx, &rows, &mut out);
            }
        }
        if report_ok {
            journal::finish(ctx);
        }
        if quota_changed
            && report
                .as_ref()
                .is_some_and(|r| r.transports.contains(&"outbox"))
        {
            let _ = fsutil::write_json_atomic(&quota_path, &quota_seen);
        }
        // Acknowledge strategy changes only after their alert reached the outbox.
        if let Some(next) = strategy_next
            && report_ok
            && strategy_previous.as_ref() != Some(&next)
        {
            let _ = fsutil::write_json_atomic(&strategy_seen_path, &next);
        }
        let mut all_events = lifecycle;
        all_events.append(&mut expired);
        all_events.extend(out);
        Ok(all_events)
    }

    fn publish_entities(&self, ctx: &Ctx, rows: &[EntityRow], out: &mut Vec<Value>) {
        let seen_path = ctx.pacer_home.join("link/entities-seen.json");
        let counts_path = ctx.pacer_home.join("link/counts-at.json");
        let prev: Map<String, Value> = read_map(&seen_path).unwrap_or_default();
        let counts_at: f64 = read_map(&counts_path).unwrap_or(f64::NEG_INFINITY);
        let (mut events, mut next) = entities::diff(&prev, rows);
        if ctx.now - counts_at < ENTITY_COUNTS_COALESCE_S {
            events.retain(|e| !entities::is_counts(e));
            match prev.get("counts:counts") {
                Some(old) => {
                    next.insert("counts:counts".into(), old.clone());
                }
                None => {
                    next.remove("counts:counts");
                }
            }
        }
        if events.is_empty() {
            return;
        }
        let report = publish(ctx, &events);
        let counts = events.iter().any(entities::is_counts);
        out.extend(events);
        if report.transports.contains(&"outbox") {
            let _ = fsutil::write_json_atomic(&seen_path, &next);
            if counts {
                let _ = fsutil::write_json_atomic(&counts_path, &ctx.now);
            }
        }
    }
}

/// `PACER_TEST_SEAM_PUMP=after_prepare|before_latest|after_append` kills the service once, at that
/// point of a publication: after the receipt is staged but before the lines are appended, after
/// the lines are appended but before `latest.json` is written, or after the publish but before
/// the checkpoint. A marker file stops it from firing again after a restart.
#[cfg(feature = "test-seams")]
fn seam(ctx: &Ctx, at: &str) {
    if ctx.env.get("PACER_TEST_SEAM_PUMP").map(String::as_str) != Some(at) {
        return;
    }
    let marker = ctx.pacer_home.join("state/pump-seam-fired");
    if marker.exists() || std::fs::write(&marker, b"").is_err() {
        return;
    }
    let _ = rustix::process::kill_process(rustix::process::getpid(), rustix::process::Signal::KILL);
    // SIGKILL is not instant for the calling thread: never go on to the next step.
    loop {
        std::thread::park();
    }
}

#[cfg(not(feature = "test-seams"))]
fn seam(_: &Ctx, _: &str) {}
