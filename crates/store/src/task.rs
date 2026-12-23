mod cost_projection;
use crate::transition::Transition;
use pacer_foundation::{
    Ctx,
    lock::{LockError, LockOptions, with_lock},
};
use rusqlite::{
    Connection, OptionalExtension, TransactionBehavior, params, params_from_iter,
    types::Value as SqlValue,
};
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Sql(#[from] rusqlite::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Lock(#[from] LockError),
    #[error("task read requires the TypeScript compatibility path")]
    CompatibilityRequired,
    #[error("{0}")]
    Admission(String),
    #[error("invalid task record")]
    InvalidRecord,
    #[error("unknown task {0}")]
    UnknownTask(String),
    #[error("task was unchanged")]
    Unchanged,
    #[error("task revision conflict")]
    Conflict,
    #[error("task id collision")]
    Collision,
    /// The write's state pair is not an enabled row of the transition table.
    #[error("task state changed")]
    StateChanged {
        transition: Option<&'static str>,
        from: String,
        to: String,
    },
    /// `tasks.db` does not record the one-time import but the import marker
    /// says it ran: the database was lost, moved aside or replaced.
    #[error(
        "state/tasks.db does not record the one-time task import, but state/json-import.json says it ran: \
the database was lost, moved aside or replaced. The task JSON is frozen at the cutover, so pacer \
will not rebuild from it on its own. Stop pacer, then either restore state/tasks.db from a backup \
taken after the cutover (one this version of pacer has opened), or run `pacer store recover` to \
rebuild it from the frozen JSON (tasks created after the cutover are lost, and queued or running \
tasks come back stopped), then start pacer again"
    )]
    ImportRecoveryRequired,
    /// `state/tasks.db` was replaced under a running store owner.
    #[error("state/tasks.db was replaced while pacer was running; restart pacer")]
    DatabaseReplaced,
    #[error("process-wide task import tracking lock was poisoned")]
    ImportTrackingPoisoned,
}
type Result<T> = std::result::Result<T, StoreError>;
fn no_after(_: &Connection, _: &Value) -> Result<()> {
    Ok(())
}
const TERMINAL: &[&str] = &[
    "done",
    "partial",
    "failed",
    "limit",
    "stopped",
    "needs_input",
];

/// A stored needs_input still needs the user only while its question is unanswered
/// (answer null), it was not superseded by a retry, and it is not dismissed.
/// Matches `awaits_answer` and the TypeScript `awaitsAnswer`. The leading
/// `state = 'needs_input'` lets callers keep this indexed via `tasks_state`.
pub(super) const AWAITS_ANSWER_SQL: &str = "state='needs_input' \
AND json_type(record, '$.question.answer') IS NULL \
AND json_extract(record, '$.retriedBy') IS NULL \
AND NOT COALESCE(json_extract(record, '$.dismissed'),0)";

pub fn is_task_id(id: &str) -> bool {
    let b = id.as_bytes();
    b.len() == 22
        && b.starts_with(b"t-")
        && b[10] == b'-'
        && b[17] == b'-'
        && b[2..10].iter().all(u8::is_ascii_digit)
        && b[11..17].iter().all(u8::is_ascii_digit)
        && b[18..22]
            .iter()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(c))
}
fn number(value: Option<&Value>) -> Option<f64> {
    value?.as_f64().filter(|v| v.is_finite())
}
/// A double as JavaScript `JSON.stringify` writes it: a whole value below
/// 1e21 in magnitude is an integer (`600`, not `600.0`; `-0` is `0`; above
/// 2^53 the double's shortest digits padded with zeros, as JavaScript prints
/// them). Fractions and larger magnitudes stay doubles.
pub(crate) fn js_number(n: f64) -> Value {
    if n.is_finite() && n.fract() == 0.0 && n.abs() < 1e21 {
        if n == 0.0 {
            return json!(0);
        }
        // Rust's `Display` for f64 prints the shortest round-trip digits
        // without an exponent, as JavaScript does below 1e21.
        let digits = n.to_string();
        if let Ok(i) = digits.parse::<i64>() {
            return json!(i);
        }
        if let Ok(u) = digits.parse::<u64>() {
            return json!(u);
        }
    }
    json!(n)
}

