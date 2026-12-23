//! Finding plugin folders and validating their manifests, strictly.
//!
//! Every folder under `$PACER_HOME/plugins` is one row: a parsed manifest or the one
//! reason it was refused. Nothing in a refused folder is run. A bundled plugin's id belongs to
//! the bundle: a folder of that name is never read, by [`scan`] or by [`find`].
//!
//! The load decision follows the TypeScript registry (`registry.ts`, folder discovery), in its
//! order: the manifest schema, the manifest id against the folder, the folder name, the entry,
//! the extension points outside plugins may not serve (assistant, then hostRunner and
//! remoteCaller), and last the host range. Every other point and capability the protocol names
//! loads, as there. What a loaded plugin may then reach is the broker's decision (`session.rs`).

use crate::guard;
use pacer_plugin_host::{
    ManifestError, ParsedManifest, host_range_accepts, is_version, parse_manifest,
};
use pacer_plugin_ops::bundled::is_bundled;
use pacer_plugin_protocol::VERSION;
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
};

/// The capability names the manifest schema accepts (`CAPABILITIES` in the protocol package, in
/// its order). Any other name is refused with the schema's own text, so `run`, `remote`,
/// `duplex` and `bundle` (gone from protocol 1.x) read as they do in TypeScript.
const CAPABILITY_NAMES: &[&str] = &[
    "tasks.read",
    "events.subscribe",
    "process.spawn",
    "fs.read",
    "net.http",
    "secrets.resolve",
    "config.get",
    "entitlement.report",
    "log",
    "identity.sign",
    "net.p2p",
    "fs.write",
    "worktree",
    "usage.state",
    "hosts",
    "orca",
    "assistant.tool",
    "fs.tree",
    "canvas.projects",
];

const ASSISTANT_REFUSAL: &str = "only bundled plugins may serve the assistant extension point until installed plugins are sandboxed";
const SSH_REFUSAL: &str = "only the bundled pacer-ssh and pacer-remote-caller plugins may serve the hostRunner and remoteCaller extension points";

/// One plugin folder.
#[derive(Debug)]
pub struct Found {
    pub id: String,
    pub dir: PathBuf,
    pub outcome: Result<Loaded, String>,
}

/// A manifest that passed every check, and the resolved entry it names.
#[derive(Debug, Clone)]
pub struct Loaded {
    pub manifest: ParsedManifest,
    pub entry: PathBuf,
}

fn kind(value: Option<&Value>) -> &'static str {
    match value {
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Number(_)) => "number",
        Some(Value::String(_)) => "string",
        Some(Value::Array(_)) => "array",
        Some(Value::Object(_)) => "object",
    }
}

fn digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

/// `^(\^|~|>=)?\d+(\.\d+){0,2}$|^\*$` (the schema's `SEMVER_RANGE`).
fn is_range(text: &str) -> bool {
    if text == "*" {
        return true;
    }
    let body = text
        .strip_prefix(">=")
        .or_else(|| text.strip_prefix('^'))
        .or_else(|| text.strip_prefix('~'))
        .unwrap_or(text);
    let parts: Vec<&str> = body.split('.').collect();
    (1..=3).contains(&parts.len()) && parts.iter().all(|p| digits(p))
}

