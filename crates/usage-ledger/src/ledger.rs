//! The usage ledger (`src/usage/ledger.ts`): one file per owner under
//! `$PACER_HOME/usage/<agent>/<owner-id>.json`. It holds the last good reading and nothing else:
//! no staleness flag, no error, no history. Writers replace the whole reading; the newest capture
//! wins. Readers read it directly.

use crate::freshness_generated::{
    EXHAUSTED_PCT, WINDOW_CAP_LONG_S, WINDOW_CAP_SHORT_MAX_LENGTH_S, WINDOW_CAP_SHORT_S,
};
use pacer_foundation::Ctx;
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

const SCHEMA: f64 = 1.0;
/// An unchanged reading is rewritten at most this often, so a busy status line does not churn the disk.
const REWRITE_AFTER_S: f64 = 30.0;
const SOURCES: [&str; 6] = [
    "status-line",
    "session-log",
    "provider-cli",
    "metered",
    "reactive",
    "unmetered",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LedgerAgent {
    Claude,
    Codex,
    Endpoint,
}

impl LedgerAgent {
    pub const ALL: [LedgerAgent; 3] = [Self::Claude, Self::Codex, Self::Endpoint];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Endpoint => "endpoint",
        }
    }
}

/// Who a reading belongs to: a login, a folder or an account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LedgerOwner {
    pub kind: &'static str,
    pub id: String,
}

/// A window in the ledger. `captured_at` is present only when the window is older than its reading.
#[derive(Clone, Debug, PartialEq)]
pub struct LedgerWindow {
    pub name: String,
    pub used_pct: Option<f64>,
    pub resets_at: Option<f64>,
    pub length_s: f64,
    pub paced: bool,
    pub captured_at: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LedgerReading {
    pub captured_at: f64,
    pub source: String,
    pub windows: Vec<LedgerWindow>,
    pub spend_usd: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LedgerWrite {
    Written,
    Older,
    Unchanged,
    Rejected,
    Skipped,
}

impl LedgerWrite {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Written => "written",
            Self::Older => "older",
            Self::Unchanged => "unchanged",
            Self::Rejected => "rejected",
            Self::Skipped => "skipped",
        }
    }

    /// Whether the reading is now on disk, or was before: not `skipped` and not `rejected`.
    pub fn filed(self) -> bool {
        !matches!(self, Self::Skipped | Self::Rejected)
    }
}

/// `OWNER_ID`: `^[a-z0-9-]{1,80}$`.
fn valid_owner_id(id: &str) -> bool {
    (1..=80).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// The ledger file of an owner; `None` for an owner id the file layout cannot hold.
pub fn ledger_path(ctx: &Ctx, agent: LedgerAgent, owner_id: &str) -> Option<PathBuf> {
    valid_owner_id(owner_id).then(|| {
        ctx.pacer_home
            .join("usage")
            .join(agent.as_str())
            .join(format!("{owner_id}.json"))
    })
}

fn stale_after_s(length_s: f64) -> f64 {
    if length_s <= WINDOW_CAP_SHORT_MAX_LENGTH_S {
        WINDOW_CAP_SHORT_S
    } else {
        WINDOW_CAP_LONG_S
    }
}

/// A number the way JSON.parse yields it: an integral value is an integer, so a reading round-trips
/// through the ledger without turning `42` into `42.0`.
pub(crate) fn num(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9e15 {
        Value::from(value as i64)
    } else {
        Value::from(value)
    }
}

pub(crate) fn opt_num(value: Option<f64>) -> Value {
    value.map_or(Value::Null, num)
}

fn finite(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64).filter(|v| v.is_finite())
}

/// `validWindow` and the window part of `normalize`.
fn window_from(value: &Value, reading_at: f64, own_time: bool) -> Option<LedgerWindow> {
    let object = value.as_object()?;
    let name = object.get("name")?.as_str().filter(|n| !n.is_empty())?;
    let nullable = |key: &str| match object.get(key)? {
        Value::Null => Some(None),
        other => other.as_f64().filter(|v| v.is_finite()).map(Some),
    };
    let used_pct = nullable("usedPct")?;
    if used_pct.is_some_and(|v| v < 0.0) {
        return None;
    }
    let resets_at = nullable("resetsAt")?;
    let length_s = finite(object.get("lengthS")).filter(|v| *v >= 0.0)?;
    let paced = object.get("paced")?.as_bool()?;
    // A window keeps a capture time of its own only when it is older than the reading it sits in.
    let captured_at = if own_time {
        finite(object.get("capturedAt")).filter(|at| *at < reading_at)
    } else {
        None
    };
    Some(LedgerWindow {
        name: name.to_owned(),
        used_pct,
        resets_at,
        length_s,
        paced,
        captured_at,
    })
}