/// Normalises an imported copy's numbers as `JSON.stringify(JSON.parse(..))`
/// would: every number becomes a double, then is written back as JavaScript
/// prints it.
fn import_numbers(value: &mut Value) {
    match value {
        Value::Number(n) => {
            if let Some(n) = n.as_f64() {
                *value = js_number(n);
            }
        }
        Value::Array(values) => values.iter_mut().for_each(import_numbers),
        Value::Object(values) => values.values_mut().for_each(import_numbers),
        _ => (),
    }
}
pub(crate) fn revision(task: &Value) -> Option<i64> {
    let value = task.get("rev")?.as_f64()?;
    if value.is_finite() && value.fract() == 0.0 && (1.0..=9_007_199_254_740_991.0).contains(&value)
    {
        Some(value as i64)
    } else {
        None
    }
}
fn field<'a>(task: &'a Value, key: &str) -> Option<&'a str> {
    task.get(key)?.as_str()
}
pub(crate) fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null | Value::Bool(false)) => false,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|n| n != 0.0),
        Some(Value::String(value)) => !value.is_empty(),
        Some(Value::Bool(true) | Value::Array(_) | Value::Object(_)) => true,
    }
}
/// A stored needs_input task still needs the user only while its question is
/// unanswered (no answer yet), it was not superseded by a retry, and it is not
/// dismissed. This is the attention rule's predicate, factored so every
/// selection (active set, snapshot window, live events) shares it; it mirrors the
/// TypeScript `awaitsAnswer` and the SQL `AWAITS_ANSWER_SQL`.
pub fn awaits_answer(task: &Value) -> bool {
    task["state"] == "needs_input"
        && task["question"].is_object()
        && task["question"].get("answer").is_none()
        && !truthy(task.get("retriedBy"))
        && !truthy(task.get("dismissed"))
}
fn valid(task: &Value, id: &str) -> bool {
    field(task, "id") == Some(id)
        && is_task_id(id)
        && number(task.get("createdAt")).is_some()
        && task
            .get("attempts")
            .and_then(Value::as_array)
            .is_some_and(|a| {
                a.iter().all(|v| {
                    number(v.get("startedAt")).is_some() && number(v.get("endedAt")).is_some()
                })
            })
        && field(task, "state")
            .is_some_and(|s| s == "queued" || s == "running" || TERMINAL.contains(&s))
        && task
            .pointer("/brief/repo")
            .and_then(Value::as_str)
            .is_some()
        && revision(task).is_some()
}
fn max_number(values: impl Iterator<Item = Option<f64>>) -> f64 {
    values.flatten().fold(f64::NEG_INFINITY, f64::max)
}
pub fn settled_at(task: &Value) -> f64 {
    let attempts = task
        .get("attempts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|a| number(a.get("endedAt")));
    let latest = max_number(
        [
            number(task.get("settledAt")),
            number(task.pointer("/review/at")),
        ]
        .into_iter()
        .chain(attempts),
    );
    if latest.is_finite() {
        latest.max(number(task.get("createdAt")).unwrap_or(0.0))
    } else {
        f64::INFINITY
    }
}
fn activity_at(task: &Value) -> f64 {
    let attempts = task
        .get("attempts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .flat_map(|a| [number(a.get("startedAt")), number(a.get("endedAt"))]);
    max_number(
        [
            number(task.get("createdAt")),
            number(task.get("attemptStartedAt")),
            number(task.pointer("/review/at")),
            number(task.pointer("/reviewRequest/at")),
        ]
        .into_iter()
        .chain(attempts),
    )
}
fn row_values(task: &Value, now: f64) -> Result<[SqlValue; 9]> {
    let id = field(task, "id").ok_or(StoreError::InvalidRecord)?;
    let state = field(task, "state").ok_or(StoreError::InvalidRecord)?;
    let settled = if TERMINAL.contains(&state) && settled_at(task).is_finite() {
        SqlValue::Real(settled_at(task))
    } else {
        SqlValue::Null
    };
    Ok([
        SqlValue::Text(id.into()),
        SqlValue::Integer(revision(task).ok_or(StoreError::InvalidRecord)?),
        SqlValue::Text(state.into()),
        SqlValue::Real(number(task.get("createdAt")).ok_or(StoreError::InvalidRecord)?),
        SqlValue::Real(now.max(activity_at(task))),
        settled,
        field(task.get("brief").ok_or(StoreError::InvalidRecord)?, "repo")
            .map_or(SqlValue::Null, |r| SqlValue::Text(r.into())),
        SqlValue::Text(serde_json::to_string(task)?),
        SqlValue::Integer(i64::from(truthy(task.get("archived")))),
    ])
}
pub(crate) fn parse_record(text: &str) -> Result<Value> {
    let mut value: Value = serde_json::from_str(text)?;
    if value.get("rev").is_none_or(Value::is_null) {
        value["rev"] = json!(1);
    }
    Ok(value)
}

/// A time as the store's mtime in milliseconds, matching stat().mtimeMs.
fn system_time_ms(time: SystemTime) -> f64 {
    let (duration, sign) = match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => (duration, 1.0),
        Err(error) => (error.duration(), -1.0),
    };
    sign * (duration.as_secs() as f64 * 1000.0 + f64::from(duration.subsec_nanos()) / 1_000_000.0)
}
#[cfg(unix)]
pub(crate) fn private_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
}
#[cfg(not(unix))]
pub(crate) fn private_dir(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)
}
/// Opens (creating) a store file for writing with mode 0600. Never follows a
/// symlink (`O_NOFOLLOW`) and refuses anything but a regular file, judged on
/// the descriptor so a swap after the open cannot change the answer.
fn private_file(path: &Path) -> io::Result<File> {
    let mut o = OpenOptions::new();
    o.write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let f = o.open(path).map_err(|error| {
        if error.raw_os_error() == Some(libc::ELOOP) {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "{} is a symbolic link; pacer will not follow it",
                    path.display()
                ),
            )
        } else {
            error
        }
    })?;
    if !f.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a regular file", path.display()),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        f.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    Ok(f)
}
pub(crate) fn archive_month(seconds: f64) -> Result<String> {
    // UTC calendar month, matching Date.toISOString().slice(0, 7).
    let days = (seconds / 86_400.0).floor() as i64;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + i64::from(m <= 2);
    if !(0..=9999).contains(&year) {
        return Err(StoreError::InvalidRecord);
    }
    Ok(format!("{year:04}-{m:02}"))
}