/// The schema issues for the fields it checks first, in its order (`id`, `version`, `publisher`,
/// `host`, each capability's `name`, then `entry`), worded as Zod words them and joined by "; " as the
/// TS registry shows them. Deeper schema errors keep `parse_manifest`'s wording.
fn schema_issues(raw: &Value) -> Vec<String> {
    if !raw.is_object() {
        return vec![format!(
            "manifest: Invalid input: expected object, received {}",
            kind(Some(raw))
        )];
    }
    let mut issues = Vec::new();
    let text = |field: &str| raw.get(field).and_then(Value::as_str);
    let missing = |field: &str, issues: &mut Vec<String>| {
        if text(field).is_none() {
            issues.push(format!(
                "{field}: Invalid input: expected string, received {}",
                kind(raw.get(field))
            ));
        }
    };
    missing("id", &mut issues);
    if let Some(id) = text("id") {
        if !crate::signing::valid_purpose(id) {
            issues.push("id: id is 2-64 lowercase letters, digits and hyphens".into());
        }
        if id == "pacer" {
            issues.push("id: plugin id pacer is reserved".into());
        }
    }
    missing("version", &mut issues);
    if text("version").is_some_and(|v| !is_version(v)) {
        issues.push("version: version is semver (MAJOR.MINOR.PATCH)".into());
    }
    missing("publisher", &mut issues);
    if let Some(publisher) = text("publisher") {
        // Zod counts code points, not UTF-16 units.
        let length = publisher.chars().count();
        if length < 1 {
            issues.push("publisher: Too small: expected string to have >=1 characters".into());
        }
        if length > 128 {
            issues.push("publisher: Too big: expected string to have <=128 characters".into());
        }
    }
    missing("host", &mut issues);
    if text("host").is_some_and(|h| !is_range(h)) {
        issues.push("host: host is a semver range such as ^1 or ^1.2.0".into());
    }
    let allowed = CAPABILITY_NAMES
        .iter()
        .map(|name| format!("\"{name}\""))
        .collect::<Vec<_>>()
        .join("|");
    match raw.get("capabilities") {
        None => {}
        Some(Value::Array(items)) => {
            for (index, item) in items.iter().enumerate() {
                if !item.is_object() {
                    issues.push(format!(
                        "capabilities.{index}: Invalid input: expected object, received {}",
                        kind(Some(item))
                    ));
                } else if !item["name"]
                    .as_str()
                    .is_some_and(|name| CAPABILITY_NAMES.contains(&name))
                {
                    issues.push(format!(
                        "capabilities.{index}.name: Invalid option: expected one of {allowed}"
                    ));
                }
            }
        }
        other => issues.push(format!(
            "capabilities: Invalid input: expected array, received {}",
            kind(other)
        )),
    }
    match raw.get("entry") {
        None => {}
        Some(Value::String(entry)) => {
            if entry.is_empty() {
                issues.push("entry: Too small: expected string to have >=1 characters".into());
            }
        }
        other => issues.push(format!(
            "entry: Invalid input: expected string, received {}",
            kind(other)
        )),
    }
    issues
}

/// TypeScript's entry rule: `!entry || isAbsolute(entry) || normalize(entry).startsWith("..")`.
fn entry_refusal(raw: &Value) -> Option<&'static str> {
    match raw.get("entry").and_then(Value::as_str) {
        Some(entry)
            if !entry.is_empty()
                && !entry.starts_with('/')
                && !guard::normalize(entry).starts_with("..") =>
        {
            None
        }
        _ => Some(guard::ENTRY_REFUSAL),
    }
}

