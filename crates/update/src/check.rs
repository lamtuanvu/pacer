//! `update.check`: `checkForUpdate` in `src/update/check.ts`, then the `update` config publication.
use crate::manager::update_manager;
use crate::{
    Code, CoreError,
    feed::{self, Channel},
    js, object, received, refuse_enforcement,
};
use pacer_foundation::{Ctx, api::OpFuture};
use pacer_store::publish_config_change;
use serde_json::{Map, Value, json};
use std::{fs, path::Path, sync::OnceLock};

const CACHE_S: f64 = 86_400.0;
const DEV_VERSION: &str = "0.0.0-dev";

/// `currentVersion()`: the build define, else the workspace package version.
pub fn current_version() -> &'static str {
    static VERSION: OnceLock<String> = OnceLock::new();
    VERSION.get_or_init(|| {
        if let Some(version) = option_env!("PACER_BUILD_VERSION") {
            return version.into();
        }
        serde_json::from_str::<Value>(include_str!("../../../package.json"))
            .ok()
            .and_then(|pkg| pkg["version"].as_str().map(str::to_owned))
            .filter(|v| is_version(v))
            .unwrap_or_else(|| DEV_VERSION.into())
    })
}

pub fn update_check(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        refuse_enforcement(ctx)?;
        let map = object(&params)?;
        let force = match map.get("force") {
            None => false,
            Some(Value::Bool(force)) => *force,
            Some(other) => {
                return Err(CoreError::new(
                    Code::InvalidInput,
                    format!(
                        "force: Invalid input: expected boolean, received {}",
                        received(Some(other))
                    ),
                ));
            }
        };
        let check = {
            let ctx = ctx.clone();
            tokio::task::spawn_blocking(move || check_for_update(&ctx, force, None))
                .await
                .map_err(|e| CoreError::new(Code::Internal, e.to_string()))?
        };
        publish_config_change(ctx, "update").map_err(|e| {
            CoreError::new(Code::Internal, format!("update publication failed: {e}"))
        })?;
        let current = current_version();
        let manager = update_manager(ctx);
        let managed = |result: &mut Value| {
            if let Some(manager) = &manager {
                result["managedBy"] = manager.by.into();
                result["managedHint"] = manager.message.clone().into();
            }
        };
        let Some(check) = check else {
            let mut result = json!({"current": current, "latest": null, "available": false, "plugin": null, "disabled": true});
            managed(&mut result);
            return Ok(result);
        };
        let available = check.latest.as_deref().is_some_and(|latest| {
            !latest.is_empty() && is_version(current) && compare_versions(latest, current) > 0
        });
        let latest = check
            .latest_raw
            .clone()
            .unwrap_or_else(|| json!(check.latest));
        let mut result =
            json!({"current": current, "latest": latest, "available": available, "plugin": null});
        if js::truthy(&check.error) {
            result["error"] = check.error;
        }
        managed(&mut result);
        Ok(result)
    })
}

pub(crate) struct Check {
    pub(crate) checked_at: f64,
    pub(crate) latest: Option<String>,
    /// A cached `latest` that was an array, echoed as stored (TypeScript tests it as the string
    /// `String(array)` and keeps the array in the reply).
    pub(crate) latest_raw: Option<Value>,
    pub(crate) error: Value,
}