#[path = "task_selection.rs"]
mod selection;

#[path = "json_import.rs"]
pub(crate) mod json_import;
pub use json_import::{
    ImportReport, MARKER as JSON_IMPORT_MARKER, RECOVERY_PREFIX as JSON_RECOVERY_PREFIX,
    recover as recover_from_json,
};

/// `PRAGMA user_version` of a store this binary has opened (design §3.3).
pub const SCHEMA_VERSION: i64 = 1;

/// Runs `write` with `synchronous=FULL` (create and transitions) or `NORMAL`,
/// switched between transactions, and restores `NORMAL` afterwards.
fn with_sync<T>(
    db: &mut Connection,
    full: bool,
    write: impl FnOnce(&mut Connection) -> Result<T>,
) -> Result<T> {
    if full {
        db.pragma_update(None, "synchronous", "FULL")?;
    }
    let result = write(db);
    if full && let Err(error) = db.pragma_update(None, "synchronous", "NORMAL") {
        // The write's own outcome stands: a committed write must not be
        // reported as failed. The connection merely stays at FULL.
        eprintln!("pacer: task store: cannot restore synchronous=NORMAL: {error}");
    }
    result
}

/// Same object list as TypeScript `schemaReady` in `src/tasks/store.ts`.
/// Retries `run` while SQLite reports SQLITE_BUSY, for up to `limit`.
fn retry_busy<T>(
    limit: Duration,
    mut run: impl FnMut() -> rusqlite::Result<T>,
) -> rusqlite::Result<T> {
    let deadline = std::time::Instant::now() + limit;
    loop {
        match run() {
            Err(rusqlite::Error::SqliteFailure(error, _))
                if error.code == rusqlite::ErrorCode::DatabaseBusy
                    && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(25));
            }
            result => return result,
        }
    }
}

fn schema_ready(db: &Connection) -> Result<bool> {
    let fields: Vec<String> = db
        .prepare("PRAGMA table_info(tasks)")?
        .query_map([], |r| r.get(1))?
        .collect::<rusqlite::Result<_>>()?;
    if !["json_mtime", "archived"]
        .iter()
        .all(|name| fields.iter().any(|f| f == name))
    {
        return Ok(false);
    }
    let objects: Vec<String> = db
        .prepare("SELECT name FROM sqlite_master WHERE type IN ('index', 'table', 'trigger')")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok([
        "tasks_state",
        "tasks_updated_at",
        "tasks_created_at",
        "tasks_retention",
        "task_first_settle",
        "task_changes",
        "task_changes_insert",
        "task_changes_update",
    ]
    .iter()
    .all(|name| objects.iter().any(|o| o == name)))
}

