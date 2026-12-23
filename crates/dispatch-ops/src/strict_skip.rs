//! `strictCandidateSkip` (`src/tasks/api.ts`): whether a person's new task can be registered as
//! strict managed work, judged from stored certificates only (`strictReadiness`): it spawns no
//! `--version` and runs no probe. The launch's own check stays authoritative.
use pacer_foundation::Ctx;
use pacer_routing::enforcement::{Readiness, readiness};
use serde_json::{Value, json};
use std::path::Path;

/// `None` when some runner the task could be routed to is ready; else the `managedSkip` record
/// `{reason, detail, at}` with every miss named (`unverified` first). A store that cannot be
/// read says nothing about a runner, so the task is registered and the launch's check decides.
pub fn strict_candidate_skip(
    ctx: &Ctx,
    strategy: &Value,
    input: &Value,
    projects: &Value,
    repo: &Value,
    now: f64,
) -> Option<Value> {
    let requested = input["executor"].as_str().filter(|e| !e.is_empty());
    let kind = input.get("kind").filter(|k| !k.is_null());
    let selection = repo["key"]
        .as_str()
        .and_then(|key| pacer_lifecycle::project_selection(strategy, key, projects));
    let ids: Vec<String> = if let Some(id) = requested {
        vec![id.to_owned()]
    } else if let Some(selected) = selection.as_ref().and_then(|s| s["executors"].as_array()) {
        selected
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect()
    } else if kind.is_some() || strategy["routing"].as_array().is_none_or(Vec::is_empty) {
        pacer_engine::executors_for(strategy, kind.unwrap_or(&Value::Null))
    } else {
        strategy["routing"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|rule| rule["executors"].as_array().into_iter().flatten())
            .filter_map(Value::as_str)
            .map(|id| {
                pacer_routing::runner::resolve_runner(strategy, id)
                    .and_then(|r| r["id"].as_str())
                    .unwrap_or(id)
                    .to_owned()
            })
            .collect()
    };
    // `repo?.path ?? realpathSafe(input.brief.repo)`: a path that cannot be resolved stands as given.
    let given = input["brief"]["repo"].as_str().unwrap_or_default();
    let resolved = std::fs::canonicalize(given).ok();
    let path = repo["path"]
        .as_str()
        .or_else(|| resolved.as_deref().and_then(Path::to_str))
        .unwrap_or(given);
    let store =
        std::cell::RefCell::new(pacer_lifecycle::AdmissionState::open(&ctx.pacer_home).ok());
    let unreadable = std::cell::Cell::new(store.borrow().is_none());
    let stored = |key: &str| -> Option<(String, f64)> {
        let mut guard = store.borrow_mut();
        let Ok(db) = guard.as_mut()?.tasks.connection() else {
            unreadable.set(true);
            return None;
        };
        let read = db.query_row(
            "SELECT fingerprint, expires FROM enforcement_certificates WHERE target=?",
            [key],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, f64>(1)?)),
        );
        match read {
            Ok(row) => Some(row),
            // No probe ever ran, or none for this runner.
            Err(rusqlite::Error::QueryReturnedNoRows) => None,
            Err(e) if e.to_string().contains("no such table") => None,
            Err(_) => {
                unreadable.set(true);
                None
            }
        }
    };
    let mut misses: Vec<(&'static str, String)> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for id in ids.iter().filter(|id| seen.insert(id.as_str())) {
        // A runner held back by local state alone is not a candidate, unless it was asked for.
        if requested.is_none() && crate::guards::executor_guard(ctx, strategy, id).is_some() {
            continue;
        }
        match readiness(ctx, strategy, id, Path::new(path), &stored) {
            Readiness::Ready => return None,
            Readiness::Missed { code, detail } => misses.push((code, format!("{id}: {detail}"))),
        }
    }
    if unreadable.get() {
        return None;
    }
    const ORDER: [&str; 4] = ["unverified", "interactive", "unsupported", "unavailable"];
    misses.sort_by_key(|(code, _)| ORDER.iter().position(|c| c == code));
    let (reason, detail) = match misses.first() {
        Some((code, _)) => (
            *code,
            misses
                .iter()
                .map(|m| m.1.as_str())
                .collect::<Vec<_>>()
                .join("; "),
        ),
        None => ("unavailable", "No executor is available".to_owned()),
    };
    Some(json!({"reason": reason, "detail": detail, "at": now}))
}
