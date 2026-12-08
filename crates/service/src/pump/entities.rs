//! Entity rows, task diffs and the pump's published-state ledger.
//!
//! The ledger is the legacy `link/task-*.json` set: the TypeScript pump mirrors
//! its SQLite tables into these files on every checkpoint (rollback bridge), so
//! both runtimes read and write one shared view of what was already published.

use pacer_foundation::{Ctx, fsutil};
use pacer_store::{TaskFilter, TaskStore};
use serde_json::{Map, Value, json};
use std::{collections::BTreeMap, fs, io, path::PathBuf};

/// Clip a string by UTF-16 code units, as `src/link/envelope.ts:clip` does.
pub fn clip(s: &str, max: usize) -> String {
    let mut units = 0;
    let mut out = String::new();
    for c in s.chars() {
        let width = c.len_utf16();
        if units + width > max {
            break;
        }
        units += width;
        out.push(c);
    }
    if units < s.encode_utf16().count() {
        // JS sliceText keeps `max - 3` units and appends an ellipsis.
        let mut cut = String::new();
        let mut used = 0;
        for c in s.chars() {
            let width = c.len_utf16();
            if used + width > max.saturating_sub(3) {
                break;
            }
            used += width;
            cut.push(c);
        }
        format!("{cut}...")
    } else {
        out
    }
}

pub fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

pub fn number(value: &Value, key: &str) -> Option<f64> {
    value.get(key).and_then(Value::as_f64)
}

pub fn is_object(value: &Value) -> bool {
    value.is_object()
}

/// `visibleTaskState` in `src/tasks/types.ts`: a running task with an unanswered
/// question is shown as `needs_input`.
pub fn visible_task_state(task: &Value) -> &str {
    if task["state"] == "running"
        && task
            .get("question")
            .is_some_and(|q| q.get("answer").is_none())
    {
        "needs_input"
    } else {
        text(task, "state").unwrap_or("")
    }
}

pub fn is_terminal(state: &str) -> bool {
    matches!(
        state,
        "done" | "partial" | "failed" | "limit" | "stopped" | "needs_input"
    )
}

fn title(task: &Value) -> String {
    if let Some(explicit) = text(task, "title")
        && !explicit.trim().is_empty()
    {
        return clip(explicit.trim(), 120);
    }
    let goal = task
        .get("brief")
        .and_then(|b| text(b, "goal"))
        .unwrap_or("");
    // `goalTitle` keeps the first meaningful line, then clips it.
    let first = goal
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    let id = text(task, "id").unwrap_or("");
    let first = first
        .strip_prefix(id)
        .unwrap_or(first)
        .trim_start_matches([':', ' ', '-']);
    clip(if first.is_empty() { id } else { first }, 120)
}

fn acceptance_state(task: &Value) -> &str {
    if let Some(accepted) = task
        .pointer("/result/acceptance/passed")
        .and_then(Value::as_bool)
    {
        return if accepted { "passed" } else { "failed" };
    }
    if task.pointer("/brief/acceptance").is_some() {
        return if task.pointer("/progress/phase").and_then(Value::as_str) == Some("testing") {
            "running"
        } else {
            "pending"
        };
    }
    "none"
}

fn alive(pid: Option<&Value>) -> bool {
    let Some(pid) = pid.and_then(Value::as_i64) else {
        return false;
    };
    if pid <= 0 {
        return false;
    }
    use nix::sys::signal::kill;
    match kill(nix::unistd::Pid::from_raw(pid as i32), None) {
        Ok(()) => true,
        Err(nix::errno::Errno::EPERM) => true,
        Err(_) => false,
    }
}

fn optional(value: &Value, key: &str) -> Value {
    value
        .get(key)
        .filter(|v| !v.is_null())
        .cloned()
        .unwrap_or(Value::Null)
}

