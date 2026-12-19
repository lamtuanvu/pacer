//! Finding plugin folders and validating their manifests, strictly.
//!
//! Every folder under `$PACER_HOME/plugins` is one row: a parsed manifest or the one
//! reason it was refused. Nothing in a refused folder is run.
//!
//! Extension points and capabilities this build does not serve (decision B1, ADR 0037 X2)
//! are refused here, at load, with `not supported in this build: <name>`. The protocol
//! schema is not changed; a manifest valid under 1.13.0 is simply not accepted for them.

use crate::guard;
use pacer_plugin_host::{ParsedManifest, host_range_accepts, parse_manifest};
use pacer_plugin_protocol::VERSION;
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
};

/// Extension points an outside plugin cannot provide: pacer's own adapters, drivers and
/// the assistant replace them.
pub const UNSUPPORTED_POINTS: &[&str] = &[
    "executor",
    "hostRunner",
    "remoteCaller",
    "agentSession",
    "endpoint",
    "assistant",
    "diagnostic",
];

/// Capabilities removed for outside plugins (brokered by compiled-in code or gone), and
/// those no broker serves: `identity.sign` and `entitlement.report` (the machine's own),
/// `net.p2p` (except for a plugin that contributes `pairing`, whose manifest must declare it:
/// there it is declarative, as in the TypeScript host, and has no host methods, so a
/// `capability.net.p2p.*` request is still denied). `fs.tree` and `usage.state` are served since
/// S2.14.
/// `tasks.read` and `events.subscribe` belong to policy plugins (S2.13) and are denied by
/// the broker until then. Refusing at load beats a plugin that starts and fails later.
pub const UNSUPPORTED_CAPABILITIES: &[&str] = &[
    "run",
    "remote",
    "worktree",
    "orca",
    "duplex",
    "hosts",
    "bundle",
    "assistant.tool",
    "identity.sign",
    "entitlement.report",
    "net.p2p",
];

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

fn refuse_unsupported(raw: &Value) -> Result<(), String> {
    if let Some(points) = raw.get("contributes").and_then(Value::as_object) {
        for point in UNSUPPORTED_POINTS {
            if points.contains_key(*point) {
                return Err(format!("not supported in this build: {point}"));
            }
        }
    }
    let pairing = raw
        .get("contributes")
        .and_then(Value::as_object)
        .is_some_and(|points| points.contains_key("pairing"));
    for capability in raw
        .get("capabilities")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let name = capability.get("name").and_then(Value::as_str).unwrap_or("");
        if UNSUPPORTED_CAPABILITIES.contains(&name) && !(pairing && name == "net.p2p") {
            return Err(format!("not supported in this build: capability {name}"));
        }
    }
    Ok(())
}

/// Validate the manifest of the folder `dir` named `id`, and resolve its entry.
pub fn load(dir: &Path, id: &str) -> Result<Loaded, String> {
    if !guard::valid_id(id) {
        return Err(format!("invalid folder name {id}"));
    }
    guard::check_dir(dir)?;
    let bytes = guard::read_checked(&dir.join(guard::MANIFEST_FILE), guard::MAX_MANIFEST_BYTES)
        .map_err(|e| format!("invalid plugin manifest: {e}"))?;
    let raw: Value = serde_json::from_slice(&bytes)
        .map_err(|e| format!("invalid plugin manifest: not JSON ({e})"))?;
    // A manifest naming another id could shadow a plugin folder it does not live in.
    match raw.get("id").and_then(Value::as_str) {
        Some(manifest_id) if manifest_id == id => {}
        Some(manifest_id) => {
            return Err(format!(
                "manifest id {manifest_id} does not match folder {id}"
            ));
        }
        None => return Err("invalid plugin manifest: id is required".into()),
    }
    refuse_unsupported(&raw)?;
    let manifest = parse_manifest(raw).map_err(|e| e.to_string())?;
    if !host_range_accepts(&manifest.host, VERSION) {
        return Err(format!(
            "needs host {}; this pacer serves {VERSION}",
            *manifest.host
        ));
    }
    let entry = manifest
        .entry
        .as_ref()
        .map(|e| e.as_str())
        .ok_or_else(|| "entry must be a relative path inside the plugin folder".to_owned())?;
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
