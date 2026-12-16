//! The one-time import of TypeScript task JSON (design §3.3, A5).
//!
//! At the first open of a database whose `user_version` is 0, every
//! `tasks/<id>.json` and archived `archive/<YYYY-MM>/<id>/<id>.json` copy is
//! upserted into `tasks.db`: a higher `rev` wins and, at an equal `rev`, a newer
//! file mtime wins (the TypeScript import guard). Only after every batch has
//! committed is `user_version` set to 1 and `state/json-import.json` written, so
//! a crash mid-import leaves version 0 and the next open imports again; the
//! revision guard makes that idempotent. The version lives in the database
//! itself, so a second open of the same database never reads JSON again, and a
//! database without the import while `state/json-import.json` exists (lost,
//! moved aside or replaced) is refused with
//! [`StoreError::ImportRecoveryRequired`], never re-imported implicitly.
//!
//! Recovery is an explicit operator step: [`recover`], run by `pacer store recover` while pacer is
//! stopped and only once the import marker exists (it refuses while a service's store owner holds
//! `state/tasks.lock`). It imports the frozen copies, then forces every task
//! still queued or running, imported or already in the database, to `stopped`
//! (nothing is dispatched again), records itself in
//! `state/json-recovery-<ms>.json` and leaves the import marker as it is.
//!
//! Durability: `user_version` is set inside the last import transaction,
//! committed with `synchronous=FULL`, and the marker is written and fsynced
//! (file and directory) only after it. A marker that could not be written is
//! written again by the next open, so the refusal above keeps protecting the
//! home.
//!
//! JSON is only read: it is never written, renamed or deleted. Corrupt or
//! invalid copies are reported on stderr and in the marker, and left in place;
//! an I/O error fails the open and leaves the import to the next one.
//!
//! Rebuilding from JSON recovers only the state from before the cutover: tasks
//! created or changed by the Rust store afterwards exist only in `tasks.db`.
use super::*;

/// Records that the one-time import finished.
pub const MARKER: &str = "state/json-import.json";
const BATCH: usize = 64;

/// What one import pass did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportReport {
    /// Candidate JSON files found.
    pub files: usize,
    /// Rows the revision guard accepted.
    pub imported: usize,
    /// Copies left unread because they are corrupt or invalid, relative to the home.
    pub corrupt: Vec<String>,
    /// Task rows in the database after the pass (a resumed import counts
    /// earlier passes here, not in `imported`).
    pub rows: i64,
    /// Recovery only: queued or running tasks forced to `stopped`, both the
    /// imported copies and the rows already in the database.
    pub stopped: usize,
    /// Recovery only: ids of rows whose `state` column disagreed with their record and was
    /// repaired from it.
    pub repaired: Vec<String>,
}

/// The service's store owner holds a shared lock on this file for its
/// lifetime; the recovery takes it exclusively, so neither runs while the
/// other does. The kernel releases it when the process dies.
pub const OWNER_LOCK: &str = "state/tasks.lock";

fn lock_file(home: &Path) -> io::Result<File> {
    private_dir(&home.join("state"))?;
    private_file(&home.join(OWNER_LOCK))
}