/// One-to-one port of `taskData` (`src/link/pump.ts:57-77`).
pub fn task_data(task: &Value) -> Value {
    let last = task
        .get("attempts")
        .and_then(Value::as_array)
        .and_then(|a| a.last());
    let state = visible_task_state(task);
    let updated_at = [
        number(task, "createdAt").unwrap_or(0.0),
        last.and_then(|a| number(a, "startedAt")).unwrap_or(0.0),
        last.and_then(|a| number(a, "endedAt")).unwrap_or(0.0),
        number(task, "attemptStartedAt").unwrap_or(0.0),
        task.pointer("/reviewRequest/at")
            .and_then(Value::as_f64)
            .unwrap_or(0.0),
        task.pointer("/stopPending/requestedAt")
            .and_then(Value::as_f64)
            .unwrap_or(0.0),
        task.pointer("/question/at")
            .and_then(Value::as_f64)
            .unwrap_or(0.0),
        task.pointer("/question/answeredAt")
            .and_then(Value::as_f64)
            .unwrap_or(0.0),
    ]
    .into_iter()
    .fold(f64::NEG_INFINITY, f64::max);
    let result = optional(task, "result");
    let pick = |key: &str| -> Value {
        let candidates = [
            result.get(key).cloned(),
            Some(optional(task, key)),
            last.and_then(|a| a.get(key).cloned()),
        ];
        candidates
            .into_iter()
            .flatten()
            .find(|v| !v.is_null() && !v.as_str().is_some_and(str::is_empty))
            .unwrap_or(Value::Null)
    };
    let mut data = json!({
        "id": text(task, "id").unwrap_or(""),
        "title": title(task),
        "state": state,
        "goal": clip(task.get("brief").and_then(|b| text(b, "goal")).unwrap_or(""), 200),
        "executor": pick("executor"),
        "backend": pick("backend"),
        "worktree": pick("worktree"),
        "updatedAt": updated_at,
        "acceptanceState": acceptance_state(task),
        // `sessionTaskData` adds this to every task after `taskData`; the
        // no-session case is what an ordinary task resolves to.
        "session": json!({"host":"none","live":false,"controller":null,"active":null,"viewers":0}),
        "terminalPresent": false,
    });
    // `data` is built by `json!({..})` above, so it is always an object.
    let Some(fields) = data.as_object_mut() else {
        return data;
    };
    for key in [
        "account",
        "model",
        "question",
        "interactionMode",
        "conversation",
        "reviewRequest",
        "stopPending",
        "review",
        "resolved",
        "retryOf",
        "retriedBy",
        "brokenExecutor",
        "brokenReason",
        "attemptStartedAt",
        "diagnosticCheck",
        "diagnosticRecheck",
    ] {
        if let Some(value) = task.get(key)
            && !value.is_null()
            && !(value.as_str().is_some_and(str::is_empty))
        {
            fields.insert(key.to_owned(), value.clone());
        }
    }
    if task.get("dismissed") == Some(&Value::Bool(true)) {
        fields.insert("dismissed".into(), json!(true));
    }
    if let Some(placement) = task.get("placement")
        && placement.get("why").is_some_and(Value::is_string)
        && let Some(mode) = placement.get("mode").and_then(Value::as_str)
    {
        fields.insert(
            "placement".into(),
            json!({"mode": mode, "why": text(placement, "why").unwrap_or("")}),
        );
    }
    if matches!(state, "running" | "queued") {
        if let Some(progress) = task.get("progress")
            && progress.get("phase").is_some_and(Value::is_string)
        {
            fields.insert(
                "progress".into(),
                json!({
                    "phase": text(progress, "phase").unwrap_or(""),
                    "lastOutputAt": optional(progress, "lastOutputAt"),
                    "files": optional(progress, "files"),
                    "commits": optional(progress, "commits"),
                    "logBytes": optional(progress, "logBytes"),
                }),
            );
        }
        fields.insert("runnerAlive".into(), json!(alive(task.get("runnerPid"))));
    }
    data
}

