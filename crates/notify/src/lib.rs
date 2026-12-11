//! Attention persistence and one notification pass for a serial pump.
use pacer_events::notifier::{self, Notifier};
use pacer_foundation::{
    Ctx, fsutil,
    lock::{LockOptions, with_lock},
};
use pacer_lifecycle::attention::{self, Item, Prune};
use serde_json::{Value, json};
use std::{io, sync::Arc};

/// Apply the full derived item set and persist dismissals and snoozes.
pub fn apply_attention(ctx: &Ctx, items: &[Value]) -> io::Result<Vec<Value>> {
    let path = ctx.pacer_home.join("state/attention.json");
    with_lock(ctx, "attention", LockOptions::default(), || {
        let mut store: Value = fsutil::read_json(&path).unwrap_or_else(|| json!({}));
        let before = store.clone();
        let visible = attention::apply(
            &mut store,
            items.iter().map(Item::from_value).collect(),
            ctx.now,
            Prune::All,
        );
        if before != store {
            fsutil::write_json_atomic(&path, &store)?;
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
    items: &[Value],
    events: &[Value],
    notifier: &Arc<dyn Notifier>,
) -> io::Result<Vec<Value>> {
    let path = ctx.pacer_home.join("state/notified.json");
    if let Ok(bytes) = std::fs::read(&path)
        && serde_json::from_slice::<Value>(&bytes).is_err()
    {
        eprintln!("pacer: invalid notification ledger; starting a new ledger");
    }
    let visible = apply_attention(ctx, items)?;
    Ok(notifier::dispatch(ctx, &visible, events, notifier, || {}))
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
        fsutil::write_json_atomic(&path, &store)?;
        Ok(result)
    })
    .map_err(io::Error::other)?
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use pacer_events::RecordingNotifier;
    use std::collections::HashMap;
    fn context(dir: &std::path::Path, now: f64) -> Ctx {
        Ctx::with(dir.into(), dir.join("pacer"), HashMap::new(), now)
    }
    fn item() -> Value {
        json!({"id":"question:t1","kind":"question","taskId":"t1","title":"Task","detail":"Input needed","severity":"blocked","notify":"important","since":10,"raisedAt":10,"actions":[]})
    }
    #[test]
    fn tick_sends_once_and_recovers_corrupt_ledger() {
        let dir = tempfile::tempdir().unwrap();
        let mut ctx = context(dir.path(), 1000.0);
        std::fs::create_dir_all(ctx.pacer_home.join("state")).unwrap();
        std::fs::write(ctx.pacer_home.join("state/notified.json"), b"bad").unwrap();
        let recording = Arc::new(RecordingNotifier::new());
        let notifier: Arc<dyn Notifier> = recording.clone();
        decide_and_notify(&ctx, &[item()], &[], &notifier).unwrap();
        ctx.now += 100.0;
        decide_and_notify(&ctx, &[item()], &[], &notifier).unwrap();
        assert_eq!(recording.messages().len(), 1);
        let ledger: Value = fsutil::read_json(&ctx.pacer_home.join("state/notified.json")).unwrap();
        assert_eq!(ledger["question:t1:1000"].as_f64(), Some(1000.0));
    }
    #[test]
    fn snooze_persists_and_expires() {
        let dir = tempfile::tempdir().unwrap();
        let mut ctx = context(dir.path(), 1000.0);
        let visible = apply_attention(&ctx, &[item()]).unwrap();
        change_attention(&ctx, &visible, "question:t1", Some("1h")).unwrap();
        ctx.now += 59.0 * 60.0;
        assert!(apply_attention(&ctx, &[item()]).unwrap().is_empty());
        ctx.now += 120.0;
        assert_eq!(apply_attention(&ctx, &[item()]).unwrap().len(), 1);
    }
}
