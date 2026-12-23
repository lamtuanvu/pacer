//! Built-in usage readers (design §3.4): `claude`, `codex`, `reactive` and `unmetered` compiled
//! into the service, so core-off status needs no plugin path. They are ports of
//! `plugins/pacer-usage/{claude,codex,util}.ts`. The readers that spawn a provider command
//! (`codex-live`, `arkcli`, metered `opencode stats`) are in [`crate::provider_readers`].
//!
//! The broker in [`crate::usage`] keeps its memo, last-good merge and store; it reaches a
//! reader through [`BuiltinDoor`], a [`PluginDoor`] that serves one synthetic bundled `usage`
//! entry and answers its `usage.read` calls natively. An installed reader comes after it in
//! `find`, and is asked through the service's plugin host.
//!
//! Differences from the plugin: the Codex reader reads the tail of each of the 15 newest
//! rollout logs on every read instead of resuming from persisted cursors (the cursor file
//! stays unwritten, which only costs reading up to 4 MB per file).

use crate::usage::PluginDoor;
use chrono::DateTime;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use pacer_plugin_ops::{
    consumers,
    extension::{EntriesFuture, ExtensionCalls},
    public::Entry,
};
use serde_json::{Map, Value, json};
use std::{
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::Arc,
};

const TAIL_BYTES: u64 = 4_000_000;
const MAX_FILES: usize = 15;
/// The id of the synthetic entry; the same id the bundled plugin has.
pub const BUILTIN_PLUGIN: &str = "pacer-usage";

/// What a reader is asked: the sealed call params of `usage_call_spec`.
pub struct ReadRequest<'a> {
    pub params: &'a Value,
    pub now: f64,
    /// Where the service runs: environment (for `PATH`) and the cache home.
    pub ctx: &'a Ctx,
    /// The account folder the host derived (`CODEX_HOME` for a live Codex read).
    pub account_home: Option<&'a str>,
}

/// Why a read could not give a reading at all (a reading with an `error` field is not this).
#[derive(Debug)]
pub struct AdapterError(pub String);

/// A source of usage readings for one provider (design §3.4).
pub trait UsageReader: Send + Sync {
    fn id(&self) -> &str;
    /// Whether this reader answers for `provider` (`claude-code`, `codex`, `arkcli`,
    /// `metered`) under `usage` (`quota`, `metered`, `reactive`, `unmetered`).
    fn supports(&self, provider: &str, usage: &str) -> bool;
    fn read(&self, request: &ReadRequest<'_>) -> Result<Value, AdapterError>;
}

pub(crate) fn empty(error: Option<&str>) -> Value {
    let mut reading = json!({"windows": [], "capturedAt": null, "stale": false});
    if let Some(error) = error {
        reading["error"] = json!(error);
    }
    reading
}

/// JavaScript writes an integral number without a decimal point.
pub(crate) fn number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9e15 {
        Value::from(value as i64)
    } else {
        Value::from(value)
    }
}

/// `parseTs`: unix seconds from unix s/ms (number or numeric string) or ISO-8601.
pub(crate) fn parse_ts(raw: Option<&Value>) -> Option<f64> {
    let secs = |v: f64| if v > 1e12 { v / 1000.0 } else { v };
    match raw? {
        Value::Number(n) => n.as_f64().filter(|v| v.is_finite()).map(secs),
        Value::String(text) => {
            let text = text.trim();
            if text.is_empty() {
                return None;
            }
            if let Ok(v) = text.parse::<f64>()
                && v.is_finite()
            {
                return Some(secs(v));
            }
            // Like `Date.parse`: RFC 3339, a date-time without a zone (read as UTC here), or a
            // bare date (UTC).
            if let Ok(d) = DateTime::parse_from_rfc3339(text) {
                return Some(d.timestamp_millis() as f64 / 1000.0);
            }
            for format in [
                "%Y-%m-%dT%H:%M:%S%.f",
                "%Y-%m-%d %H:%M:%S%.f",
                "%Y-%m-%dT%H:%M",
            ] {
                if let Ok(d) = chrono::NaiveDateTime::parse_from_str(text, format) {
                    return Some(d.and_utc().timestamp_millis() as f64 / 1000.0);
                }
            }
            chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d")
                .ok()
                .and_then(|d| d.and_hms_opt(0, 0, 0))
                .map(|d| d.and_utc().timestamp() as f64)
        }
        _ => None,
    }
}

