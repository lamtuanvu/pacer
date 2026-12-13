//! Time bounds for work that may touch a hung mount. A path probe runs on its own thread and is
//! abandoned after [`PROBE`]; a whole request-door clean runs under a deadline and, once past
//! it, refuses every destructive step (the worktree is kept, with a reason).
use std::{
    cell::Cell,
    io,
    path::PathBuf,
    sync::mpsc,
    time::{Duration, Instant},
};

/// How long one `realpath` of a repository may take.
pub const PROBE: Duration = Duration::from_secs(10);
/// The old bridge's bound for a dismiss or `msg close` clean.
pub const REQUEST: Duration = Duration::from_secs(120);

pub const TIMED_OUT: &str = "cleanup timed out; worktree may be kept";

thread_local! {
    static DEADLINE: Cell<Option<Instant>> = const { Cell::new(None) };
}

#[cfg(feature = "test-seams")]
static SLOW_RESOLVE_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Test seam: every canonicalize in this crate sleeps this long first (0 turns it off).
#[cfg(feature = "test-seams")]
pub fn slow_resolve(ms: u64) {
    SLOW_RESOLVE_MS.store(ms, std::sync::atomic::Ordering::SeqCst);
}

/// True once this thread's deadline, if it has one, has passed.
pub fn expired() -> bool {
    DEADLINE.with(|d| d.get().is_some_and(|d| Instant::now() >= d))
}

/// Paths whose probe thread has not returned yet: at most one probe per path is in flight, so a
/// mount that stays hung costs one thread, not one per sweep.
static IN_FLIGHT: std::sync::Mutex<Option<std::collections::HashSet<String>>> =
    std::sync::Mutex::new(None);

/// Test seam: how many probe threads were started.
#[cfg(feature = "test-seams")]
pub static PROBES_STARTED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

fn in_flight() -> std::sync::MutexGuard<'static, Option<std::collections::HashSet<String>>> {
    IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn canonicalize(path: &str, limit: Duration) -> io::Result<PathBuf> {
    let owned = path.to_owned();
    if !in_flight().get_or_insert_default().insert(owned.clone()) {
        pacer_repos::mark_unreachable(path);
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "path probe still hung",
        ));
    }
    #[cfg(feature = "test-seams")]
    PROBES_STARTED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(path.to_owned());
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        #[cfg(feature = "test-seams")]
        std::thread::sleep(Duration::from_millis(
            SLOW_RESOLVE_MS.load(std::sync::atomic::Ordering::SeqCst),
        ));
        let real = std::fs::canonicalize(&owned);
        if let Some(set) = in_flight().as_mut() {
            set.remove(&owned);
        }
        let _ = tx.send(real);
    });
    rx.recv_timeout(limit).unwrap_or_else(|_| {
        pacer_repos::mark_unreachable(path);
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "path probe timed out",
        ))
    })
}

/// Runs [`crate::auto_clean_task`] for each id under `limit`. Returns the ids not finished in
/// time; their worktrees are kept (the abandoned work refuses to delete once past the deadline).
pub fn auto_clean_bounded(
    ctx: &pacer_foundation::Ctx,
    ids: &[String],
    limit: Duration,
) -> Vec<String> {
    let deadline = Instant::now() + limit;
    let (tx, rx) = mpsc::channel();
    let (ctx2, ids2) = (ctx.clone(), ids.to_vec());
    std::thread::spawn(move || {
        DEADLINE.with(|d| d.set(Some(deadline)));
        for id in &ids2 {
            crate::auto_clean_task(&ctx2, id);
            let _ = tx.send(id.clone());
        }
    });
    let mut done = Vec::new();
    while done.len() < ids.len() {
        match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(id) => done.push(id),
            Err(_) => break,
        }
    }
    let late: Vec<String> = ids.iter().filter(|i| !done.contains(i)).cloned().collect();
    for id in &late {
        crate::auto::record_kept(ctx, id, TIMED_OUT);
    }
    late
}