/// `entityDiff` in `src/link/pump.ts:79-87`: removals precede upserts so the
/// counts entity stays last, and the next fingerprint is returned for the ledger.
pub fn entity_diff(
    prev: &BTreeMap<String, String>,
    rows: &[(String, String, Value)],
) -> (Vec<Value>, BTreeMap<String, String>) {
    let mut next = BTreeMap::new();
    let mut upserts = Vec::new();
    let mut removals = Vec::new();
    for (kind, id, value) in rows {
        let key = format!("{kind}:{id}");
        let encoded = serde_json::to_string(value).unwrap_or_default();
        next.insert(key.clone(), encoded.clone());
        if prev.get(&key) != Some(&encoded) {
            upserts.push(json!({"type":"entity","data":{"kind":kind,"id":id,"value":value}}));
        }
    }
    for key in prev.keys() {
        if !next.contains_key(key) {
            let (kind, id) = key.split_once(':').unwrap_or((key.as_str(), ""));
            removals.push(json!({"type":"entity","data":{"kind":kind,"id":id,"removed":true}}));
        }
    }
    removals.extend(upserts);
    (removals, next)
}

pub struct Ledger {
    pub data: BTreeMap<String, Value>,
    pub states: BTreeMap<String, String>,
    pub times: BTreeMap<String, f64>,
    pub cursor: Option<f64>,
}

impl Ledger {
    fn path(ctx: &Ctx, name: &str) -> PathBuf {
        ctx.pacer_home.join("link").join(name)
    }

    pub fn read(ctx: &Ctx) -> Self {
        let data =
            fsutil::read_json::<BTreeMap<String, Value>>(&Self::path(ctx, "task-data-seen.json"))
                .unwrap_or_default();
        let states =
            fsutil::read_json::<BTreeMap<String, String>>(&Self::path(ctx, "task-states.json"))
                .unwrap_or_default();
        let times =
            fsutil::read_json::<BTreeMap<String, f64>>(&Self::path(ctx, "task-events-at.json"))
                .unwrap_or_default();
        // Rust's cursor mirror is written beside the SQLite `pump_cursor` table.
        // The TypeScript pump reads the table; both are seeded by the parity fixtures.
        let cursor = fsutil::read_json::<f64>(&ctx.pacer_home.join("state/pump-cursor.json"));
        Self {
            data,
            states,
            times,
            cursor,
        }
    }

    /// Import the SQLite cursor when the JSON mirror is missing (a TS-written home).
    pub fn cursor_from_store(&mut self, store: &mut TaskStore) {
        if self.cursor.is_some() {
            return;
        }
        if let Ok(db) = store.connection()
            && let Ok(row) = db.query_row("SELECT seq FROM pump_cursor WHERE id=1", [], |r| {
                r.get::<_, f64>(0)
            })
        {
            self.cursor = Some(row);
        }
    }

    pub fn write(&self, ctx: &Ctx) -> io::Result<()> {
        fsutil::write_json_atomic(&Self::path(ctx, "task-data-seen.json"), &self.data)?;
        fsutil::write_json_atomic(&Self::path(ctx, "task-states.json"), &self.states)?;
        fsutil::write_json_atomic(&Self::path(ctx, "task-events-at.json"), &self.times)?;
        if let Some(cursor) = self.cursor {
            fsutil::write_json_atomic(&ctx.pacer_home.join("state/pump-cursor.json"), &cursor)?;
        }
        Ok(())
    }

    /// True when the ledger is empty (first tick / full reconcile).
    pub fn is_empty(&self) -> bool {
        self.data.is_empty() && self.states.is_empty()
    }
}

pub fn all_tasks(ctx: &Ctx) -> Result<Vec<Value>, pacer_store::StoreError> {
    let mut store = TaskStore::open(&ctx.pacer_home)?;
    store.list(&TaskFilter {
        all: true,
        ..Default::default()
    })
}

/// The TS `agent-sessions-revision` seen file is a plain string at this path.
pub fn agent_seen(ctx: &Ctx) -> Option<String> {
    fsutil::read_json::<String>(&self_path(ctx))
}

fn self_path(ctx: &Ctx) -> PathBuf {
    ctx.pacer_home.join("link/agent-sessions-seen.json")
}

pub fn write_agent_seen(ctx: &Ctx, revision: &str) -> io::Result<()> {
    fsutil::write_json_atomic(&self_path(ctx), &revision)
}

pub fn exists(path: &PathBuf) -> bool {
    fs::metadata(path).is_ok()
}

pub fn object_of(value: Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap_or_default()
}