pub(crate) fn to_num(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64).filter(|v| v.is_finite())
}

fn num_value(value: Option<&Value>) -> Value {
    match value {
        Some(v @ Value::Number(_)) => v.clone(),
        _ => Value::Null,
    }
}

pub struct ClaudeReader;

impl UsageReader for ClaudeReader {
    fn id(&self) -> &str {
        "claude"
    }
    fn supports(&self, provider: &str, usage: &str) -> bool {
        provider == "claude-code" && usage == "quota"
    }
    fn read(&self, request: &ReadRequest<'_>) -> Result<Value, AdapterError> {
        let files = request.params["resources"]["claudeFiles"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let mut candidates: Vec<Value> = files
            .iter()
            .filter_map(Value::as_str)
            .filter_map(|path| std::fs::read(path).ok())
            .filter_map(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .filter(Value::is_object)
            .filter(|d| parse_ts(d.get("captured_at")).is_none_or(|at| at <= request.now))
            .collect();
        candidates.sort_by(|a, b| {
            let key = |d: &Value| parse_ts(d.get("captured_at")).unwrap_or(f64::NEG_INFINITY);
            key(b).total_cmp(&key(a))
        });
        let Some(data) = candidates.first() else {
            return Ok(empty(Some(
                "no Claude rate-limit data yet (the Claude Code status line writes it)",
            )));
        };
        let mut windows = Vec::new();
        for (key, name, length, paced) in [
            ("seven_day", "weekly", 7 * 86400, true),
            ("five_hour", "5h", 5 * 3600, false),
        ] {
            let Some(w) = data.get(key).filter(|w| w.is_object()) else {
                continue;
            };
            windows.push(json!({
                "name": name,
                "usedPct": num_value(w.get("used_percentage")),
                "resetsAt": parse_ts(w.get("resets_at")).map_or(Value::Null, number),
                "lengthS": length,
                "paced": paced,
            }));
        }
        Ok(json!({
            "source": if data.get("source") == Some(&json!("session-log")) { "session-log" } else { "status-line" },
            "capturedAt": parse_ts(data.get("captured_at")).map_or(Value::Null, number),
            "stale": false,
            "windows": windows,
        }))
    }
}

/// One `rate_limits` sample from a rollout line.
#[derive(Clone, Debug)]
struct Observation {
    rate_limits: Value,
    observed_at: Option<f64>,
    alternatives: Vec<Observation>,
}

/// `findRateLimits`: depth-first, last-pushed first, like the plugin's explicit stack.
fn find_rate_limits(root: &Value) -> Option<&Value> {
    let mut stack = vec![root];
    while let Some(value) = stack.pop() {
        match value {
            Value::Array(items) => stack.extend(items.iter()),
            Value::Object(map) => {
                if let Some(rl) = map.get("rate_limits").filter(|r| r.is_object())
                    && (rl.get("primary").is_some_and(|p| !p.is_null())
                        || rl.get("secondary").is_some_and(Value::is_object))
                {
                    return Some(rl);
                }
                stack.extend(map.values());
            }
            _ => {}
        }
    }
    None
}

fn observation(event: &Value) -> Option<Observation> {
    Some(Observation {
        rate_limits: find_rate_limits(event)?.clone(),
        observed_at: event
            .is_object()
            .then(|| parse_ts(event.get("timestamp")))
            .flatten(),
        alternatives: Vec::new(),
    })
}

fn newer(a: Option<Observation>, b: Option<Observation>) -> Option<Observation> {
    let (a, b) = match (a, b) {
        (None, b) => return b,
        (a, None) => return a,
        (Some(a), Some(b)) => (a, b),
    };
    if a.observed_at == b.observed_at {
        let mut unique: Vec<Observation> = Vec::new();
        for sample in [a.clone()]
            .into_iter()
            .chain(a.alternatives)
            .chain([b.clone()])
            .chain(b.alternatives)
        {
            match unique
                .iter_mut()
                .find(|u| u.rate_limits == sample.rate_limits)
            {
                Some(slot) => *slot = sample,
                None => unique.push(sample),
            }
        }
        let mut last = unique.pop()?;
        last.alternatives = unique;
        return Some(last);
    }
    let key = |o: &Observation| o.observed_at.unwrap_or(f64::NEG_INFINITY);
    Some(if key(&b) >= key(&a) { b } else { a })
}

/// `windowsFromRateLimits`.
fn windows_from_rate_limits(rl: &Value, observed_at: Option<f64>) -> Vec<Value> {
    let mut windows = Vec::new();
    for key in ["primary", "secondary"] {
        let Some(w) = rl.get(key).filter(|w| w.is_object()) else {
            continue;
        };
        let mins = to_num(w.get("window_minutes")).unwrap_or(10080.0);
        if mins <= 0.0 {
            continue;
        }
        let mut resets = parse_ts(w.get("resets_at"));
        if resets.is_none()
            && let (Some(inside), Some(at)) = (to_num(w.get("resets_in_seconds")), observed_at)
        {
            resets = Some(at + inside);
        }
        windows.push(json!({
            "name": if mins >= 7.0 * 1440.0 { "weekly".to_string() } else { format!("{}h", (mins / 60.0).round()) },
            "usedPct": num_value(w.get("used_percent")),
            "resetsAt": resets.map_or(Value::Null, number),
            "lengthS": number(mins * 60.0),
            "paced": mins >= 1440.0,
        }));
    }
    windows
}

fn reading_from(observation: &Observation) -> Value {
    let mut reading = json!({
        "windows": windows_from_rate_limits(&observation.rate_limits, observation.observed_at),
        "capturedAt": observation.observed_at.map_or(Value::Null, number),
        "stale": false,
        "source": "session-log",
    });
    if !observation.alternatives.is_empty() {
        reading["alternatives"] =
            Value::Array(observation.alternatives.iter().map(reading_from).collect());
    }
    if let Some(credits) = observation
        .rate_limits
        .get("credits")
        .filter(|c| c.is_object())
    {
        let balance = match credits.get("balance") {
            Some(Value::String(text)) if !text.trim().is_empty() => text.trim().parse::<f64>().ok(),
            other => to_num(other),
        };
        reading["spending"] = json!({
            "creditsAvailable": credits.get("has_credits").filter(|v| v.is_boolean()).cloned().unwrap_or(Value::Null),
            "creditBalance": balance.filter(|b| b.is_finite()).map_or(Value::Null, number),
            "paidConsumption": "unknown",
        });
    }
    reading
}

/// `rollout-*.jsonl` files under `root`, newest first.
fn rollout_files(root: &Path) -> Vec<(PathBuf, f64)> {
    let mut out = Vec::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                dirs.push(path);
            } else if kind.is_file()
                && path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("rollout-") && n.ends_with(".jsonl"))
                && let Ok(meta) = entry.metadata()
            {
                let modified = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0.0, |d| d.as_secs_f64());
                out.push((path, modified));
            }
        }
    }
    out.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    out
}