/// The check itself, blocking: the scheduler loop and the operation share it. `base` overrides
/// `PACER_RELEASE_BASE` (the CLI's `--base`). `None` means checks are disabled.
pub(crate) fn check_for_update(ctx: &Ctx, force: bool, base: Option<&str>) -> Option<Check> {
    if !checks_enabled(ctx) {
        return None;
    }
    let channel = update_channel(ctx);
    let cached = read_cache(ctx, channel);
    if !force
        && cached
            .as_ref()
            .is_some_and(|c| ctx.now >= c.checked_at && ctx.now - c.checked_at < CACHE_S)
    {
        return cached;
    }
    let (latest, latest_raw) = cached.map_or((None, None), |c| (c.latest, c.latest_raw));
    let base = base.map(str::to_owned).or_else(|| {
        ctx.env
            .get("PACER_RELEASE_BASE")
            .filter(|b| !b.is_empty())
            .cloned()
    });
    let (latest, latest_raw, error) = match feed::latest_for(base.as_deref(), channel) {
        Ok((version, error)) => (Some(version), None, error),
        Err(message) => (latest, latest_raw, Some(message)),
    };
    let check = Check {
        checked_at: ctx.now,
        latest,
        latest_raw,
        error: error.map_or(Value::Null, Value::String),
    };
    write_cache(ctx, &check, channel);
    Some(check)
}

/// The typed `update_check` opt-out: the environment, then the active strategy's parsed value.
pub fn checks_enabled(ctx: &Ctx) -> bool {
    ctx.env.get("PACER_NO_UPDATE_CHECK").map(String::as_str) != Some("1")
        && pacer_config::settings::update_settings(&ctx.pacer_home).check
}

pub fn update_channel_is_nightly(ctx: &Ctx) -> bool {
    update_channel(ctx) == Channel::Nightly
}

/// The channel from the typed `update_channel`: nightly only when it says so.
fn update_channel(ctx: &Ctx) -> Channel {
    if pacer_config::settings::update_settings(&ctx.pacer_home).nightly {
        Channel::Nightly
    } else {
        Channel::Stable
    }
}

fn cache_path(ctx: &Ctx) -> std::path::PathBuf {
    ctx.pacer_home.join("update-check.json")
}

fn cache_document(ctx: &Ctx) -> Option<Map<String, Value>> {
    let text = fs::read(cache_path(ctx)).ok()?;
    match serde_json::from_slice::<Value>(&text).ok()? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

/// `String(value)` for the shapes a version can take: a string, or an array joined by commas
/// with null as empty. Any other element reads as text no version matches.
fn js_string(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        Value::Array(items) => items.iter().map(js_string).collect::<Vec<_>>().join(","),
        _ => "?".into(),
    }
}

/// `readUpdateCheck`: a finite `checkedAt`, a `latest` that is null or a version, and the
/// current channel (a record without one is stable).
fn read_cache(ctx: &Ctx, channel: Channel) -> Option<Check> {
    let doc = cache_document(ctx)?;
    let checked_at = doc.get("checkedAt")?.as_f64()?;
    let mut latest_raw = None;
    let latest = match doc.get("latest") {
        Some(Value::Null) => None,
        Some(Value::String(v)) if is_version(v) => Some(v.clone()),
        // `isVersion(["1.2.3"])` is a regex test on `String(array)`.
        Some(array @ Value::Array(_)) if is_version(&js_string(array)) => {
            latest_raw = Some(array.clone());
            Some(js_string(array))
        }
        _ => return None,
    };
    let same_channel = match doc.get("channel") {
        None | Some(Value::Null) => channel == Channel::Stable,
        Some(Value::String(c)) => c == channel.as_str(),
        Some(_) => false,
    };
    if !same_channel {
        return None;
    }
    Some(Check {
        checked_at,
        latest,
        latest_raw,
        error: doc.get("error").cloned().unwrap_or(Value::Null),
    })
}

/// `JSON.stringify(result) + "\n"` through a temporary file and rename; failures are ignored.
fn write_cache(ctx: &Ctx, check: &Check, channel: Channel) {
    let mut text = format!(
        "{{\"checkedAt\":{},\"latest\":{},\"current\":{},\"channel\":\"{}\"",
        js::number_text(check.checked_at),
        check
            .latest_raw
            .clone()
            .unwrap_or_else(|| check.latest.as_deref().map_or(Value::Null, Value::from)),
        Value::from(current_version()),
        channel.as_str(),
    );
    if let Value::String(error) = &check.error {
        text.push_str(&format!(",\"error\":{}", Value::from(error.as_str())));
    }
    text.push_str("}\n");
    let path = cache_path(ctx);
    let temp = path.with_file_name(format!(
        "update-check.json.{}.{:x}.tmp",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos())
    ));
    let written = fs::create_dir_all(&ctx.pacer_home)
        .and_then(|()| fs::write(&temp, text))
        .and_then(|()| fs::rename(&temp, &path));
    if written.is_err() {
        let _ = fs::remove_file(Path::new(&temp));
    }
}