impl LedgerReading {
    /// `normalize`: only the fields the ledger stores; a name appears once and the last one given
    /// wins. `own_times` keeps the capture times the ledger itself assigned to older windows.
    pub fn parse(value: &Value, own_times: bool) -> Option<Self> {
        let captured_at = finite(value.get("capturedAt"))?;
        let source = value.get("source")?.as_str()?;
        if !SOURCES.contains(&source) {
            return None;
        }
        let spend_usd = match value.get("spendUsd") {
            None | Some(Value::Null) => None,
            Some(v) => Some(v.as_f64().filter(|s| s.is_finite() && *s >= 0.0)?),
        };
        let mut windows: Vec<LedgerWindow> = Vec::new();
        for raw in value.get("windows")?.as_array()? {
            let window = window_from(raw, captured_at, own_times)?;
            windows.retain(|w| w.name != window.name);
            windows.push(window);
        }
        Some(Self {
            captured_at,
            source: source.to_owned(),
            windows,
            spend_usd,
        })
    }

    pub fn windows_value(&self) -> Vec<Value> {
        self.windows.iter().map(LedgerWindow::to_value).collect()
    }

    /// The reading in the shape the file holds it (without `schema`, `agent` and `owner`).
    pub fn to_value(&self) -> Value {
        json!({
            "capturedAt": num(self.captured_at),
            "source": self.source,
            "windows": self.windows_value(),
            "spendUsd": opt_num(self.spend_usd),
        })
    }
}

impl LedgerWindow {
    pub fn to_value(&self) -> Value {
        let mut out = Map::new();
        out.insert("name".into(), json!(self.name));
        out.insert("usedPct".into(), opt_num(self.used_pct));
        out.insert("resetsAt".into(), opt_num(self.resets_at));
        out.insert("lengthS".into(), num(self.length_s));
        out.insert("paced".into(), json!(self.paced));
        if let Some(at) = self.captured_at {
            out.insert("capturedAt".into(), num(at));
        }
        Value::Object(out)
    }
}

enum Stored {
    None,
    Unreadable,
    Ok(LedgerReading),
}

fn load(path: &Path) -> Stored {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Stored::None,
        Err(_) => return Stored::Unreadable,
    };
    let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
        return Stored::Unreadable;
    };
    if value.get("schema").and_then(Value::as_f64) != Some(SCHEMA) {
        return Stored::Unreadable;
    }
    LedgerReading::parse(&value, true).map_or(Stored::Unreadable, Stored::Ok)
}

/// The owner's last good reading, or `None` when there is none or the file cannot be understood.
pub fn read_ledger(ctx: &Ctx, agent: LedgerAgent, owner_id: &str) -> Option<LedgerReading> {
    match load(&ledger_path(ctx, agent, owner_id)?) {
        Stored::Ok(reading) => Some(reading),
        _ => None,
    }
}

/// A window the new reading does not report stays, under its own capture time, while it still
/// says something: it is inside its freshness cap, or it was exhausted and has not reset.
fn carried(stored: &LedgerReading, next: &LedgerReading) -> Vec<LedgerWindow> {
    stored
        .windows
        .iter()
        .filter(|w| !next.windows.iter().any(|n| n.name == w.name))
        .filter(|w| {
            let at = w.captured_at.unwrap_or(stored.captured_at);
            if w.resets_at.is_some_and(|r| r <= next.captured_at) {
                return false;
            }
            let fresh = next.captured_at - at < stale_after_s(w.length_s);
            let exhausted = w.used_pct.is_some_and(|p| p >= EXHAUSTED_PCT) && w.resets_at.is_some();
            fresh || exhausted
        })
        .map(|w| LedgerWindow {
            captured_at: Some(w.captured_at.unwrap_or(stored.captured_at)),
            ..w.clone()
        })
        .collect()
}

fn newer_schema(path: &Path) -> bool {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|v| v.get("schema").and_then(Value::as_f64))
        .is_some_and(|schema| schema > SCHEMA)
}

