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
//! database moved aside is re-imported from whatever JSON copies exist.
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

/// Whether the home holds any task JSON copy an import would read.
pub fn has_candidates(home: &Path) -> io::Result<bool> {
    Ok(!candidates(home)?.is_empty())
}

/// Runs the import unless the database says it finished, then records it.
/// Returns the report of the pass, or None when there was nothing to do.
pub(crate) fn ensure(db: &mut Connection, home: &Path) -> Result<Option<ImportReport>> {
    if done(db)? {
        return Ok(None);
    }
    let report = run(db, home)?;
    db.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    // The import is complete once `user_version` is set; the marker is only a
    // record of it, so failing to write it must not fail the open.
    if let Err(error) = write_marker(home, &report) {
        eprintln!("pacer: task import: cannot record {MARKER}: {error}");
    }
    Ok(Some(report))
}

/// One full pass over every candidate copy. Read-only on JSON.
pub(crate) fn run(db: &mut Connection, home: &Path) -> Result<ImportReport> {
    let files = candidates(home)?;
    let mut report = ImportReport {
        files: files.len(),
        ..Default::default()
    };
    let mut seen = 0usize;
    for chunk in files.chunks(BATCH) {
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
                Ok(Some(row)) => rows.push(row),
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
        let committed = (|| -> Result<usize> {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut accepted = 0;
            for (task, mtime) in &rows {
                seen += 1;
                crash_seam(seen);
                let values = row_values(task, activity_at(task))?;
                accepted += tx.execute(
                    UPSERT,
                    params_from_iter(values.into_iter().chain([SqlValue::Real(*mtime)])),
                )?;
                if let Some(at) = number(task.get("settledAt")) {
                    tx.execute(
                        "INSERT OR IGNORE INTO task_first_settle(task_id,at) VALUES(?,?)",
                        params![field(task, "id"), at],
                    )?;
                }
            }
            tx.commit()?;
            Ok(accepted)
        })();
        db.pragma_update(None, "synchronous", "NORMAL")?;
        report.imported += committed?;
    }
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
            if fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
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
            format!("task import cannot list {}: {e}", dir.display()),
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
    let metadata = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Ok(None)),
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
    let mut task: Value = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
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

fn write_marker(home: &Path, report: &ImportReport) -> Result<()> {
    private_dir(&home.join("state"))?;
    let marker = json!({
        "version": 1,
        "completedAt": current_seconds(),
        "files": report.files,
        "imported": report.imported,
        "corrupt": report.corrupt,
    });
    crate::file::atomic(&home.join(MARKER), &crate::file::json_bytes(&marker)?)?;
    Ok(())
}

/// F3's crash seam: a debug build aborts the process mid-import when
/// `PACER_TEST_SEAM_IMPORT_ABORT_AFTER` names how many rows to write first.
/// Release builds compile it out.
#[cfg(debug_assertions)]
fn crash_seam(seen: usize) {
    if std::env::var("PACER_TEST_SEAM_IMPORT_ABORT_AFTER")
        .ok()
        .and_then(|n| n.parse::<usize>().ok())
        .is_some_and(|n| seen > n)
    {
        std::process::abort();
    }
}
#[cfg(not(debug_assertions))]
fn crash_seam(_: usize) {}

/// Whether this build carries the crash seam: true exactly when
/// `debug_assertions` is on, so no release build can read the variable.
#[cfg(debug_assertions)]
pub(crate) const CRASH_SEAM: bool = true;
#[cfg(not(debug_assertions))]
pub(crate) const CRASH_SEAM: bool = false;
// A release build that still had the seam would fail to compile here.
const _: () = assert!(CRASH_SEAM == cfg!(debug_assertions));

#[cfg(test)]
#[path = "json_import/tests.rs"]
mod tests;
