//! Finding plugin folders and validating their manifests, strictly.
//!
//! Every folder under `$PACER_HOME/plugins` is one row: a parsed manifest or the one
//! reason it was refused. Nothing in a refused folder is run.
//!
//! The load decision follows the TypeScript registry (`registry.ts`, folder discovery), in its
//! order: the manifest schema, the manifest id against the folder, the folder name, the entry,
//! the extension points outside plugins may not serve (assistant, then hostRunner and
//! remoteCaller), and last the host range. Every other point and capability the protocol names
//! loads, as there. What a loaded plugin may then reach is the broker's decision (`session.rs`).

use crate::guard;
use pacer_plugin_host::{ManifestError, ParsedManifest, host_range_accepts, parse_manifest};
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
const ENTRY_REFUSAL: &str = "entry must be a relative path inside the plugin folder";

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

/// The schema's issues for capability names it does not know, worded as Zod words them
/// (`<path>: <message>`, joined by "; ").
fn unknown_capability_names(raw: &Value) -> Option<String> {
    let allowed = CAPABILITY_NAMES
        .iter()
        .map(|name| format!("\"{name}\""))
        .collect::<Vec<_>>()
        .join("|");
    let issues: Vec<String> = raw
        .get("capabilities")?
        .as_array()?
        .iter()
        .enumerate()
        .filter_map(|(index, item)| {
            let name = item.get("name")?.as_str()?;
            (!CAPABILITY_NAMES.contains(&name)).then(|| {
                format!("capabilities.{index}.name: Invalid option: expected one of {allowed}")
            })
        })
        .collect();
    (!issues.is_empty()).then(|| issues.join("; "))
}

/// Node's `path.normalize(entry).startsWith("..")`, lexically.
fn escapes_folder(entry: &str) -> bool {
    let mut kept: Vec<&str> = Vec::new();
    for part in entry.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if kept.last().is_some_and(|last| *last != "..") {
                    kept.pop();
                } else {
                    kept.push("..");
                }
            }
            other => kept.push(other),
        }
    }
    kept.join("/").starts_with("..")
}

fn entry_refusal(raw: &Value) -> Option<&'static str> {
    match raw.get("entry").and_then(Value::as_str) {
        Some(entry) if !entry.is_empty() && !entry.starts_with('/') && !escapes_folder(entry) => {
            None
        }
        _ => Some(ENTRY_REFUSAL),
    }
}

/// Validate the manifest of the folder `dir` named `id`, and resolve its entry.
pub fn load(dir: &Path, id: &str) -> Result<Loaded, String> {
    guard::check_dir(dir)?;
    let bytes = guard::read_checked(&dir.join(guard::MANIFEST_FILE), guard::MAX_MANIFEST_BYTES)
        .map_err(|e| format!("invalid plugin manifest: {e}"))?;
    let raw: Value = serde_json::from_slice(&bytes)
        .map_err(|e| format!("invalid plugin manifest: not JSON ({e})"))?;
    let Some(manifest_id) = raw.get("id").and_then(Value::as_str) else {
        return Err("invalid plugin manifest: id is required".into());
    };
    if let Some(issues) = unknown_capability_names(&raw) {
        return Err(issues);
    }
    // The host range is judged last, so a manifest this host cannot serve still meets the
    // checks before it; `parse_manifest` reports it only after everything else passed.
    let manifest = match parse_manifest(raw.clone()) {
        Ok(manifest) => Some(manifest),
        Err(ManifestError::IncompatibleHost) => None,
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
        .ok_or_else(|| ENTRY_REFUSAL.to_owned())?;
    let entry = guard::resolve_entry(dir, entry)?;
    Ok(Loaded { manifest, entry })
}

/// Every folder under `<pacer_home>/plugins`, in name order. A missing folder is none;
/// a plugins folder that is itself unsafe is an error (nothing under it can be trusted).
pub fn scan(pacer_home: &Path) -> Result<Vec<Found>, String> {
    let root = guard::plugins_root(pacer_home);
    let listing = match fs::read_dir(&root) {
        Ok(listing) => listing,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("the plugins folder cannot be read: {e}")),
    };
    guard::check_dir(&root).map_err(|e| format!("the plugins folder is unsafe: {e}"))?;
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
        let printable =
            (1..=64).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_graphic());
        if !printable {
            continue;
        }
        let outcome = load(&dir, &name);
        found.push(Found {
            id: name,
            dir,
            outcome,
        });
    }
    Ok(found)
}

/// One folder by id (no scan of the others).
pub fn find(pacer_home: &Path, id: &str) -> Option<Found> {
    if !guard::valid_id(id) {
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