pub struct TaskStore {
    pub(crate) home: PathBuf,
    db: Connection,
    generation: u64,
    inode: u64,
}
#[derive(Default)]
pub struct TaskFilter<'a> {
    pub states: Option<&'a [&'a str]>,
    /// Also select stored needs_input tasks the user still must answer (never aged
    /// out), via `AWAITS_ANSWER_SQL`. Keeps `tasks_state` as the driver index.
    pub awaiting_answer: bool,
    pub updated_since: Option<f64>,
    pub created_since: Option<f64>,
    /// Repository identity; legacy records may match a resolved brief path.
    pub repo: Option<&'a str>,
    pub repo_paths: Option<&'a [&'a str]>,
    pub executor: Option<&'a str>,
    pub visible_states: Option<&'a [&'a str]>,
    pub settled_before: Option<f64>,
    pub all: bool,
    pub before: Option<&'a str>,
    pub limit: Option<usize>,
    /// Free-text search: every space-separated word must appear, case-insensitively,
    /// in the task id (including its short suffix), title or goal. Folding is
    /// ASCII-only in SQL (SQLite's lower()) and per-character Unicode lowercase on
    /// decoded records; a word shaped like a task-id prefix (for example the full id
    /// or a date prefix `t-2026`) is matched by the id prefix range instead, and is
    /// not searched in titles or goals.
    pub query: Option<&'a str>,
}
impl TaskStore {
    /// Opens the store and runs the one-time JSON import if the database does
    /// not record it yet. Refuses ([`StoreError::ImportRecoveryRequired`]) a
    /// database without the import while the import marker exists.
    pub fn open(home: impl AsRef<Path>) -> Result<Self> {
        Self::open_with(home.as_ref(), true)
    }
    fn open_with(home: &Path, import: bool) -> Result<Self> {
        let home = home.to_path_buf();
        private_dir(&home.join("state"))?;
        let path = home.join("state/tasks.db");
        let checked = private_file(&path)?;
        let mut db = crate::db_open::open_read_write(&path, true)?;
        // The checked descriptor and the opened path must be the same file: a swap in between
        // (to a link or to another file) is refused.
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if checked.metadata()?.ino() != file_inode(&path)? {
                return Err(io::Error::other(format!(
                    "{} was replaced while it was being opened",
                    path.display()
                ))
                .into());
            }
        }
        drop(checked);
        db.busy_timeout(Duration::from_millis(5000))?;
        // SQLite can answer a journal-mode change with SQLITE_BUSY without consulting the
        // busy handler (WAL recovery or another process's checkpoint on close).
        retry_busy(Duration::from_millis(5000), || {
            db.pragma_update(None, "journal_mode", "WAL")
        })?;
        db.pragma_update(None, "synchronous", "NORMAL")?;
        // Skip the IMMEDIATE schema transaction once the schema is ready, so a
        // request-path open never waits behind another writer's reservation
        // just to re-run idempotent DDL.
        let fresh_schema = !schema_ready(&db)?;
        if fresh_schema {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute_batch("CREATE TABLE IF NOT EXISTS tasks (id TEXT PRIMARY KEY, rev INTEGER, state TEXT, created_at REAL, updated_at REAL, settled_at REAL NULL, repo TEXT NULL, record TEXT NOT NULL, json_mtime REAL, archived INTEGER NOT NULL DEFAULT 0); CREATE INDEX IF NOT EXISTS tasks_state ON tasks(state); CREATE INDEX IF NOT EXISTS tasks_updated_at ON tasks(updated_at); CREATE INDEX IF NOT EXISTS tasks_created_at ON tasks(created_at);")?;
            let fields: Vec<String> = tx
                .prepare("PRAGMA table_info(tasks)")?
                .query_map([], |r| r.get(1))?
                .collect::<rusqlite::Result<_>>()?;
            if !fields.iter().any(|v| v == "json_mtime") {
                tx.execute_batch("ALTER TABLE tasks ADD COLUMN json_mtime REAL")?;
            }
            if !fields.iter().any(|v| v == "archived") {
                tx.execute_batch(
                    "ALTER TABLE tasks ADD COLUMN archived INTEGER NOT NULL DEFAULT 0",
                )?;
            }
            tx.execute_batch("CREATE INDEX IF NOT EXISTS tasks_retention ON tasks(archived, settled_at); CREATE TABLE IF NOT EXISTS task_first_settle(task_id TEXT PRIMARY KEY, at REAL NOT NULL);")?;
            // Shared change log, filled by triggers so every writer (any
            // runtime, any binary version) is recorded once. Same DDL as
            // TypeScript `connection()` in `src/tasks/store.ts`.
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS task_changes(seq INTEGER PRIMARY KEY AUTOINCREMENT, task_id TEXT NOT NULL, rev INTEGER NOT NULL, state TEXT NOT NULL, at REAL NOT NULL);
                 CREATE INDEX IF NOT EXISTS task_changes_at ON task_changes(at);
                 CREATE TRIGGER IF NOT EXISTS task_changes_insert AFTER INSERT ON tasks BEGIN
                   INSERT INTO task_changes(task_id,rev,state,at) VALUES(NEW.id,COALESCE(NEW.rev,0),COALESCE(NEW.state,''),COALESCE(NEW.updated_at,NEW.created_at,0)); END;
                 CREATE TRIGGER IF NOT EXISTS task_changes_update AFTER UPDATE ON tasks
                   WHEN NEW.rev IS NOT OLD.rev OR NEW.state IS NOT OLD.state OR NEW.archived IS NOT OLD.archived BEGIN
                   INSERT INTO task_changes(task_id,rev,state,at) VALUES(NEW.id,COALESCE(NEW.rev,0),COALESCE(NEW.state,''),COALESCE(NEW.updated_at,NEW.created_at,0)); END;",
            )?;
            tx.commit()?;
        }
        selection::ensure_index(&db)?;
        // Forward migration (design §7): the one-time JSON import, then
        // `user_version=1`. Neither runs again on this database.
        if import {
            json_import::ensure(&mut db, &home)?;
        }
        let inode = file_inode(&path)?;
        Ok(Self {
            home,
            db,
            generation: 1,
            inode,
        })
    }
    /// The inode of `state/tasks.db` this store opened.
    pub(crate) fn inode(&self) -> u64 {
        self.inode
    }
    pub(crate) fn refresh(&mut self) -> Result<()> {
        let current = match file_inode(&self.home.join("state/tasks.db")) {
            Ok(inode) => Some(inode),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        if current != Some(self.inode) {
            // Reopening runs `ensure`, which refuses a replacement database
            // that does not record the import instead of importing again.
            let generation = self.generation + 1;
            *self = Self::open(&self.home)?;
            self.generation = generation;
        }
        Ok(())
    }
    /// Run the JSON import pass again over an open store, ignoring the
    /// marker, and return the number of rows the revision guard accepted.
    /// Read-only on JSON; for tests, never a request path. The operator
    /// recovery of a lost database is [`json_import::recover`].
    pub fn reconcile_json(&mut self) -> Result<usize> {
        self.refresh()?;
        Ok(json_import::run(&mut self.db, &self.home)?.imported)
    }
    pub fn version(&mut self) -> Result<String> {
        self.refresh()?;
        let external: i64 = self.db.query_row("PRAGMA data_version", [], |r| r.get(0))?;
        let local: i64 = self
            .db
            .query_row("SELECT total_changes()", [], |r| r.get(0))?;
        Ok(format!("{}:{external}:{local}", self.generation))
    }
    pub fn connection(&mut self) -> Result<&Connection> {
        self.refresh()?;
        Ok(&self.db)
    }
    pub fn read(&mut self, id: &str) -> Result<Option<Value>> {
        if !is_task_id(id) {
            return Ok(None);
        }
        self.refresh()?;
        self.db
            .query_row("SELECT record FROM tasks WHERE id=?", [id], |r| {
                r.get::<_, String>(0)
            })
            .optional()?
            .map(|s| parse_record(&s))
            .transpose()
    }
    pub fn list(&mut self, filter: &TaskFilter<'_>) -> Result<Vec<Value>> {
        if filter.states == Some(&[][..])
            || filter.visible_states == Some(&[][..])
            || filter.limit == Some(0)
        {
            return Ok(Vec::new());
        }
        self.refresh()?;
        // Words SQLite cannot fold are matched on the decoded records; walk
        // newest-first with an id cursor until `limit` records match.
        let unicode = selection::unicode_words(filter);
        if unicode.is_empty() {
            let (sql, bind) = selection::query(filter);
            let mut stmt = self.db.prepare(&sql)?;
            let records = stmt
                .query_map(params_from_iter(bind), |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            records.into_iter().map(|s| parse_record(&s)).collect()
        } else {
            let mut out = Vec::new();
            let mut cursor = filter.before.map(str::to_owned);
            let batch = filter.limit.map_or(500, |n| n.min(500));
            'pages: loop {
                if filter.limit.is_some_and(|n| out.len() >= n) {
                    break;
                }
                let (sql, bind) = selection::page_query(filter, cursor.as_deref(), batch);
                let page = {
                    let mut stmt = self.db.prepare(&sql)?;
                    stmt.query_map(params_from_iter(bind), |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, Option<String>>(1).ok().flatten(),
                            r.get::<_, Option<String>>(2).ok().flatten(),
                        ))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?
                };
                if page.is_empty() {
                    break;
                }
                let exhausted = page.len() < batch;
                for (id, title, goal) in page {
                    cursor = Some(id.clone());
                    if filter.limit.is_some_and(|n| out.len() >= n) {
                        break 'pages;
                    }
                    let id_folded = selection::fold(&id);
                    let title_folded = selection::fold(title.as_deref().unwrap_or(""));
                    let goal_folded = selection::fold(goal.as_deref().unwrap_or(""));
                    if !unicode.iter().all(|w| {
                        id_folded.contains(w) || title_folded.contains(w) || goal_folded.contains(w)
                    }) {
                        continue;
                    }
                    // Fetch the full record only for rows that pass the Unicode fold.
                    if let Ok(Some(record)) = self.read(&id) {
                        out.push(record);
                    }
                }
                if exhausted {
                    break;
                }
            }
            Ok(out)
        }
    }
    /// Resolve legacy identities per distinct checkout, without decoding task history.
    pub fn legacy_repo_paths(&mut self) -> Result<Vec<String>> {
        self.refresh()?;
        let mut stmt = self.db.prepare("SELECT DISTINCT repo FROM tasks WHERE repo IS NOT NULL AND (json_type(record, '$.repo') IS NULL OR json_type(record, '$.repo')='null')")?;
        Ok(stmt
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }
    pub fn list_live(&mut self) -> Result<Vec<Value>> {
        self.refresh()?;
        let mut stmt = self.db.prepare("SELECT record FROM tasks WHERE json_extract(record, '$.live') IS NOT NULL ORDER BY id DESC")?;
        let records = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        records.into_iter().map(|s| parse_record(&s)).collect()
    }
    pub fn list_active_and_recent(&mut self, updated_since: f64) -> Result<Vec<Value>> {
        self.refresh()?;
        // A stored `needs_input` never ages out while it still awaits an answer; one
        // that was answered, retried or dismissed is not retained by its state.
        let mut stmt = self.db.prepare("SELECT record FROM tasks WHERE archived=0 AND (updated_at>=? OR state IN ('queued','running') OR (state='needs_input' AND json_type(record, '$.question.answer') IS NULL AND json_extract(record, '$.retriedBy') IS NULL AND NOT COALESCE(json_extract(record, '$.dismissed'),0))) ORDER BY id DESC")?;
        let records = stmt
            .query_map([updated_since], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        records.into_iter().map(|s| parse_record(&s)).collect()
    }
    /// Store a record as given, without the transition table: the seed path
    /// for fixtures and probes only. Production code creates with
    /// [`Self::create`] / [`Self::create_with`] and changes state through the
    /// checked update paths; hidden from the docs so later slices do not
    /// reach for it.
    #[doc(hidden)]
    pub fn insert(&mut self, task: &Value, now: f64) -> Result<()> {
        self.insert_with(task, now, |_| Ok(()))
    }
    /// The `create` transition (∅ → queued), committed with `synchronous=FULL`.
    pub fn create(&mut self, task: &Value, now: f64) -> Result<()> {
        self.create_with(task, now, |_| Ok(()))
    }
    /// The named `create` row with admission rows in the same transaction:
    /// the production create path. `insert`/`insert_with` stay unchecked seeds.
    pub fn create_with(
        &mut self,
        task: &Value,
        now: f64,
        admit: impl FnOnce(&Connection) -> Result<()>,
    ) -> Result<()> {
        let state = field(task, "state").ok_or(StoreError::InvalidRecord)?;
        Transition::Create.check(None, state)?;
        self.insert_with(task, now, admit)
    }
    /// Admit related domain rows under the task insert's IMMEDIATE transaction.
    /// A rejected admission rolls the insert back. No JSON copy is written (A5).
    /// Seed path only, like [`Self::insert`].
    #[doc(hidden)]
    pub fn insert_with(
        &mut self,
        task: &Value,
        now: f64,
        admit: impl FnOnce(&Connection) -> Result<()>,
    ) -> Result<()> {
        let id = field(task, "id").ok_or(StoreError::InvalidRecord)?;
        if !valid(task, id) {
            return Err(StoreError::InvalidRecord);
        }
        self.refresh()?;
        with_sync(&mut self.db, true, |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let values = row_values(task, now)?;
            if tx.execute("INSERT OR IGNORE INTO tasks(id,rev,state,created_at,updated_at,settled_at,repo,record,archived) VALUES(?,?,?,?,?,?,?,?,?)", params_from_iter(values))? == 0 { return Err(StoreError::Collision); }
            admit(&tx)?;
            tx.commit()?;
            Ok(())
        })
    }
    /// A named state transition: `mutate` must leave the record in a state the
    /// row allows from the current one. Durable rows commit with `synchronous=FULL`.
    pub fn transition(
        &mut self,
        id: &str,
        expected_rev: i64,
        now: f64,
        transition: Transition,
        mutate: impl FnOnce(&mut Value),
    ) -> Result<Value> {
        let ctx = Ctx::with(
            self.home.clone(),
            self.home.clone(),
            Default::default(),
            now,
        );
        with_lock(&ctx, &format!("task-{id}"), LockOptions::default(), || {
            self.update_admitted_locked_inner(
                id,
                expected_rev,
                now,
                |_, task| {
                    mutate(task);
                    Ok(())
                },
                no_after,
                false,
                Some(transition),
            )
        })?
    }
    pub fn update(
        &mut self,
        id: &str,
        expected_rev: i64,
        now: f64,
        mutate: impl FnOnce(&mut Value),
    ) -> Result<Value> {
        if !is_task_id(id) {
            return Err(StoreError::InvalidRecord);
        }
        let ctx = Ctx::with(
            self.home.clone(),
            self.home.clone(),
            Default::default(),
            now,
        );
        with_lock(&ctx, &format!("task-{id}"), LockOptions::default(), || {
            self.update_locked(id, expected_rev, now, mutate)
        })?
    }
    /// Update current state under the shared task lock, without a caller CAS.
    /// Lifecycle metadata maintenance must not use revisions from a prior list.
    pub fn update_current(
        &mut self,
        id: &str,
        now: f64,
        mutate: impl FnOnce(&mut Value) -> Result<()>,
    ) -> Result<Value> {
        let ctx = Ctx::with(
            self.home.clone(),
            self.home.clone(),
            Default::default(),
            now,
        );
        with_lock(&ctx, &format!("task-{id}"), LockOptions::default(), || {
            let current = self
                .read(id)?
                .ok_or_else(|| StoreError::UnknownTask(id.into()))?;
            let rev = revision(&current).ok_or(StoreError::InvalidRecord)?;
            self.update_admitted_locked(id, rev, now, |_, task| mutate(task), no_after)
        })?
    }
    pub(crate) fn update_locked(
        &mut self,
        id: &str,
        expected_rev: i64,
        now: f64,
        mutate: impl FnOnce(&mut Value),
    ) -> Result<Value> {
        self.update_admitted_locked(
            id,
            expected_rev,
            now,
            |_, task| {
                mutate(task);
                Ok(())
            },
            no_after,
        )
    }
    /// Recheck domain admission and mutate while holding the same SQLite writer
    /// reservation. The caller holds any required cross-runtime operation lock.
    pub fn update_admitted(
        &mut self,
        id: &str,
        expected_rev: i64,
        now: f64,
        mutate: impl FnOnce(&Connection, &mut Value) -> Result<()>,
    ) -> Result<Value> {
        let ctx = Ctx::with(
            self.home.clone(),
            self.home.clone(),
            Default::default(),
            now,
        );
        with_lock(&ctx, &format!("task-{id}"), LockOptions::default(), || {
            self.update_admitted_locked(id, expected_rev, now, mutate, no_after)
        })?
    }
    /// `update_admitted` for the transition the caller names (`None`: inferred).
    pub fn update_admitted_as(
        &mut self,
        id: &str,
        expected_rev: i64,
        now: f64,
        named: Option<Transition>,
        mutate: impl FnOnce(&Connection, &mut Value) -> Result<()>,
    ) -> Result<Value> {
        let ctx = Ctx::with(
            self.home.clone(),
            self.home.clone(),
            Default::default(),
            now,
        );
        with_lock(&ctx, &format!("task-{id}"), LockOptions::default(), || {
            self.update_admitted_locked_inner(id, expected_rev, now, mutate, no_after, false, named)
        })?
    }
    /// `update_admitted`, then `after` sees the written record in the same
    /// transaction, after the `tasks` row triggers have run.
    pub fn update_admitted_then(
        &mut self,
        id: &str,
        expected_rev: i64,
        now: f64,
        mutate: impl FnOnce(&Connection, &mut Value) -> Result<()>,
        after: impl FnOnce(&Connection, &Value) -> Result<()>,
    ) -> Result<Value> {
        let ctx = Ctx::with(
            self.home.clone(),
            self.home.clone(),
            Default::default(),
            now,
        );
        with_lock(&ctx, &format!("task-{id}"), LockOptions::default(), || {
            self.update_admitted_locked_inner(id, expected_rev, now, mutate, after, false, None)
        })?
    }
    /// `update_admitted_then` for a write that names its transition; a pair the
    /// named row does not allow is refused.
    pub fn update_admitted_named_then(
        &mut self,
        id: &str,
        expected_rev: i64,
        now: f64,
        named: Transition,
        mutate: impl FnOnce(&Connection, &mut Value) -> Result<()>,
        after: impl FnOnce(&Connection, &Value) -> Result<()>,
    ) -> Result<Value> {
        let ctx = Ctx::with(
            self.home.clone(),
            self.home.clone(),
            Default::default(),
            now,
        );
        with_lock(&ctx, &format!("task-{id}"), LockOptions::default(), || {
            self.update_admitted_locked_inner(
                id,
                expected_rev,
                now,
                mutate,
                after,
                false,
                Some(named),
            )
        })?
    }
    /// `update_admitted_then`, but forces the write and revision bump even
    /// when the record reads back unchanged. For callers whose domain state
    /// lives outside the task record (the work dependency graph), so an
    /// `expect_rev` held by another caller must still see a conflict after
    /// it changes, matching TypeScript `touchTask`.
    pub fn touch_admitted_then(
        &mut self,
        id: &str,
        expected_rev: i64,
        now: f64,
        mutate: impl FnOnce(&Connection, &mut Value) -> Result<()>,
        after: impl FnOnce(&Connection, &Value) -> Result<()>,
    ) -> Result<Value> {
        let ctx = Ctx::with(
            self.home.clone(),
            self.home.clone(),
            Default::default(),
            now,
        );
        with_lock(&ctx, &format!("task-{id}"), LockOptions::default(), || {
            self.update_admitted_locked_inner(id, expected_rev, now, mutate, after, true, None)
        })?
    }
    fn update_admitted_locked(
        &mut self,
        id: &str,
        expected_rev: i64,
        now: f64,
        mutate: impl FnOnce(&Connection, &mut Value) -> Result<()>,
        after: impl FnOnce(&Connection, &Value) -> Result<()>,
    ) -> Result<Value> {
        self.update_admitted_locked_inner(id, expected_rev, now, mutate, after, false, None)
    }
    /// `force`: skip the no-op comparison and always write and bump `rev`.
    /// `named`: the transition the caller names; otherwise it is inferred from
    /// the state pair. Either way a pair no enabled row allows is refused.
    #[allow(clippy::too_many_arguments)]
    fn update_admitted_locked_inner(
        &mut self,
        id: &str,
        expected_rev: i64,
        now: f64,
        mutate: impl FnOnce(&Connection, &mut Value) -> Result<()>,
        after: impl FnOnce(&Connection, &Value) -> Result<()>,
        force: bool,
        named: Option<Transition>,
    ) -> Result<Value> {
        if !is_task_id(id) {
            return Err(StoreError::InvalidRecord);
        }
        self.refresh()?;
        // `synchronous` cannot change inside a transaction, and an unnamed
        // write's transition is only known after `mutate`: unnamed writes
        // commit FULL so no state change is ever committed NORMAL.
        let durable = named.is_none_or(Transition::durable);
        with_sync(&mut self.db, durable, |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let text: String = tx
                .query_row("SELECT record FROM tasks WHERE id=?", [id], |r| r.get(0))
                .optional()?
                .ok_or_else(|| StoreError::UnknownTask(id.into()))?;
            let mut task: Value = serde_json::from_str(&text)?;
            let rev = revision(&task).unwrap_or(1);
            if rev != expected_rev {
                return Err(StoreError::Conflict);
            }
            let before = task.clone();
            let prior = field(&task, "state").unwrap_or("").to_owned();
            mutate(&tx, &mut task)?;
            let state = field(&task, "state").ok_or(StoreError::InvalidRecord)?;
            match named {
                Some(transition) => {
                    transition.check(Some(&prior), state)?;
                    // The engine's own bookkeeping node is the only task `step_start` moves
                    // (S6.W2); any other queued task starts through the drain's reservation.
                    if transition == Transition::StepStart
                        && before.get("kind").and_then(Value::as_str) != Some("workflow-root")
                    {
                        return Err(StoreError::StateChanged {
                            transition: Some(transition.name()),
                            from: prior.clone(),
                            to: state.to_owned(),
                        });
                    }
                }
                None => {
                    Transition::infer(Some(&prior), state)?;
                }
            }
            // FIX18: `needs_input` waits for the user and is not settled, so it
            // never carries `settledAt`; every other terminal state does.
            let settles = |state: &str| TERMINAL.contains(&state) && state != "needs_input";
            let terminal = settles(state);
            if terminal && !settles(prior.as_str()) {
                task["settledAt"] = js_number(now);
            }
            if !terminal {
                task.as_object_mut()
                    .ok_or(StoreError::InvalidRecord)?
                    .remove("settledAt");
            }
            task["id"] = json!(id);
            // An update that changes nothing writes nothing: no revision bump
            // or row update (TypeScript `updateTask` parity). The transaction
            // still commits and `after` still runs, so writes the callbacks
            // made to other tables are kept, as in TypeScript.
            if !force && task == before {
                after(&tx, &task)?;
                tx.commit()?;
                return Ok(task);
            }
            task["rev"] = json!(rev + 1);
            if !valid(&task, id) {
                return Err(StoreError::InvalidRecord);
            }
            if let Some(at) = number(task.get("settledAt")) {
                tx.execute(
                    "INSERT OR IGNORE INTO task_first_settle(task_id,at) VALUES(?,?)",
                    params![id, at],
                )?;
            }
            let values = row_values(
                &task,
                if now.is_finite() {
                    now
                } else {
                    current_seconds()
                },
            )?;
            let changed = tx.execute("UPDATE tasks SET rev=?,state=?,created_at=?,updated_at=?,settled_at=?,repo=?,record=?,archived=? WHERE id=? AND rev=?",
                    params_from_iter(values.into_iter().skip(1).chain([SqlValue::Text(id.into()), SqlValue::Integer(rev)])))?;
            if changed != 1 {
                return Err(StoreError::Conflict);
            }
            after(&tx, &task)?;
            tx.commit()?;
            Ok(task)
        })
    }
    pub fn home_path(&self) -> &Path {
        &self.home
    }
    pub(crate) fn home(&self) -> &Path {
        &self.home
    }
}
fn current_seconds() -> f64 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}
#[cfg(unix)]
pub(crate) fn file_inode(path: &Path) -> io::Result<u64> {
    use std::os::unix::fs::MetadataExt;
    // The link itself, never its target: a database swapped for a link changes the answer.
    Ok(fs::symlink_metadata(path)?.ino())
}
#[cfg(not(unix))]
pub(crate) fn file_inode(path: &Path) -> io::Result<u64> {
    Ok(fs::metadata(path)?.len())
}
pub fn retention_eligible(task: &Value, days: i64, now: f64) -> bool {
    if days <= 0
        || truthy(task.get("archived"))
        || !field(task, "state").is_some_and(|s| TERMINAL.contains(&s))
        || !(truthy(task.get("review")) || truthy(task.get("dismissed")))
        || settled_at(task) >= now - days as f64 * 86_400.0
        || truthy(task.pointer("/run/remoteWorktree"))
    {
        return false;
    }
    [
        task.get("worktree"),
        task.pointer("/result/worktree"),
        if task.pointer("/run/mode").and_then(Value::as_str) == Some("new") {
            task.pointer("/run/workdir")
        } else {
            None
        },
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .all(|p| p.is_empty() || !Path::new(p).exists())
}

#[cfg(test)]
mod retry_busy_tests {
    use super::retry_busy;
    use std::time::Duration;

    fn failure(code: std::os::raw::c_int) -> rusqlite::Error {
        rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(code), None)
    }

    #[test]
    fn retries_busy_until_success() {
        let mut calls = 0;
        let result = retry_busy(Duration::from_secs(5), || {
            calls += 1;
            if calls < 3 {
                Err(failure(rusqlite::ffi::SQLITE_BUSY))
            } else {
                Ok("wal")
            }
        });
        assert!(matches!(result, Ok("wal")));
        assert_eq!(calls, 3);
    }

    #[test]
    fn returns_other_errors_at_once() {
        let mut calls = 0;
        let result: rusqlite::Result<()> = retry_busy(Duration::from_secs(5), || {
            calls += 1;
            Err(failure(rusqlite::ffi::SQLITE_IOERR))
        });
        assert!(result.is_err());
        assert_eq!(calls, 1);
    }

    #[test]
    fn gives_up_after_the_deadline() {
        let mut calls = 0;
        let result: rusqlite::Result<()> = retry_busy(Duration::ZERO, || {
            calls += 1;
            Err(failure(rusqlite::ffi::SQLITE_BUSY))
        });
        assert!(result.is_err());
        assert_eq!(calls, 1);
    }
}

#[cfg(test)]
mod sync_tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn level(db: &Connection) -> i64 {
        db.query_row("PRAGMA synchronous", [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn durable_writes_run_full_and_restore_normal() {
        let home = tempfile::tempdir().unwrap();
        let mut store = TaskStore::open(home.path()).unwrap();
        assert_eq!(level(&store.db), 1);
        with_sync(&mut store.db, true, |db| {
            assert_eq!(level(db), 2);
            Ok(())
        })
        .unwrap();
        assert_eq!(level(&store.db), 1);
        let failed: Result<()> = with_sync(&mut store.db, true, |_| Err(StoreError::Conflict));
        assert!(failed.is_err());
        assert_eq!(level(&store.db), 1);
        with_sync(&mut store.db, false, |db| {
            assert_eq!(level(db), 1);
            Ok(())
        })
        .unwrap();
    }
}
