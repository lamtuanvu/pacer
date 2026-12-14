//! The plugins whose tools planner sessions may use. TypeScript (`src/plugins/tool-consent.ts`) records
//! the person's choice; removing a plugin here must forget it, whether or not Core is running.
use pacer_foundation::{Ctx, api::CoreError};
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// Plugin ids the person opted in for planner sessions. A missing or unreadable file, and
/// any entry that is not a plugin id, means none.
pub fn planner_plugins(ctx: &Ctx) -> BTreeSet<String> {
    let Ok(bytes) = std::fs::read(ctx.pacer_home.join("plugin-tools.json")) else {
        return BTreeSet::new();
    };
    let stored: Value = serde_json::from_slice(&bytes).unwrap_or_default();
    stored["planner"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|id| {
            id.len() >= 2
                && id.len() <= 64
                && id.as_bytes()[0].is_ascii_alphanumeric()
                && id
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
        .map(str::to_owned)
        .collect()
}

/// Opt a plugin in (or out) for planner sessions. Only the person may call this (the
/// operation checks), and it has its own file because a planner can save strategies.
#[allow(clippy::result_large_err)]
pub fn set_planner(ctx: &Ctx, id: &str, allow: bool) -> Result<(), CoreError> {
    crate::private::locked(ctx, "plugin-tools", |ctx| {
        let mut ids = planner_plugins(ctx);
        if ids.contains(id) == allow {
            return Ok(());
        }
        if allow {
            ids.insert(id.to_owned());
        } else {
            ids.remove(id);
        }
        let ids: Vec<&String> = ids.iter().collect();
        let text = format!("{}\n", json!({"v": 1, "planner": ids}));
        crate::private::write_shared(&ctx.pacer_home.join("plugin-tools.json"), text.as_bytes())
    })
}

#[allow(clippy::result_large_err)] // Matches the operation boundary CoreError ABI.
pub(crate) fn forget(ctx: &Ctx, id: &str) -> Result<(), CoreError> {
    crate::private::locked(ctx, "plugin-tools", |ctx| {
        let path = ctx.pacer_home.join("plugin-tools.json");
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(crate::private::internal(e)),
        };
        // A file nobody can read allows no plugin, so there is nothing to forget in it.
        let stored: Value = serde_json::from_slice(&bytes).unwrap_or_default();
        let mut ids: Vec<&str> = stored["planner"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        if !ids.contains(&id) {
            return Ok(());
        }
        ids.retain(|other| *other != id);
        ids.sort_unstable();
        let text = format!("{}\n", json!({"v": 1, "planner": ids}));
        crate::private::write_shared(&path, text.as_bytes())
    })
}
