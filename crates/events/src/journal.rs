//! The receipt journal that repairs half-written publishes (`src/link/pump-recovery.ts`, R58).
//!
//! A receipt pins the outbox inode with a hard link until the pump's SQLite checkpoint commits.
//! Rotation, by this or an older publisher, replaces the public pathname but cannot erase the
//! pinned bytes, so a restart can tell which of the pump's lines reached the outbox. Two pins
//! alternate so replacing a receipt never removes its evidence first. No public outbox field or
//! lock protocol changes. Files live under `link/`: `pump-publish.json`,
//! `pump-publish-{0,1}.jsonl` and `pump-notifications.json`.
use crate::ledger::{self, Row};
use pacer_foundation::{
    Ctx, fsutil,
    lock::{LockError, LockOptions, with_lock},
};
use pacer_store::outbox::{
    append_outbox_for_publish, read_latest, read_outbox_since, reduce, rotate_outbox, write_latest,
};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io,
    os::unix::fs::{FileExt, OpenOptionsExt},
    path::PathBuf,
    time::Duration,
};

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.to_owned())
}
fn link(ctx: &Ctx, name: &str) -> PathBuf {
    ctx.pacer_home.join("link").join(name)
}
fn outbox(ctx: &Ctx) -> PathBuf {
    link(ctx, "outbox.jsonl")
}
fn receipt_path(ctx: &Ctx) -> PathBuf {
    link(ctx, "pump-publish.json")
}
fn pin_path(ctx: &Ctx, slot: u8) -> PathBuf {
    link(ctx, &format!("pump-publish-{slot}.jsonl"))
}
fn notification_path(ctx: &Ctx) -> PathBuf {
    link(ctx, "pump-notifications.json")
}
fn lock_error(error: LockError) -> io::Error {
    match error {
        LockError::Io(e) => e,
        other => io::Error::other(other.to_string()),
    }
}
fn remove(path: PathBuf) {
    let _ = fs::remove_file(path);
}
fn sql(error: rusqlite::Error) -> io::Error {
    io::Error::other(error.to_string())
}

/// A pending publication: the entries the pump is about to append, the offset the outbox had
/// when the receipt was staged and the ledger rows already recovered from earlier receipts.
#[derive(Clone, Debug)]
pub struct Receipt {
    pub offset: u64,
    pub entries: Vec<Value>,
    pub slot: u8,
    pub recovered: Vec<Value>,
}

fn read_receipt(ctx: &Ctx) -> io::Result<Option<Receipt>> {
    let text = match fs::read_to_string(receipt_path(ctx)) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let value: Value =
        serde_json::from_str(&text).map_err(|_| invalid("invalid pump publication receipt"))?;
    let offset = value["offset"].as_u64();
    let slot = value["slot"].as_u64().filter(|s| *s <= 1);
    match (
        offset,
        slot,
        value["entries"].as_array(),
        value["recovered"].as_array(),
    ) {
        (Some(offset), Some(slot), Some(entries), Some(recovered)) => Ok(Some(Receipt {
            offset,
            entries: entries.clone(),
            slot: slot as u8,
            recovered: recovered.clone(),
        })),
        _ => Err(invalid("invalid pump publication receipt")),
    }
}

/// Events the pump already published for tasks whose checkpoint did not commit: a durable
/// handoff, because status or setup may fail after receipt recovery succeeded.
pub fn pending_notifications(ctx: &Ctx) -> io::Result<Vec<Value>> {
    let text = match fs::read_to_string(notification_path(ctx)) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e),
    };
    let events: Vec<Value> =
        serde_json::from_str(&text).map_err(|_| invalid("invalid pending pump notifications"))?;
    if events
        .iter()
        .any(|e| e["type"] != "task" || !e["data"]["id"].is_string())
    {
        return Err(invalid("invalid pending pump notifications"));
    }
    Ok(events)
}

pub fn finish_notifications(ctx: &Ctx) {
    remove(notification_path(ctx));
}

fn handoff_notifications(ctx: &Ctx, rows: &[Value]) -> io::Result<()> {
    let events: Vec<Value> = rows
        .iter()
        .filter(|row| row.get("data").is_some_and(|d| !d.is_null()))
        .map(|row| json!({"type":"task","data":row["data"]}))
        .collect();
    if events.is_empty() {
        return Ok(());
    }
    let mut unique = Vec::new();
    let mut seen = HashSet::new();
    for event in pending_notifications(ctx)?.into_iter().chain(events) {
        if seen.insert(event.to_string()) {
            unique.push(event);
        }
    }
    fsutil::write_json_atomic(&notification_path(ctx), &unique)
}

/// Alternates two pins so replacing a receipt never removes its evidence first.
fn stage(
    ctx: &Ctx,
    entries: &[Value],
    recovered: &[Value],
    prior: Option<&Receipt>,
) -> io::Result<()> {
    let slot = if prior.map(|p| p.slot) == Some(0) {
        1
    } else {
        0
    };
    let pin = pin_path(ctx, slot);
    if let Some(dir) = outbox(ctx).parent() {
        fs::create_dir_all(dir)?;
    }
    OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(outbox(ctx))?;
    remove(pin.clone());
    fs::hard_link(outbox(ctx), &pin)?;
    let receipt = json!({
        "offset": fs::metadata(&pin)?.len(),
        "entries": entries, "slot": slot, "recovered": recovered,
    });
    fsutil::write_json_atomic(&receipt_path(ctx), &receipt)?;
    if let Some(prior) = prior {
        remove(pin_path(ctx, prior.slot));
    }
    Ok(())
}

