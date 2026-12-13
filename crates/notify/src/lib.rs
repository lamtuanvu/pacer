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
    snapshot: &Value,
    events: &[Value],
    notifier: &Arc<dyn Notifier>,
) -> io::Result<Vec<Value>> {
    decide_and_notify_with_diagnostic(ctx, snapshot, events, notifier, |line| eprintln!("{line}"))
}

/// Same tick with an injected recovery logger (no process-global log capture).
pub fn decide_and_notify_with_diagnostic(
    ctx: &Ctx,
    snapshot: &Value,
    events: &[Value],
    notifier: &Arc<dyn Notifier>,
    diagnostic: impl Fn(&str),
) -> io::Result<Vec<Value>> {
    let items = pacer_read_model::attention::from_snapshot(snapshot, ctx.now);
    let visible = apply_attention(ctx, &items)?;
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
    fn snapshot() -> Value {
        json!({"tasks":[{"id":"t1","state":"needs_input","source":"ui","title":"Task","goal":"Task","updatedAt":10,"question":{"text":"Input needed","at":10}}],"attention":[]})
    }
    #[test]
    fn tick_sends_once_and_recovers_corrupt_ledger() {
        let dir = tempfile::tempdir().unwrap();
        let mut ctx = context(dir.path(), 1000.0);
        std::fs::create_dir_all(ctx.pacer_home.join("state")).unwrap();
        std::fs::write(ctx.pacer_home.join("state/notified.json"), b"bad").unwrap();
        let recording = Arc::new(RecordingNotifier::new());
        let notifier: Arc<dyn Notifier> = recording.clone();
        decide_and_notify(&ctx, &snapshot(), &[], &notifier).unwrap();
        ctx.now += 100.0;
        decide_and_notify(&ctx, &snapshot(), &[], &notifier).unwrap();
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
    #[test]
    fn cooldown_covers_a_new_generation_of_the_same_item() {
        let dir = tempfile::tempdir().unwrap();
        let mut ctx = context(dir.path(), 1000.0);
        let recording = Arc::new(RecordingNotifier::new());
        let notifier: Arc<dyn Notifier> = recording.clone();
        decide_and_notify(&ctx, &snapshot(), &[], &notifier).unwrap();
        apply_attention(&ctx, &[]).unwrap();
        ctx.now = 2799.0;
        decide_and_notify(&ctx, &snapshot(), &[], &notifier).unwrap();
        assert_eq!(recording.messages().len(), 1);
        ctx.now = 2800.0;
        decide_and_notify(&ctx, &snapshot(), &[], &notifier).unwrap();
        assert_eq!(recording.messages().len(), 2);
    }

    #[test]
    fn ledger_write_errors_are_returned_and_not_acknowledged() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = context(dir.path(), 1000.0);
        std::fs::create_dir_all(ctx.pacer_home.join("state/notified.json")).unwrap();
        let notifier: Arc<dyn Notifier> = Arc::new(RecordingNotifier::new());
        let acknowledged = std::cell::Cell::new(false);
        assert!(
            notifier::dispatch_checked(&ctx, &[item()], &[], &notifier, || acknowledged.set(true))
                .is_err()
        );
        assert!(!acknowledged.get());
    }

    #[test]
    fn malformed_ledger_is_replaced_and_logged_once_under_lock() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = context(dir.path(), 1000.0);
        let path = ctx.pacer_home.join("state/notified.json");
        fsutil::write_private(&path, b"bad").unwrap();
        let logs = std::cell::RefCell::new(Vec::new());
        let notifier: Arc<dyn Notifier> = Arc::new(RecordingNotifier::new());
        for _ in 0..2 {
            notifier::dispatch_with_diagnostic(
                &ctx,
                &[item()],
                &[],
                &notifier,
                || {},
                |line| {
                    assert!(ctx.pacer_home.join("orca/notifications.lock").exists());
                    assert_eq!(std::fs::read(&path).unwrap(), b"{}");
                    logs.borrow_mut().push(line.to_owned());
                },
            )
            .unwrap();
        }
        assert_eq!(logs.borrow().len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn stores_replace_permissive_files_with_private_atomic_documents() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let ctx = context(dir.path(), 1000.0);
        let state = ctx.pacer_home.join("state");
        std::fs::create_dir_all(&state).unwrap();
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o755)).unwrap();
        for name in ["attention.json", "notified.json"] {
            std::fs::write(state.join(name), b"{}").unwrap();
            std::fs::set_permissions(state.join(name), std::fs::Permissions::from_mode(0o644))
                .unwrap();
        }
        let notifier: Arc<dyn Notifier> = Arc::new(RecordingNotifier::new());
        decide_and_notify(&ctx, &snapshot(), &[], &notifier).unwrap();
        for name in ["attention.json", "notified.json"] {
            assert_eq!(
                std::fs::metadata(state.join(name))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        assert_eq!(
            std::fs::metadata(&state).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(std::fs::read_dir(&state).unwrap().count(), 2);
        assert_eq!(
            std::fs::read(state.join("notified.json")).unwrap(),
            br#"{"question:t1:1000":1000}"#
        );
    }
    #[test]
    fn a_delivery_that_cannot_be_persisted_returns_error() {
        struct BreakLedger;
        impl Notifier for BreakLedger {
            fn deliver(&self, ctx: &Ctx, _: &notifier::Message) -> Result<bool, String> {
                let path = ctx.pacer_home.join("state/notified.json");
                std::fs::remove_file(&path).map_err(|e| e.to_string())?;
                std::fs::create_dir(path).map_err(|e| e.to_string())?;
                Ok(true)
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let ctx = context(dir.path(), 1000.0);
        let notifier: Arc<dyn Notifier> = Arc::new(BreakLedger);
        let acknowledged = std::cell::Cell::new(false);
        assert!(
            notifier::dispatch_checked(&ctx, &[item()], &[], &notifier, || acknowledged.set(true))
                .is_err()
        );
        assert!(!acknowledged.get());
    }

    #[test]
    fn concurrent_recovery_writers_emit_a_single_diagnostic() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let ctx = context(dir.path(), 1000.0);
        fsutil::write_private(&ctx.pacer_home.join("state/notified.json"), b"bad").unwrap();
        let logs = Arc::new(AtomicUsize::new(0));
        let workers: Vec<_> = (0..4)
            .map(|_| {
                let ctx = ctx.clone();
                let logs = logs.clone();
                std::thread::spawn(move || {
                    let notifier: Arc<dyn Notifier> = Arc::new(RecordingNotifier::new());
                    notifier::dispatch_with_diagnostic(
                        &ctx,
                        &[],
                        &[],
                        &notifier,
                        || {},
                        |_| {
                            logs.fetch_add(1, Ordering::SeqCst);
                        },
                    )
                    .unwrap();
                })
            })
            .collect();
        for worker in workers {
            worker.join().unwrap();
        }
        assert_eq!(logs.load(Ordering::SeqCst), 1);
    }
}