/// The service owner's shared lease on the home's task store. Refuses while a
/// recovery holds it. A filesystem without `flock` support runs unleased.
pub(crate) fn owner_lease(home: &Path) -> Result<Option<File>> {
    let file = lock_file(home)?;
    match file.try_lock_shared() {
        Ok(()) => Ok(Some(file)),
        Err(fs::TryLockError::WouldBlock) => Err(StoreError::Admission(
            "a recovery of state/tasks.db is running on this home; start pacer again once it finishes"
                .into(),
        )),
        Err(fs::TryLockError::Error(error)) if error.kind() == io::ErrorKind::Unsupported => {
            eprintln!("pacer: task store: {OWNER_LOCK} cannot be locked here: {error}");
            Ok(None)
        }
        Err(fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

/// The recovery's exclusive lease: refuses while any service owns the home.
fn recovery_lease(home: &Path) -> Result<File> {
    let file = lock_file(home)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(fs::TryLockError::WouldBlock) => Err(StoreError::Admission(format!(
            "another pacer process holds {OWNER_LOCK} on this home; stop pacer, then run the recovery again"
        ))),
        Err(fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

/// The marker as written, or None when it is absent or unreadable. It records
/// the import; the database's `user_version` decides whether it ran.
#[cfg(test)]
pub fn marker(home: &Path) -> Option<Value> {
    let text = fs::read(home.join(MARKER)).ok()?;
    let value: Value = serde_json::from_slice(&text).ok()?;
    (value.get("version").and_then(Value::as_i64) == Some(1)).then_some(value)
}

/// Whether the database has finished the import (`user_version` at least 1).
pub(crate) fn done(db: &Connection) -> Result<bool> {
    let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    Ok(version >= 1)
}

/// Runs the import unless the database says it finished, then records it.
/// Returns the report of the pass, or None when there was nothing to do.
///
/// A database without the import while the marker says it ran was lost,
/// moved aside or replaced. The JSON is frozen at the cutover, so importing it
/// again would revert every later change and bring finished tasks back as
/// queued or running: the open is refused instead, naming the recovery
/// ([`recover`]).
pub(crate) fn ensure(db: &mut Connection, home: &Path) -> Result<Option<ImportReport>> {
    if done(db)? {
        restore_marker(db, home);
        return Ok(None);
    }
    if fs::symlink_metadata(home.join(MARKER)).is_ok() {
        return Err(StoreError::ImportRecoveryRequired);
    }
    // `user_version` commits in the last batch, fully synced, before the
    // marker exists: a power loss never leaves a marker without the version.
    let report = run_with(db, home, None, true)?;
    // The import is complete once `user_version` is set; the marker is only a
    // record of it, so failing to write it must not fail the open. The next
    // open writes it again (`restore_marker`).
    if let Err(error) = write_record(home, MARKER, &report, Record::Import) {
        eprintln!("pacer: task import: cannot record {MARKER}: {error}; the next open retries");
    }
    Ok(Some(report))
}

/// Writes the marker again when the database records the import but the
/// marker is missing (its write failed or was lost), so a later loss of the
/// database is still refused instead of re-imported.
fn restore_marker(db: &Connection, home: &Path) {
    match fs::symlink_metadata(home.join(MARKER)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        _ => return,
    }
    let report = ImportReport {
        rows: db
            .query_row("SELECT COUNT(*) FROM tasks", [], |r| r.get(0))
            .unwrap_or(0),
        ..Default::default()
    };
    if let Err(error) = write_record(home, MARKER, &report, Record::Restored) {
        eprintln!("pacer: task import: cannot record {MARKER}: {error}; the next open retries");
    }
}

/// Where an explicit recovery records itself; the import marker is never
/// overwritten.
pub const RECOVERY_PREFIX: &str = "state/json-recovery-";

/// The explicit operator recovery for a lost `tasks.db` (see [`ensure`]):
/// imports the frozen JSON copies into a database that does not record the
/// import, then forces every task still `queued` or `running` to `stopped`
/// (so nothing is dispatched again), annotated `recoveredFromJson`: the
/// imported copies and the rows the database already held at an equal or
/// higher revision alike. Writes its own `state/json-recovery-<ms>.json` and
/// leaves `state/json-import.json` as it is. Refuses a database that already
/// records the import, and refuses while a service owns the home.
pub fn recover(home: &Path, now: f64) -> Result<ImportReport> {
    // Only the state `ensure` refuses with `ImportRecoveryRequired` is recoverable: the import
    // marker exists and the database lacks the import. A home with no marker is a fresh one or a
    // TypeScript-owned one whose live tasks this must never stop. Checked before anything is
    // created.
    if fs::symlink_metadata(home.join(MARKER)).is_err() {
        return Err(StoreError::Admission(
            "nothing to recover: state/json-import.json does not exist, so this home never \
recorded the one-time task import (a fresh home, or one the TypeScript core owns)"
                .into(),
        ));
    }
    let _lease = recovery_lease(home)?;
    let mut store = TaskStore::open_with(home, false)?;
    let db = &mut store.db;
    if done(db)? {
        return Err(StoreError::Admission(
            "tasks.db already records the task import; there is nothing to recover".into(),
        ));
    }
    let report = run_with(db, home, Some(now), true)?;
    let name = format!("{RECOVERY_PREFIX}{}.json", (now * 1000.0) as i64);
    write_record(home, &name, &report, Record::Recovery(now))?;
    Ok(report)
}

/// One full pass over every candidate copy. Read-only on JSON; leaves
/// `user_version` as it is.
pub(crate) fn run(db: &mut Connection, home: &Path) -> Result<ImportReport> {
    run_with(db, home, None, false)
}

/// Forces a live record to `stopped` for a recovery at `at`; true when it was
/// live.
fn stop_recovered(task: &mut Value, at: f64) -> bool {
    let state = field(task, "state").unwrap_or_default().to_owned();
    if state == "queued" || state == "running" {
        task["state"] = json!("stopped");
        task["recoveredFromJson"] = json!({"at": js_number(at), "state": state});
        if task.get("settledAt").is_none_or(Value::is_null) {
            task["settledAt"] = js_number(at);
        }
        return true;
    }
    false
}

/// Recovery's last step, inside the final import transaction: every row still
/// `queued` or `running` (one the revision guard kept over its JSON copy, or
/// one with no copy at all) is stopped through the table's `stop` row, with
/// the same annotation and `settledAt` as the imported copies and its `rev`
/// bumped.
fn stop_live(tx: &Connection, at: f64, repaired: &mut Vec<String>) -> Result<usize> {
    repair_state_columns(tx, repaired)?;
    let live: Vec<(String, String)> = tx
        .prepare("SELECT id, record FROM tasks WHERE state IN ('queued','running')")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut stopped = 0;
    for (id, text) in &live {
        let mut task = parse_record(text)?;
        let rev = revision(&task).ok_or(StoreError::InvalidRecord)?;
        let prior = field(&task, "state").unwrap_or_default().to_owned();
        Transition::Stop
            .check(Some(&prior), "stopped")
            .map_err(|error| StoreError::Admission(format!("task {id}: {error}")))?;
        stop_recovered(&mut task, at);
        task["rev"] = json!(rev + 1);
        if !valid(&task, id) {
            return Err(StoreError::InvalidRecord);
        }
        if let Some(settled) = number(task.get("settledAt")) {
            tx.execute(
                "INSERT OR IGNORE INTO task_first_settle(task_id,at) VALUES(?,?)",
                params![id, settled],
            )?;
        }
        let values = row_values(&task, at)?;
        let changed = tx.execute(
            "UPDATE tasks SET rev=?,state=?,created_at=?,updated_at=?,settled_at=?,repo=?,record=?,archived=? WHERE id=?",
            params_from_iter(values.into_iter().skip(1).chain([SqlValue::Text(id.clone())])),
        )?;
        if changed != 1 {
            return Err(StoreError::Conflict);
        }
        stopped += 1;
    }
    Ok(stopped)
}

/// The record is the truth; the `state` column only indexes it. A row whose column disagrees with
/// its record is repaired from the record (when the record's state is a known one) and its id is
/// reported through `repaired`.
fn repair_state_columns(tx: &Connection, repaired: &mut Vec<String>) -> Result<()> {
    let drifted: Vec<(String, Option<String>)> = tx
        .prepare(
            "SELECT id, CAST(json_extract(record, '$.state') AS TEXT) FROM tasks \
             WHERE state IS NOT json_extract(record, '$.state') OR state IS NULL",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (id, record) in drifted {
        // An unknown or non-string state is record corruption: refuse, never copy it.
        let known = record
            .as_deref()
            .filter(|s| *s == "queued" || *s == "running" || TERMINAL.contains(s));
        let Some(state) = known else {
            return Err(StoreError::Admission(format!(
                "task {id}: its record state is not a known state, so the state column cannot be repaired from it"
            )));
        };
        tx.execute("UPDATE tasks SET state=? WHERE id=?", params![state, id])?;
        repaired.push(id);
    }
    Ok(())
}

/// One pass. `finish` sets `user_version` inside the last transaction (an
/// empty one when there is no copy), after the recovery's `stop_live`.
fn run_with(
    db: &mut Connection,
    home: &Path,
    recovery: Option<f64>,
    finish: bool,
) -> Result<ImportReport> {
    let files = candidates(home)?;
    let mut report = ImportReport {
        files: files.len(),
        ..Default::default()
    };
    let mut seen = 0usize;
    let mut chunks: Vec<&[(String, PathBuf)]> = files.chunks(BATCH).collect();
    if chunks.is_empty() && finish {
        chunks.push(&[]);
    }
    let last = chunks.len().saturating_sub(1);
    for (index, chunk) in chunks.into_iter().enumerate() {
        let finishing = finish && index == last;
        let mut rows = Vec::with_capacity(chunk.len());
        for (id, path) in chunk {
            let parsed = candidate(id, path).map_err(|error| {
                let name = path.strip_prefix(home).unwrap_or(path).display();
                io::Error::new(
                    error.kind(),
                    format!(
                        "task import cannot read {name}: {error}; fix its permissions and restart"
                    ),
                )
            })?;
            match parsed {
                Ok(Some((mut task, mtime))) => {
                    let stopped = recovery.is_some_and(|at| stop_recovered(&mut task, at));
                    rows.push((task, mtime, stopped))
                }
                Ok(None) => (),
                Err(reason) => {
                    let name = path
                        .strip_prefix(home)
                        .unwrap_or(path)
                        .to_string_lossy()
                        .into_owned();
                    eprintln!("pacer: task import: skipping corrupt {name}: {reason}");
                    report.corrupt.push(name);
                }
            }
        }
        // Import commits are as durable as transitions: the marker that follows
        // must never outlive the rows it vouches for.
        db.pragma_update(None, "synchronous", "FULL")?;
        let committed = (|| -> Result<(usize, usize, Vec<String>)> {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let (mut accepted, mut stopped, mut repaired) = (0, 0, Vec::new());
            for (task, mtime, live) in &rows {
                seen += 1;
                crash_seam(seen);
                let values = row_values(task, activity_at(task))?;
                let written = tx.execute(
                    UPSERT,
                    params_from_iter(values.into_iter().chain([SqlValue::Real(*mtime)])),
                )?;
                accepted += written;
                if written == 1 && *live {
                    stopped += 1;
                }
                if let Some(at) = number(task.get("settledAt")) {
                    tx.execute(
                        "INSERT OR IGNORE INTO task_first_settle(task_id,at) VALUES(?,?)",
                        params![field(task, "id"), at],
                    )?;
                }
            }
            if finishing {
                if let Some(at) = recovery {
                    stopped += stop_live(&tx, at, &mut repaired)?;
                }
                tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            }
            tx.commit()?;
            Ok((accepted, stopped, repaired))
        })();
        db.pragma_update(None, "synchronous", "NORMAL")?;
        let (accepted, stopped, repaired) = committed?;
        report.repaired.extend(repaired);
        report.imported += accepted;
        report.stopped += stopped;
    }
    report.rows = db.query_row("SELECT COUNT(*) FROM tasks", [], |r| r.get(0))?;
    Ok(report)
}

const UPSERT: &str = "INSERT INTO tasks(id,rev,state,created_at,updated_at,settled_at,repo,record,archived,json_mtime) VALUES(?,?,?,?,?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET rev=excluded.rev,state=excluded.state,created_at=excluded.created_at,updated_at=excluded.updated_at,settled_at=excluded.settled_at,repo=excluded.repo,record=excluded.record,archived=excluded.archived,json_mtime=excluded.json_mtime WHERE excluded.rev>tasks.rev OR (excluded.rev=tasks.rev AND (tasks.json_mtime IS NULL OR excluded.json_mtime>tasks.json_mtime))";

/// Every candidate copy: `tasks/<id>.json`, then `archive/<month>/<id>/<id>.json`,
/// in a stable order so a resumed import walks the same batches.
fn candidates(home: &Path) -> io::Result<Vec<(String, PathBuf)>> {
    let mut out = Vec::new();
    for entry in read_dir_if_present(&home.join("tasks"))? {
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(id) = name.strip_suffix(".json").filter(|id| is_task_id(id)) {
            out.push((id.to_owned(), entry.path()));
        }
    }
    for month in read_dir_if_present(&home.join("archive"))? {
        if !month.file_type()?.is_dir() {
            continue;
        }
        for task in read_dir_if_present(&month.path())? {
            let id = task.file_name().to_string_lossy().into_owned();
            if !is_task_id(&id) || !task.file_type()?.is_dir() {
                continue;
            }
            let path = task.path().join(format!("{id}.json"));
            // Anything at the path is a candidate; `candidate` follows a
            // symlink and reports what is not a regular file.
            if fs::symlink_metadata(&path).is_ok() {
                out.push((id, path));
            }
        }
    }
    out.sort();
    Ok(out)
}

fn read_dir_if_present(dir: &Path) -> io::Result<Vec<fs::DirEntry>> {
    match fs::read_dir(dir) {
        Ok(entries) => entries.collect(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(io::Error::new(
            e.kind(),
            format!(
                "task import cannot list {}: {e}",
                dir.file_name().map_or_else(
                    || dir.display().to_string(),
                    |n| n.to_string_lossy().into_owned()
                )
            ),
        )),
    }
}

type Parsed = std::result::Result<Option<(Value, f64)>, String>;

/// A parsed, validated copy with its mtime; Ok(None) when it vanished; an inner
/// Err with the reason when it is corrupt or not a task record for its file
/// name. An I/O error (permission, EIO, too many files) fails the whole pass,
/// so `user_version` stays 0 and the next open retries instead of dropping the
/// task for good.
fn candidate(id: &str, path: &Path) -> io::Result<Parsed> {
    // Follows a symlink to a regular file, as TypeScript's statSync does; a
    // dangling one reads as a vanished copy... unless the link itself exists.
    let metadata = match fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(if fs::symlink_metadata(path).is_ok() {
                Err("dangling symlink".into())
            } else {
                Ok(None)
            });
        }
        Err(e) => return Err(e),
    };
    if !metadata.is_file() {
        return Ok(Err("not a regular file".into()));
    }
    let mtime = system_time_ms(metadata.modified()?);
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Ok(None)),
        Err(e) => return Err(e),
    };
    Ok(parse(id, &bytes, mtime))
}

fn parse(id: &str, bytes: &[u8], mtime: f64) -> Parsed {
    // TypeScript reads the copy as UTF-8 with replacement characters.
    let text = String::from_utf8_lossy(bytes);
    let mut task: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    if !task.is_object() {
        return Err("not an object".into());
    }
    if task.get("rev").is_none_or(Value::is_null) {
        task["rev"] = json!(1);
    }
    if !valid(&task, id) {
        return Err("invalid task record".into());
    }
    import_numbers(&mut task);
    // JSON.parse represents integral decimal and exponent forms as integers.
    task["rev"] = json!(revision(&task).ok_or("invalid task revision")?);
    Ok(Some((task, mtime)))
}

/// Which record [`write_record`] writes.
enum Record {
    /// The one-time import's marker.
    Import,
    /// The marker written again by a later open (`restore_marker`).
    Restored,
    /// A recovery's own record, at the given time.
    Recovery(f64),
}

/// Writes a record durably (file and directory fsynced).
fn write_record(home: &Path, name: &str, report: &ImportReport, kind: Record) -> Result<()> {
    private_dir(&home.join("state"))?;
    let mut marker = json!({
        "version": 1,
        "completedAt": current_seconds(),
        "files": report.files,
        "imported": report.imported,
        "rows": report.rows,
        "corrupt": report.corrupt,
    });
    match kind {
        Record::Import => (),
        Record::Restored => marker["restored"] = json!(true),
        Record::Recovery(at) => {
            marker["recoveredAt"] = js_number(at);
            marker["stoppedLive"] = json!(true);
            marker["stopped"] = json!(report.stopped);
            if !report.repaired.is_empty() {
                marker["repaired"] = json!(report.repaired);
            }
        }
    }
    crate::file::atomic_durable(&home.join(name), &crate::file::json_bytes(&marker)?)?;
    Ok(())
}

/// F3's crash seam: a build with the `test-seams` feature aborts the process
/// mid-import when `PACER_TEST_SEAM_IMPORT_ABORT_AFTER` names how many rows to
/// write first. Every other build compiles it out, debug builds included.
#[cfg(feature = "test-seams")]
fn crash_seam(seen: usize) {
    if std::env::var("PACER_TEST_SEAM_IMPORT_ABORT_AFTER")
        .ok()
        .and_then(|n| n.parse::<usize>().ok())
        .is_some_and(|n| seen > n)
    {
        std::process::abort();
    }
}
#[cfg(not(feature = "test-seams"))]
fn crash_seam(_: usize) {}

/// Whether this build carries the crash seam: true exactly when the
/// `test-seams` feature is on, so no other build can read the variable.
#[cfg(feature = "test-seams")]
pub(crate) const CRASH_SEAM: bool = true;
#[cfg(not(feature = "test-seams"))]
pub(crate) const CRASH_SEAM: bool = false;
// A build that still had the seam without the feature would fail to compile here.
const _: () = assert!(CRASH_SEAM == cfg!(feature = "test-seams"));

#[cfg(test)]
#[path = "json_import/tests.rs"]
mod tests;
