//! Attention persistence and one notification pass for a serial pump.
//!
//! S1.15 integration precondition: exactly one notification tick may be in flight
//! per PACER_HOME, across threads and processes. The runtime home lease and serial
//! scheduler must enforce this, including while fallback delivery runs outside
//! the store locks. Attention and ledger locks alone do not prevent two ticks
//! selecting the same fallback candidate before either records delivery.
//!
//! Visibility selection occurs inside the attention transaction. A dismissal or
//! snooze committed before selection suppresses the item. Once selection has
//! returned, a later dismissal/snooze does not cancel that captured delivery.
//! Callers that need cancellation must order the mutation before the next tick.
use pacer_events::notifier::{self, Notifier};
use pacer_foundation::{
    Ctx, fsutil,
    lock::{LockOptions, with_lock},
};
use pacer_lifecycle::attention::{self, Item, Prune};
use pacer_read_model::attention::Facts;
use serde_json::{Value, json};
use std::{io, sync::Arc};

/// Apply the full derived item set and persist dismissals and snoozes.
pub fn apply_attention(ctx: &Ctx, items: &[Value]) -> io::Result<Vec<Value>> {
    apply_scoped(ctx, items, None)
}

fn apply_scoped(ctx: &Ctx, items: &[Value], facts: Option<&Facts>) -> io::Result<Vec<Value>> {
    let path = ctx.pacer_home.join("state/attention.json");
    with_lock(ctx, "attention", LockOptions::default(), || {
        let mut store: Value = fsutil::read_json(&path).unwrap_or_else(|| json!({}));
        let before = store.clone();
        if let Some(facts) = facts {
            let ids: std::collections::HashSet<_> =
                items.iter().filter_map(|i| i["id"].as_str()).collect();
            if let Some(entries) = store.as_object_mut() {
                entries.retain(|id, _| !facts.covers(id) || ids.contains(id.as_str()));
            }
        }
        let uncovered = std::collections::HashSet::new();
        let visible = attention::apply(
            &mut store,
            items.iter().map(Item::from_value).collect(),
            ctx.now,
            if facts.is_some() {
                Prune::Covered(&uncovered)
            } else {
                Prune::All
            },
        );
        if before != store {
            fsutil::write_private(&path, pacer_js_json::stringify(&store).as_bytes())?;
        }
        visible
            .iter()
            .map(serde_json::to_value)
            .collect::<Result<Vec<_>, _>>()
            .map_err(io::Error::other)
    })
    .map_err(io::Error::other)?
}

/// Derive visibility, deliver eligible candidates, and record successful deliveries.
/// The pump must call this serially for each home, as required by the event dispatcher.
pub fn decide_and_notify(
    ctx: &Ctx,
    facts: &Facts,
    events: &[Value],
    notifier: &Arc<dyn Notifier>,
) -> io::Result<Vec<Value>> {
    decide_and_notify_with_diagnostic(ctx, facts, events, notifier, |line| eprintln!("{line}"))
}

/// Same tick with an injected recovery logger (no process-global log capture).
pub fn decide_and_notify_with_diagnostic(
    ctx: &Ctx,
    facts: &Facts,
    events: &[Value],
    notifier: &Arc<dyn Notifier>,
    diagnostic: impl Fn(&str),
) -> io::Result<Vec<Value>> {
    let items = facts.derive(ctx.now);
    let visible = apply_scoped(ctx, &items, Some(facts))?;
    notifier::dispatch_with_diagnostic(ctx, &visible, events, notifier, || {}, diagnostic)
}

/// Dismiss or snooze a currently visible item using the shared attention rules.
pub fn change_attention(
    ctx: &Ctx,
    items: &[Value],
    id: &str,
    duration: Option<&str>,
) -> io::Result<Value> {
    let path = ctx.pacer_home.join("state/attention.json");
    with_lock(ctx, "attention", LockOptions::default(), || {
        let mut store: Value = fsutil::read_json(&path).unwrap_or_else(|| json!({}));
        let items: Vec<Item> = items.iter().map(Item::from_value).collect();
        let result = match duration {
            Some(duration) => attention::snooze(&mut store, id, duration, &items, ctx.now),
            None => attention::dismiss(&mut store, id, &items, ctx.now),
        }
        .map_err(|e| io::Error::other(format!("{e:?}")))?;
        fsutil::write_private(&path, pacer_js_json::stringify(&store).as_bytes())?;
        Ok(result)
    })
    .map_err(io::Error::other)?
}

#[cfg(test)]
mod tests;