/// Replace the owner's reading when this capture is newer. Every window the reading reports is
/// replaced; one it omits is kept only as `carried` allows. There is no lock: the rename is
/// atomic, so the file is always one complete reading. A file written by a newer schema is left
/// alone; a damaged schema-1 file is replaced. `asked` marks a reading collected on an explicit
/// refresh. `read_only` is the context's `readOnly`: nothing is written.
pub fn write_ledger(
    ctx: &Ctx,
    read_only: bool,
    agent: LedgerAgent,
    owner: &LedgerOwner,
    reading: &Value,
    asked: bool,
) -> LedgerWrite {
    // Incoming windows all belong to this capture; only the ledger assigns a window an older time.
    let Some(incoming) = LedgerReading::parse(reading, false) else {
        return LedgerWrite::Rejected;
    };
    write_parsed(ctx, read_only, agent, owner, incoming, asked)
}

fn write_parsed(
    ctx: &Ctx,
    read_only: bool,
    agent: LedgerAgent,
    owner: &LedgerOwner,
    incoming: LedgerReading,
    asked: bool,
) -> LedgerWrite {
    let Some(path) = ledger_path(ctx, agent, &owner.id) else {
        return LedgerWrite::Rejected;
    };
    if incoming.captured_at > ctx.now {
        return LedgerWrite::Rejected;
    }
    let mut next = incoming.clone();
    match load(&path) {
        Stored::Unreadable if newer_schema(&path) => return LedgerWrite::Rejected,
        // A writer's clock is its start time, so a slow process must never treat a newer stored
        // capture as replaceable.
        Stored::Ok(stored) => {
            if next.captured_at <= stored.captured_at {
                return LedgerWrite::Older;
            }
            next.windows.extend(carried(&stored, &incoming));
            // Passive reports repeat every few seconds, so an identical one is not rewritten at
            // once. A reading someone asked for is always recorded.
            if !asked
                && next.windows == stored.windows
                && next.source == stored.source
                && next.spend_usd == stored.spend_usd
                && next.captured_at - stored.captured_at < REWRITE_AFTER_S
            {
                return LedgerWrite::Unchanged;
            }
        }
        _ => {}
    }
    if read_only {
        return LedgerWrite::Skipped;
    }
    let mut file = json!({
        "schema": 1,
        "agent": agent.as_str(),
        "owner": {"kind": owner.kind, "id": owner.id},
    });
    if let (Some(file), Value::Object(reading)) = (file.as_object_mut(), next.to_value()) {
        file.extend(reading);
    }
    match save(&path, pacer_js_json::stringify(&file).as_bytes()) {
        Ok(()) => LedgerWrite::Written,
        // The caller treats a failed save as one that could not file the reading.
        Err(_) => LedgerWrite::Skipped,
    }
}

fn save(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        if let Some(dir) = path.parent() {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)?;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
            if let Some(usage) = dir.parent() {
                std::fs::set_permissions(usage, std::fs::Permissions::from_mode(0o700))?;
            }
        }
    }
    pacer_foundation::fsutil::write_private(path, bytes)
}

/// Owner ids that have a ledger file for this agent kind.
pub fn list_ledger_owners(ctx: &Ctx, agent: LedgerAgent) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(ctx.pacer_home.join("usage").join(agent.as_str())) else {
        return Vec::new();
    };
    let mut ids: Vec<String> = entries
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter_map(|name| name.strip_suffix(".json").map(str::to_owned))
        .filter(|id| valid_owner_id(id))
        .collect();
    ids.sort();
    ids
}

pub fn delete_ledger(ctx: &Ctx, read_only: bool, agent: LedgerAgent, owner_id: &str) {
    if read_only {
        return;
    }
    if let Some(path) = ledger_path(ctx, agent, owner_id) {
        let _ = std::fs::remove_file(path);
    }
}

/// Remove hour-old temp files a killed writer left behind; a younger one may belong to a writer
/// about to rename it. `now_ms` is `Date.now()`.
pub fn sweep_ledger_tmps(ctx: &Ctx, now_ms: f64) -> usize {
    let mut removed = 0;
    for agent in LedgerAgent::ALL {
        let dir = ctx.pacer_home.join("usage").join(agent.as_str());
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if !entry.file_name().to_string_lossy().ends_with(".tmp") {
                continue;
            }
            let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
                continue;
            };
            let age_ms = meta
                .modified()
                .ok()
                .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0.0, |d| d.as_secs_f64() * 1000.0);
            if !meta.is_file() || now_ms - age_ms <= 60.0 * 60.0 * 1000.0 {
                continue;
            }
            if std::fs::remove_file(entry.path()).is_ok() {
                removed += 1;
            }
        }
    }
    removed
}