fn semver(v: &str) -> Option<(&str, &str, &str, Option<&str>)> {
    let (core, build) = v.split_once('+').map_or((v, None), |(c, b)| (c, Some(b)));
    if build.is_some_and(|b| !b.split('.').all(identifier)) {
        return None;
    }
    let (numbers, pre) = match core.split_once('-') {
        Some((numbers, pre)) if pre.split('.').all(identifier) => (numbers, Some(pre)),
        Some(_) => return None,
        None => (core, None),
    };
    let mut parts = numbers.split('.');
    let (major, minor, patch) = (parts.next()?, parts.next()?, parts.next()?);
    let numeric = |n: &str| {
        !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) && (n == "0" || !n.starts_with('0'))
    };
    (parts.next().is_none() && numeric(major) && numeric(minor) && numeric(patch))
        .then_some((major, minor, patch, pre))
}

fn identifier(part: &str) -> bool {
    !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// `isNightlyVersion`: `X.Y.Z-nightly.<12 digits, no leading zero>` (`src/update/channel.ts`).
pub(crate) fn is_nightly_version(v: &str) -> bool {
    let Some((core, stamp)) = v.split_once("-nightly.") else {
        return false;
    };
    let numeric = |n: &str| {
        !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) && (n == "0" || !n.starts_with('0'))
    };
    let mut parts = core.split('.');
    let core_ok = (0..3).all(|_| parts.next().is_some_and(numeric)) && parts.next().is_none();
    core_ok
        && stamp.len() == 12
        && stamp.bytes().all(|b| b.is_ascii_digit())
        && !stamp.starts_with('0')
}

/// `isVersion`: the SEMVER pattern of `src/update/version.ts`.
pub fn is_version(v: &str) -> bool {
    semver(v).is_some()
}

/// `compareVersions` by semver precedence; build metadata does not affect ordering.
pub fn compare_versions(a: &str, b: &str) -> i32 {
    let (Some(pa), Some(pb)) = (semver(a), semver(b)) else {
        return 0;
    };
    let number = |n: &str| n.parse::<f64>().unwrap_or(f64::INFINITY);
    for (x, y) in [(pa.0, pb.0), (pa.1, pb.1), (pa.2, pb.2)] {
        let d = number(x) - number(y);
        if d != 0.0 {
            return if d > 0.0 { 1 } else { -1 };
        }
    }
    match (pa.3, pb.3) {
        (ra, rb) if ra == rb => 0,
        (None, _) => 1,
        (_, None) => -1,
        (Some(ra), Some(rb)) => {
            let (xa, xb): (Vec<_>, Vec<_>) = (ra.split('.').collect(), rb.split('.').collect());
            for i in 0..xa.len().max(xb.len()) {
                let (Some(x), Some(y)) = (xa.get(i), xb.get(i)) else {
                    return if xa.get(i).is_none() { -1 } else { 1 };
                };
                if x == y {
                    continue;
                }
                let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
                return match (digits(x), digits(y)) {
                    (true, true) => {
                        let d = number(x) - number(y);
                        if d > 0.0 {
                            1
                        } else if d < 0.0 {
                            -1
                        } else {
                            0
                        }
                    }
                    (true, false) => -1,
                    (false, true) => 1,
                    // JavaScript `<` compares UTF-16 code units; identifiers are ASCII.
                    (false, false) => {
                        if x < y {
                            -1
                        } else {
                            1
                        }
                    }
                };
            }
            0
        }
    }
}