/// Called under the link lock, immediately before the append. Refuses while an older receipt
/// still awaits recovery.
pub fn prepare(ctx: &Ctx, entries: &[Value]) -> io::Result<()> {
    if read_receipt(ctx)?.is_some() {
        return Err(io::Error::other("pump publication recovery is pending"));
    }
    stage(ctx, entries, &[], None)
}

/// Clears the receipt and its pins, after the checkpoint (or its recovered rows) committed.
pub fn finish(ctx: &Ctx) {
    remove(receipt_path(ctx));
    for slot in [0, 1] {
        remove(pin_path(ctx, slot));
    }
}

fn task_rows(entries: &[Value]) -> Vec<Value> {
    entries
        .iter()
        .filter(|e| e["envelope"]["type"] == "task")
        .map(|e| {
            json!({"id": e["envelope"]["data"]["id"], "state": e["envelope"]["data"]["state"],
                   "data": e["envelope"]["data"], "eventAt": e["at"]})
        })
        .collect()
}

/// Recovers before selection. The cursor stays unchanged, so the next reconcile rebuilds
/// membership. A complete prefix proves publication; a missing suffix (including terminal
/// alerts after a task event) is journaled again before it is appended. Returns the envelopes
/// that had to be replayed.
pub fn recover(ctx: &Ctx, db: &Connection) -> io::Result<Vec<Value>> {
    if read_receipt(ctx)?.is_none() {
        return Ok(vec![]);
    }
    let options = LockOptions {
        timeout: Duration::from_secs(5),
        ..LockOptions::default()
    };
    with_lock(ctx, "link", options, || recover_locked(ctx, db)).map_err(lock_error)?
}

fn recover_locked(ctx: &Ctx, db: &Connection) -> io::Result<Vec<Value>> {
    let Some(pending) = read_receipt(ctx)? else {
        return Ok(vec![]);
    };
    let pin = File::open(pin_path(ctx, pending.slot))?; // missing evidence fails closed
    let mut count = 0;
    let mut offset = pending.offset;
    for entry in &pending.entries {
        let expected = format!(
            "{}\n",
            serde_json::to_string(entry).map_err(io::Error::other)?
        )
        .into_bytes();
        let mut actual = vec![0u8; expected.len()];
        let size = pin.read_at(&mut actual, offset)?;
        let json_length = expected.len() - 1;
        // A complete final JSON object without a newline still proves the event was
        // observable; another publisher may since have appended after it.
        if size < json_length || actual[..json_length] != expected[..json_length] {
            break;
        }
        count += 1;
        offset +=
            (json_length + usize::from(size > json_length && actual[json_length] == b'\n')) as u64;
    }
    // An interruption after append can leave latest behind. Repair it under the lock before
    // replaying a suffix or comparing task data.
    let mut snapshot = read_latest(ctx);
    let before = snapshot["seq"].as_f64().unwrap_or(0.0);
    for entry in read_outbox_since(ctx, before)? {
        if entry["seq"].as_f64() != snapshot["seq"].as_f64().map(|s| s + 1.0) {
            return Err(io::Error::other("outbox sequence gap during pump recovery"));
        }
        snapshot = reduce(
            &snapshot,
            &entry["envelope"],
            entry["at"].as_f64().unwrap_or(ctx.now),
        );
    }
    if snapshot["seq"].as_f64() != Some(before) {
        write_latest(ctx, &snapshot)?;
    }
    let mut recovered = pending.recovered.clone();
    recovered.extend(task_rows(&pending.entries[..count]));
    let mut replayed = Vec::new();
    if count < pending.entries.len() {
        // Never concatenate a replay onto a torn JSON line. Repairing arbitrary torn writes is
        // a shared outbox concern: keep the receipt and fail closed.
        let size = fs::metadata(outbox(ctx)).map(|m| m.len()).unwrap_or(0);
        if size > 0 {
            let mut last = [0u8; 1];
            let tail = File::open(outbox(ctx))?;
            if tail.read_at(&mut last, size - 1)? != 1 || last[0] != b'\n' {
                return Err(io::Error::other(
                    "outbox has an incomplete line; pump receipt retained for recovery",
                ));
            }
        }
        let suffix: Vec<Value> = pending.entries[count..]
            .iter()
            .map(|entry| {
                snapshot = reduce(
                    &snapshot,
                    &entry["envelope"],
                    entry["at"].as_f64().unwrap_or(ctx.now),
                );
                let mut next = entry.clone();
                next["seq"] = snapshot["seq"].clone();
                next
            })
            .collect();
        stage(ctx, &suffix, &recovered, Some(&pending))?;
        append_outbox_for_publish(ctx, &suffix)?;
        write_latest(ctx, &snapshot)?;
        rotate_outbox(ctx)?;
        pacer_store::notify_published();
        recovered.extend(task_rows(&suffix));
        replayed.extend(suffix.iter().map(|e| e["envelope"].clone()));
    }
    let rows: Vec<Row> = recovered.iter().filter_map(Row::from_value).collect();
    ledger::transaction(db, || ledger::write(db, &rows)).map_err(sql)?;
    handoff_notifications(ctx, &recovered)?;
    finish(ctx);
    Ok(replayed)
}
