//! `PluginRegistry.find` / `findAll` (`src/plugins/registry.ts`, S2).

use crate::public::Entry;
use pacer_js_json::js_semantics::locale_compare;
use serde_json::Value;

const ENABLED: &[&str] = &["idle", "starting", "ready"];

/// Enabled entries contributing `point`, bundled first, then lexicographic id order.
pub fn find(entries: &[Entry], point: &str, predicate: impl Fn(&Value) -> bool) -> Option<String> {
    let mut candidates: Vec<_> = entries
        .iter()
        .filter(|entry| {
            ENABLED.contains(&entry.state.as_str())
                && entry.manifest.is_some()
                && entry
                    .manifest()
                    .get("contributes")
                    .and_then(|c| c.get(point))
                    .is_some()
        })
        .collect();
    candidates.sort_by(|a, b| {
        b.bundled
            .cmp(&a.bundled)
            .then_with(|| locale_compare(&a.id, &b.id))
    });
    candidates
        .into_iter()
        .find(|entry| {
            predicate(
                entry
                    .manifest()
                    .get("contributes")
                    .and_then(|c| c.get(point))
                    .unwrap_or(&Value::Null),
            )
        })
        .map(|e| e.id.clone())
}

/// Enabled entries contributing `point` that match; ids sorted by UTF-16 code unit order.
pub fn find_all(entries: &[Entry], point: &str, predicate: impl Fn(&Value) -> bool) -> Vec<String> {
    let mut ids: Vec<String> = entries
        .iter()
        .filter(|entry| {
            ENABLED.contains(&entry.state.as_str())
                && entry.manifest.is_some()
                && entry
                    .manifest()
                    .get("contributes")
                    .and_then(|c| c.get(point))
                    .is_some()
                && predicate(
                    entry
                        .manifest()
                        .get("contributes")
                        .and_then(|c| c.get(point))
                        .unwrap_or(&Value::Null),
                )
        })
        .map(|e| e.id.clone())
        .collect();
    ids.sort_by(|a, b| locale_compare(a, b));
    ids
}