/// The newest `rate_limits` observation in the tail of one rollout log. Only newline-terminated
/// records count; an unterminated tail is provisional.
fn last_observation(path: &Path, now: f64) -> std::io::Result<Option<Observation>> {
    let mut file = std::fs::File::open(path)?;
    let size = file.metadata()?.len();
    let start = size.saturating_sub(TAIL_BYTES);
    // One byte before the tail tells whether it starts on a line boundary.
    let from = start.saturating_sub(1);
    file.seek(SeekFrom::Start(from))?;
    let mut bytes = Vec::new();
    file.take(TAIL_BYTES + 1).read_to_end(&mut bytes)?;
    let at_boundary = start == 0 || bytes.first() == Some(&b'\n');
    if start > 0 && !bytes.is_empty() {
        bytes.remove(0);
    }
    let mut found: Option<Observation> = None;
    let mut lines = bytes.split(|b| *b == b'\n').collect::<Vec<_>>();
    lines.pop(); // after the last newline: unterminated or empty
    for (index, line) in lines.into_iter().enumerate() {
        if index == 0 && !at_boundary {
            continue;
        }
        let Ok(text) = std::str::from_utf8(line) else {
            continue;
        };
        if !text.contains("\"rate_limits\"") {
            continue;
        }
        let Some(candidate) = serde_json::from_str::<Value>(text)
            .ok()
            .and_then(|event| observation(&event))
        else {
            continue;
        };
        if candidate.observed_at.is_some_and(|at| at > now) {
            continue;
        }
        found = newer(found, Some(candidate));
    }
    Ok(found)
}