/// Validate the manifest of the folder `dir` named `id`, and resolve its entry.
pub fn load(dir: &Path, id: &str) -> Result<Loaded, String> {
    guard::check_dir(dir)?;
    let bytes = guard::read_checked(&dir.join(guard::MANIFEST_FILE), guard::MAX_MANIFEST_BYTES)
        .map_err(|e| format!("invalid plugin manifest: {e}"))?;
    let raw: Value = serde_json::from_slice(&bytes)
        .map_err(|e| format!("invalid plugin manifest: not JSON ({e})"))?;
    let issues = schema_issues(&raw);
    if !issues.is_empty() {
        return Err(issues.join("; "));
    }
    let manifest_id = raw.get("id").and_then(Value::as_str).unwrap_or_default();
    // The host range is judged last, so a manifest this host cannot serve still meets the
    // checks before it; `parse_manifest` reports it only after everything else passed.
    let manifest = match parse_manifest(raw.clone()) {
        Ok(manifest) => Some(manifest),
        Err(ManifestError::IncompatibleHost(_)) => None,
        Err(error) => return Err(error.to_string()),
    };
    // A manifest naming another id could shadow a plugin folder it does not live in.
    if manifest_id != id {
        return Err(format!(
            "manifest id {manifest_id} does not match folder {id}"
        ));
    }
    if !guard::valid_id(id) {
        return Err(format!("invalid folder name {id}"));
    }
    if let Some(refusal) = entry_refusal(&raw) {
        return Err(refusal.into());
    }
    let points = raw.get("contributes").and_then(Value::as_object);
    let serves = |point: &str| points.is_some_and(|points| points.contains_key(point));
    if serves("assistant") {
        return Err(ASSISTANT_REFUSAL.into());
    }
    if serves("hostRunner") || serves("remoteCaller") {
        return Err(SSH_REFUSAL.into());
    }
    let host = raw.get("host").and_then(Value::as_str).unwrap_or_default();
    let manifest = match manifest {
        Some(manifest) if host_range_accepts(&manifest.host, VERSION) => manifest,
        _ => return Err(format!("needs host {host}; this pacer serves {VERSION}")),
    };
    let entry = manifest
        .entry
        .as_ref()
        .map(|e| e.as_str())
        .ok_or_else(|| guard::ENTRY_REFUSAL.to_owned())?;
    let entry = guard::resolve_entry(dir, entry)?;
    Ok(Loaded { manifest, entry })
}

/// The plugins folder's listing, `None` when it is missing. A folder that is itself unsafe is an
/// error: nothing under it can be trusted.
pub(crate) fn list_root(pacer_home: &Path) -> Result<Option<fs::ReadDir>, String> {
    let root = guard::plugins_root(pacer_home);
    let listing = match fs::read_dir(&root) {
        Ok(listing) => listing,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("the plugins folder cannot be read: {e}")),
    };
    guard::check_dir(&root).map_err(|e| format!("the plugins folder is unsafe: {e}"))?;
    Ok(Some(listing))
}

/// Every folder under `<pacer_home>/plugins`, in name order ([`list_root`]'s rules).
pub fn scan(pacer_home: &Path) -> Result<Vec<Found>, String> {
    let root = guard::plugins_root(pacer_home);
    let Some(listing) = list_root(pacer_home)? else {
        return Ok(Vec::new());
    };
    let mut names: Vec<String> = listing
        .filter_map(Result::ok)
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| !n.starts_with('.'))
        .collect();
    names.sort();
    let mut found = Vec::new();
    for name in names {
        let dir = root.join(&name);
        // Files and links beside the folders are not plugins; a link named like one is.
        let is_folder = fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir() || m.is_symlink());
        if !is_folder {
            continue;
        }
        // Any other name is a row with the reason it is refused, as in TypeScript. One with a
        // control character stays out: the row is printed on terminals.
        if name.chars().any(char::is_control) {
            continue;
        }
        // One canonical public id belongs to the bundle: the folder is not even read.
        let outcome = if is_bundled(&name) {
            Err(format!(
                "installed folder shadows the bundled plugin {name}"
            ))
        } else {
            load(&dir, &name)
        };
        found.push(Found {
            id: name,
            dir,
            outcome,
        });
    }
    Ok(found)
}

/// One folder by id (no scan of the others). A bundled plugin's id names no folder.
pub fn find(pacer_home: &Path, id: &str) -> Option<Found> {
    if !guard::valid_id(id) || is_bundled(id) {
        return None;
    }
    let dir = guard::plugins_root(pacer_home).join(id);
    fs::symlink_metadata(&dir).ok()?;
    if let Err(e) = guard::check_dir(&guard::plugins_root(pacer_home)) {
        return Some(Found {
            id: id.to_owned(),
            dir,
            outcome: Err(format!("the plugins folder is unsafe: {e}")),
        });
    }
    let outcome = load(&dir, id);
    Some(Found {
        id: id.to_owned(),
        dir,
        outcome,
    })
}
