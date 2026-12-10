//! Task-record writes of the attempt runner. Every write re-reads the current record and
//! retries a bounded number of times, so a concurrent writer (a stop, an ask, a label edit)
//! never makes the attempt give up silently.
use pacer_lifecycle::AdmissionState;
use serde_json::Value;
use std::{path::Path, time::Duration};

const TRIES: usize = 8;

fn backoff(n: usize) {
    std::thread::sleep(Duration::from_millis(50 * (n as u64 + 1)));
}

/// Applies `mutate` to the current task record, retrying on a conflict or a busy store.
pub(crate) fn try_update(
    home: &Path,
    id: &str,
    now: f64,
    mutate: impl Fn(&mut Value),
) -> Result<Value, String> {
    let mut last = String::new();
    for n in 0..TRIES {
        let attempt = AdmissionState::open(home)
            .map_err(|e| e.0)
            .and_then(|mut state| {
                state
                    .tasks
                    .update_current(id, now, |task| {
                        mutate(task);
                        Ok(())
                    })
                    .map_err(|e| e.to_string())
            });
        match attempt {
            Ok(task) => return Ok(task),
            Err(e) => last = e,
        }
        backoff(n);
    }
    Err(last)
}

/// A write that only reports progress: a dropped one costs nothing.
pub(crate) fn update(home: &Path, id: &str, now: f64, mutate: impl Fn(&mut Value)) {
    let _ = try_update(home, id, now, mutate);
}

type Job = Box<dyn FnOnce() + Send>;

/// One writer thread per process for the tracker's progress writes (phase, session, question):
/// a slow or contended record write must not stall the frame loop that carries stop, the
/// deadline and the close frame. Jobs run in order; [`flush`] waits for the queue to drain, and
/// the settle calls it first so no late progress write lands after the outcome.
fn queue() -> &'static std::sync::mpsc::Sender<Job> {
    static QUEUE: std::sync::OnceLock<std::sync::mpsc::Sender<Job>> = std::sync::OnceLock::new();
    QUEUE.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Job>();
        let _ = std::thread::Builder::new()
            .name("attempt-writes".into())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    // One job that panics must not end the writer: every later write would be
                    // dropped without a word.
                    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).is_err() {
                        eprintln!("pacer: an attempt progress write panicked; it was dropped");
                    }
                }
            });
        tx
    })
}

/// [`update`] off the caller's thread.
pub(crate) fn update_queued(
    home: &Path,
    id: &str,
    now: f64,
    mutate: impl Fn(&mut Value) + Send + 'static,
) {
    let (home, id) = (home.to_path_buf(), id.to_owned());
    let _ = queue().send(Box::new(move || update(&home, &id, now, mutate)));
}

/// Waits (bounded) until every queued write so far has run. A timeout is logged and the caller
/// goes on: every queued closure is guarded on `state == "running"`, so one that lands after the
/// outcome is written changes nothing.
pub(crate) fn flush() {
    let (tx, rx) = std::sync::mpsc::channel();
    if queue()
        .send(Box::new(move || {
            let _ = tx.send(());
        }))
        .is_ok()
        && rx.recv_timeout(Duration::from_secs(60)).is_err()
    {
        eprintln!("pacer: queued attempt progress writes did not drain in 60 s; settling anyway");
    }
}

pub(crate) fn read(home: &Path, id: &str) -> Option<Value> {
    AdmissionState::open(home).ok()?.read(id).ok().flatten()
}

/// The settle write: `mutate` and the usage row `after` it commit in one transaction (R43a).
/// A lost compare-and-swap re-reads and applies `mutate` again to the new record, so a stop
/// that lands mid-settle wins. `between` runs after the read and before the write (a test
/// seam; production passes a no-op).
pub(crate) fn settle_write(
    home: &Path,
    id: &str,
    now: f64,
    mutate: impl Fn(&mut Value),
    after: impl Fn(&rusqlite::Connection, &Value) -> Result<(), pacer_store::StoreError>,
    between: &dyn Fn(usize),
) -> Result<Value, String> {
    let mut last = String::new();
    for n in 0..TRIES {
        let attempt = (|| {
            let mut state = AdmissionState::open(home).map_err(|e| e.0)?;
            let current = state
                .tasks
                .read(id)
                .map_err(|e| e.to_string())?
                .ok_or("task is gone")?;
            let rev = current["rev"].as_i64().unwrap_or(0);
            between(n);
            state
                .tasks
                .update_admitted_then(
                    id,
                    rev,
                    now,
                    |_, t| {
                        mutate(t);
                        Ok(())
                    },
                    &after,
                )
                .map_err(|e| e.to_string())
        })();
        match attempt {
            Ok(task) => return Ok(task),
            Err(e) => last = e,
        }
        backoff(n);
    }
    Err(last)
}