pub struct CodexReader;

impl UsageReader for CodexReader {
    fn id(&self) -> &str {
        "codex"
    }
    fn supports(&self, provider: &str, usage: &str) -> bool {
        provider == "codex" && usage == "quota"
    }
    fn read(&self, request: &ReadRequest<'_>) -> Result<Value, AdapterError> {
        // A refresh asks the CLI for the live windows; read-only never spawns, so it reads logs.
        if request.params["refresh"] == json!(true) && request.params["readOnly"] != json!(true) {
            return crate::provider_readers::read_codex_live(request);
        }
        let Some(root) = request.params["resources"]["codexSessions"].as_str() else {
            return Ok(empty(Some("no Codex session logs")));
        };
        let root = Path::new(root);
        if !root.exists() {
            return Ok(empty(Some("no Codex session logs")));
        }
        let mut selected: Option<Observation> = None;
        let mut samples: Vec<Observation> = Vec::new();
        for (path, _) in rollout_files(root).into_iter().take(MAX_FILES) {
            let observation = match last_observation(&path, request.now) {
                Ok(o) => o,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(AdapterError(error.to_string())),
            };
            if let Some(o) = &observation {
                samples.push(o.clone());
            }
            selected = newer(selected, observation);
        }
        let Some(selected) = selected else {
            return Ok(empty(Some(
                "no rate_limits found in recent Codex session logs",
            )));
        };
        let mut reading = reading_from(&selected);
        let mut alternatives = reading
            .get("alternatives")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        alternatives.extend(
            samples
                .iter()
                .filter(|s| s.observed_at != selected.observed_at)
                .map(reading_from),
        );
        reading["alternatives"] = Value::Array(alternatives);
        Ok(reading)
    }
}

/// `reactive` and `unmetered` accounts carry no windows; the verdict comes from marks.
pub struct FixedReader(pub &'static str);

impl UsageReader for FixedReader {
    fn id(&self) -> &str {
        self.0
    }
    fn supports(&self, _: &str, usage: &str) -> bool {
        usage == self.0
    }
    fn read(&self, _: &ReadRequest<'_>) -> Result<Value, AdapterError> {
        let mut reading = empty(None);
        reading["source"] = json!(self.0);
        Ok(reading)
    }
}

/// The readers compiled into the service, most specific first.
pub fn builtin_readers() -> Vec<Box<dyn UsageReader>> {
    vec![
        Box::new(FixedReader("reactive")),
        Box::new(FixedReader("unmetered")),
        Box::new(ClaudeReader),
        Box::new(CodexReader),
        Box::new(crate::provider_readers::ArkcliReader),
        Box::new(crate::provider_readers::MeteredReader),
    ]
}

/// The [`PluginDoor`] of a service with no core: the bundled `usage` entry, answered natively, and the
/// installed plugins of the host that serves this home, if one does.
pub struct BuiltinDoor {
    readers: Arc<Vec<Box<dyn UsageReader>>>,
}

impl BuiltinDoor {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            readers: Arc::new(builtin_readers()),
        })
    }
}

struct BuiltinCalls {
    readers: Arc<Vec<Box<dyn UsageReader>>>,
}

