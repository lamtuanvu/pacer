//! The host-owned identity audit log (`src/identity/audit.ts`): append-only, 0600, moved to `.1` at 1 MiB.
use super::{CoreError, Ctx, LockOptions, Value, io_error, js_number, lock_error, sha256_hex};
use pacer_foundation::lock::with_lock;
use serde_json::{Map, json};
use std::{
    collections::HashMap,
    fs,
    sync::{LazyLock, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

/// At this size the log moves to `.1`, replacing the previous generation.
pub const AUDIT_MAX_BYTES: u64 = 1024 * 1024;
/// Refused requests logged per plugin per minute; the next one writes one `suppressed` line.
pub const AUDIT_REFUSALS_PER_MINUTE: u32 = 10;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Outcome {
    Signed,
    Refused,
}

pub(super) struct Entry<'a> {
    pub plugin_id: &'a str,
    pub purpose: &'a str,
    pub payload: Option<&'a [u8]>,
    pub outcome: Outcome,
    pub reason: Option<&'a str>,
    pub machine_id: Option<&'a str>,
}

struct Window {
    start: f64,
    count: u32,
    suppressed: u32,
}

static REFUSALS: LazyLock<Mutex<HashMap<String, Window>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Wall clock in Unix seconds: a plugin's `ctx.now` is fixed when the plugin starts.
fn clock() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// Caller-chosen text is logged at most this long (refused requests carry whatever the caller sent).
const AUDIT_TEXT_MAX: usize = 64;

fn capped(text: &str) -> String {
    text.chars().take(AUDIT_TEXT_MAX).collect()
}

pub fn audit_path(ctx: &Ctx) -> std::path::PathBuf {
    ctx.pacer_home.join("logs").join("identity-audit.jsonl")
}

/// Record one signature or refused request: who asked, for what purpose, and the SHA-256 of the
/// payload, never the payload.
pub(super) fn audit_signature(ctx: &Ctx, e: &Entry<'_>) -> Result<(), CoreError> {
    let mut suppressed_before = None;
    if e.outcome == Outcome::Refused {
        let key = format!("{}\0{}", ctx.pacer_home.display(), e.plugin_id);
        let now = clock();
        let mut windows = REFUSALS.lock().unwrap_or_else(|p| p.into_inner());
        let fresh = windows.get(&key).is_none_or(|w| now - w.start >= 60.0);
        if fresh {
            let carried = windows.get(&key).map_or(0, |w| w.suppressed);
            suppressed_before = (carried > 0).then_some(carried);
            windows.insert(
                key.clone(),
                Window {
                    start: now,
                    count: 0,
                    suppressed: 0,
                },
            );
        }
        let Some(w) = windows.get_mut(&key) else {
            return Ok(());
        };
        w.count += 1;
        if w.count > AUDIT_REFUSALS_PER_MINUTE + 1 {
            w.suppressed += 1;
            return Ok(());
        }
        if w.count == AUDIT_REFUSALS_PER_MINUTE + 1 {
            w.suppressed += 1;
            drop(windows);
            let reason = format!(
                "more than {AUDIT_REFUSALS_PER_MINUTE} refused requests in a minute; more refusals from this plugin are not logged until the minute ends"
            );
            return append(
                ctx,
                json!({"at":js_number(ctx.now),"pluginId":capped(e.plugin_id),"purpose":"","outcome":"suppressed","reason":reason}),
            );
        }
    }
    let mut line = Map::new();
    line.insert("at".into(), js_number(ctx.now));
    line.insert("pluginId".into(), capped(e.plugin_id).into());
    line.insert("purpose".into(), capped(e.purpose).into());
    if let Some(payload) = e.payload {
        line.insert("sha256".into(), sha256_hex(payload).into());
    }
    line.insert(
        "outcome".into(),
        match e.outcome {
            Outcome::Signed => "signed",
            Outcome::Refused => "refused",
        }
        .into(),
    );
    if let Some(reason) = e.reason {
        line.insert("reason".into(), reason.into());
    }
    if let Some(id) = e.machine_id {
        line.insert("machineId".into(), id.into());
    }
    if let Some(n) = suppressed_before {
        line.insert("suppressed".into(), Value::from(n));
    }
    append(ctx, Value::Object(line))
}

fn append(ctx: &Ctx, line: Value) -> Result<(), CoreError> {
    let path = audit_path(ctx);
    let mut bytes = serde_json::to_vec(&line).map_err(io_error)?;
    bytes.push(b'\n');
    let dir = ctx.pacer_home.join("logs");
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .map_err(io_error)?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).map_err(io_error)?;
    }
    #[cfg(not(unix))]
    fs::create_dir_all(&dir).map_err(io_error)?;
    let full = || fs::metadata(&path).is_ok_and(|m| m.len() >= AUDIT_MAX_BYTES);
    // Recheck under the lock: another process may have moved the log already, and renaming its
    // fresh file would drop a generation.
    if full() {
        with_lock(ctx, "identity-audit", LockOptions::default(), || {
            if full() {
                let mut moved = path.as_os_str().to_os_string();
                moved.push(".1");
                fs::rename(&path, moved).map_err(io_error)?;
            }
            Ok(())
        })
        .map_err(lock_error)??;
    }
    let mut options = fs::OpenOptions::new();
    options.append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    std::io::Write::write_all(&mut options.open(&path).map_err(io_error)?, &bytes)
        .map_err(io_error)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).map_err(io_error)?;
    }
    Ok(())
}