/// The `pacer-usage` row of the bundled table, with the state the strategy file gives it: a
/// disabled plugin is not found by `find`, as in TypeScript.
fn usage_entry(ctx: &Ctx) -> Result<Entry, CoreError> {
    let row = pacer_plugin_ops::bundled::row(BUILTIN_PLUGIN)
        .ok_or_else(|| CoreError::new(Code::Internal, "the bundled usage plugin is missing"))?;
    let config = pacer_plugin_ops::public_config(ctx)?;
    let state = pacer_plugin_ops::bundled::state_in(ctx, row, &config);
    let grant = config["installed"]
        .get(BUILTIN_PLUGIN)
        .cloned()
        .unwrap_or(Value::Null);
    Ok(pacer_plugin_ops::bundled::entry(
        row,
        row.manifest.clone(),
        grant,
        &state,
    ))
}

impl PluginDoor for BuiltinDoor {
    fn calls(&self) -> Box<dyn ExtensionCalls + '_> {
        Box::new(BuiltinCalls {
            readers: self.readers.clone(),
        })
    }
}

impl ExtensionCalls for BuiltinCalls {
    fn entries<'a>(&'a mut self, ctx: &'a Ctx) -> EntriesFuture<'a> {
        Box::pin(async move {
            let mut entries = vec![usage_entry(ctx)?];
            entries.extend(consumers::installed(ctx)?);
            Ok(entries)
        })
    }

    fn call<'a>(
        &'a mut self,
        ctx: &'a Ctx,
        id: &'a str,
        method: &'a str,
        params: Value,
    ) -> OpFuture<'a> {
        let readers = self.readers.clone();
        let ctx = ctx.clone();
        let method = method.to_owned();
        Box::pin(async move {
            if method != "usage.read" {
                return Err(CoreError::new(
                    pacer_foundation::api::Code::UnknownOp,
                    format!("{method} is not a built-in usage method"),
                ));
            }
            if id != BUILTIN_PLUGIN {
                return consumers::usage_reply(&ctx, id, &params["spec"]).await;
            }
            // The blocking reads run off the request path.
            tokio::task::spawn_blocking(move || {
                let call = &params["spec"]["params"];
                let provider = call["provider"].as_str().unwrap_or("");
                let usage = call["usage"].as_str().unwrap_or("");
                let now = call["now"].as_f64().unwrap_or(0.0);
                let account_home = params["spec"]["accountHome"].as_str();
                let request = ReadRequest {
                    params: call,
                    now,
                    ctx: &ctx,
                    account_home,
                };
                let Some(reader) = readers.iter().find(|r| r.supports(provider, usage)) else {
                    let mut reply = Map::new();
                    reply.insert(
                        "thrown".into(),
                        json!(format!("no quota source for {provider}")),
                    );
                    return Value::Object(reply);
                };
                match reader.read(&request) {
                    Ok(reading) => json!({"reading": reading}),
                    Err(error) => json!({"thrown": error.0}),
                }
            })
            .await
            .map_err(|e| CoreError::new(pacer_foundation::api::Code::Internal, e.to_string()))
        })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    /// A request against a throwaway context: no real home is ever read.
    pub(crate) fn req(params: &Value, now: f64) -> ReadRequest<'_> {
        static CTX: std::sync::OnceLock<Ctx> = std::sync::OnceLock::new();
        let ctx = CTX.get_or_init(|| Ctx {
            home: PathBuf::from("/nonexistent-home"),
            pacer_home: PathBuf::from("/nonexistent-pacer-home"),
            env: Default::default(),
            now: 0.0,
        });
        ReadRequest {
            params,
            now,
            ctx,
            account_home: None,
        }
    }

    #[test]
    fn timestamps_parse_like_js_date_parse() {
        let ts = |text: &str| parse_ts(Some(&Value::String(text.into()))).unwrap();
        assert_eq!(ts("2026-01-01T00:00:00Z"), 1_767_225_600.0);
        assert_eq!(ts("2026-01-01"), 1_767_225_600.0);
        assert_eq!(ts("2026-01-01T00:00:00"), 1_767_225_600.0);
        assert_eq!(ts("2026-01-01T00:00:00.500Z"), 1_767_225_600.5);
        assert!(parse_ts(Some(&Value::String("soon".into()))).is_none());
    }

    fn codex_dir(lines: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (name, body) in lines {
            let path = dir.path().join("sessions/2026/01").join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }
        dir
    }

    fn event(ts: &str, used: f64) -> String {
        format!(
            "{}\n",
            json!({"timestamp": ts, "payload": {"rate_limits": {
                "primary": {"used_percent": used, "window_minutes": 10080, "resets_at": 1_900_000_000},
                "secondary": {"used_percent": 5, "window_minutes": 300, "resets_in_seconds": 600}}}})
        )
    }

    fn params(root: &Path) -> Value {
        json!({"provider": "codex", "usage": "quota", "now": 1_800_000_000.0,
            "resources": {"codexSessions": root.join("sessions")}})
    }

    #[test]
    fn codex_reads_the_newest_observation_in_the_logs() {
        let body = format!(
            "{}{}",
            event("2026-01-01T00:00:00Z", 10.0),
            event("2026-01-02T00:00:00Z", 50.0)
        );
        let dir = codex_dir(&[("rollout-a.jsonl", &body)]);
        let call = params(dir.path());
        let reading = CodexReader.read(&req(&call, 1_800_000_000.0)).unwrap();
        assert_eq!(reading["windows"][0]["name"], "weekly");
        assert_eq!(reading["windows"][0]["usedPct"].as_f64(), Some(50.0));
        assert_eq!(reading["windows"][1]["name"], "5h");
        assert_eq!(reading["windows"][1]["resetsAt"], 1_767_312_000 + 600);
        assert_eq!(reading["source"], "session-log");
        assert_eq!(reading["stale"], false);
    }

    #[test]
    fn codex_ignores_the_future_and_unterminated_lines() {
        let body = format!(
            "{}{}{}",
            event("2026-01-01T00:00:00Z", 10.0),
            event("2099-01-01T00:00:00Z", 90.0),
            event("2026-01-03T00:00:00Z", 70.0).trim_end()
        );
        let dir = codex_dir(&[("rollout-a.jsonl", &body)]);
        let call = params(dir.path());
        let reading = CodexReader.read(&req(&call, 1_800_000_000.0)).unwrap();
        assert_eq!(reading["windows"][0]["usedPct"].as_f64(), Some(10.0));
    }

    #[test]
    fn codex_without_logs_or_limits_is_an_error_reading() {
        let dir = tempfile::tempdir().unwrap();
        let call = params(dir.path());
        let request = req(&call, 1.0);
        assert_eq!(
            CodexReader.read(&request).unwrap()["error"],
            "no Codex session logs"
        );
        let dir = codex_dir(&[("rollout-a.jsonl", "{\"a\":1}\n")]);
        let call = params(dir.path());
        let request = req(&call, 1.0);
        assert!(
            CodexReader.read(&request).unwrap()["error"]
                .as_str()
                .unwrap()
                .contains("no rate_limits")
        );
    }

    #[test]
    fn claude_takes_the_newest_status_line_file() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, at: &str, used: f64| {
            let path = dir.path().join(name);
            std::fs::write(
                &path,
                json!({"captured_at": at, "seven_day": {"used_percentage": used, "resets_at": 1_900_000_000},
                    "five_hour": {"used_percentage": 1}}).to_string(),
            )
            .unwrap();
            path.to_string_lossy().into_owned()
        };
        let old = write("a.json", "2026-01-01T00:00:00Z", 10.0);
        let new = write("b.json", "2026-01-02T00:00:00Z", 40.0);
        let call = json!({"provider": "claude-code", "usage": "quota", "now": 1_800_000_000.0,
            "resources": {"claudeFiles": [old, new]}});
        let reading = ClaudeReader.read(&req(&call, 1_800_000_000.0)).unwrap();
        assert_eq!(reading["windows"][0]["usedPct"].as_f64(), Some(40.0));
        assert_eq!(reading["source"], "status-line");
        let none = json!({"resources": {"claudeFiles": []}});
        assert!(
            ClaudeReader.read(&req(&none, 1.0)).unwrap()["error"]
                .as_str()
                .unwrap()
                .starts_with("no Claude rate-limit data")
        );
    }
}
