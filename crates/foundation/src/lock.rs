use crate::Ctx;
use std::{
    fs::{self, OpenOptions},
    io,
    path::PathBuf,
    time::{Duration, Instant},
};

pub struct LockOptions {
    pub timeout: Duration,
    pub stale: Duration,
}
impl Default for LockOptions {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(20),
            stale: Duration::from_secs(120),
        }
    }
}

#[derive(thiserror::Error, Debug)]
pub enum LockError {
    #[error("invalid lock name")]
    InvalidName,
    #[error("timed out waiting for {0}")]
    Timeout(PathBuf),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// The identity of a process: its pid and its start time, which tells a reused pid from the
/// original (`ps -o lstart=`). `None` when the process is gone or is a zombie.
fn identity_of(pid: u32) -> Option<String> {
    let out = std::process::Command::new("/bin/ps")
        .args(["-o", "stat=,lstart=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().next()?.trim();
    let (stat, start) = line.split_once(char::is_whitespace)?;
    if stat.starts_with(['Z', 'X', 'E']) {
        return None;
    }
    Some(start.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// This process's owner record: `<pid>\t<start time>`.
fn own_record() -> &'static str {
    static RECORD: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    RECORD.get_or_init(|| {
        let pid = std::process::id();
        match identity_of(pid) {
            Some(start) => format!("{pid}\t{start}\n"),
            None => format!("{pid}\n"),
        }
    })
}

/// Whether the process a lock file names is gone: no such pid, or a pid now held by a process
/// that started at a different time. A record without a readable owner says nothing (`false`).
fn owner_is_gone(content: &str) -> bool {
    let line = content.lines().next().unwrap_or("");
    let (pid, start) = match line.split_once('\t') {
        Some((p, s)) => (p, Some(s)),
        None => (line, None),
    };
    let Ok(pid) = pid.trim().parse::<u32>() else {
        return false;
    };
    if pid == 0 {
        return false;
    }
    match identity_of(pid) {
        None => true,
        Some(now) => {
            start.is_some_and(|s| s.split_whitespace().collect::<Vec<_>>().join(" ") != now)
        }
    }
}

struct Guard(PathBuf);
impl Drop for Guard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn lock_path(ctx: &Ctx, name: &str) -> Result<PathBuf, LockError> {
    if name.contains('/') || name.contains('\\') || name.contains("..") {
        return Err(LockError::InvalidName);
    }
    let dir = ctx.pacer_home.join("orca");
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(not(unix))]
    fs::create_dir_all(&dir)?;
    Ok(dir.join(format!("{name}.lock")))
}

/// Removes `file` when its owner is dead, or when it is stale with no owner record. Takeovers are
/// serialised by a short-lived `<lock>.takeover` file, and the owner is read again inside it, so
/// two waiters cannot both take one lock and neither removes a lock another waiter just made.
fn take_over(file: &PathBuf, stale: Duration) -> Result<bool, LockError> {
    let content = match fs::read_to_string(file) {
        Ok(c) => c,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(true),
        Err(e) => return Err(e.into()),
    };
    let age_over = fs::metadata(file)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|m| m.elapsed().ok())
        .is_some_and(|age| age > stale);
    let dead = if content.trim().is_empty() {
        age_over
    } else {
        owner_is_gone(&content) || age_over && owner_unreadable(&content)
    };
    if !dead {
        return Ok(false);
    }
    let guard = file.with_extension("lock.takeover");
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options.open(&guard) {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            // A takeover that crashed halfway leaves its guard behind; it is only ever held for
            // the length of one read and one unlink.
            if fs::metadata(&guard)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|m| m.elapsed().ok())
                .is_some_and(|age| age > Duration::from_secs(10))
            {
                let _ = fs::remove_file(&guard);
            }
            return Ok(false);
        }
        Err(e) => return Err(e.into()),
    }
    let result = remove_if_unchanged(file, &content);
    let _ = fs::remove_file(&guard);
    result
}

/// Inside the takeover guard: removes the lock only if it still holds the dead owner's record.
fn remove_if_unchanged(file: &PathBuf, content: &str) -> Result<bool, LockError> {
    match fs::read_to_string(file) {
        Ok(again) if again == content => match fs::remove_file(file) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
            Err(e) => Err(e.into()),
        },
        Ok(_) => Ok(false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(LockError::from(e)),
    }
}

/// A record whose pid could not be read: only the age decides.
fn owner_unreadable(content: &str) -> bool {
    content
        .lines()
        .next()
        .and_then(|l| l.split('\t').next())
        .is_none_or(|p| p.trim().parse::<u32>().is_err())
}

fn try_acquire(file: &PathBuf, stale: Duration) -> Result<Option<Guard>, LockError> {
    loop {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(file) {
            Ok(mut f) => {
                // The owner record. A waiter that reads the file before this write lands sees an
                // empty file and falls back to the age rule.
                let _ = io::Write::write_all(&mut f, own_record().as_bytes());
                return Ok(Some(Guard(file.clone())));
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                if take_over(file, stale)? {
                    continue;
                }
                return Ok(None);
            }
            Err(e) => return Err(e.into()),
        }
    }
}

pub fn with_lock<T>(
    ctx: &Ctx,
    name: &str,
    o: LockOptions,
    f: impl FnOnce() -> T,
) -> Result<T, LockError> {
    let file = lock_path(ctx, name)?;
    let start = Instant::now();
    loop {
        if let Some(_guard) = try_acquire(&file, o.stale)? {
            return Ok(f());
        }
        if start.elapsed() > o.timeout {
            return Err(LockError::Timeout(file));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(feature = "async")]
pub async fn with_lock_async<T, F: std::future::Future<Output = T>>(
    ctx: &Ctx,
    name: &str,
    o: LockOptions,
    f: impl FnOnce() -> F,
) -> Result<T, LockError> {
    let file = lock_path(ctx, name)?;
    let start = Instant::now();
    loop {
        if let Some(_guard) = try_acquire(&file, o.stale)? {
            return Ok(f().await);
        }
        if start.elapsed() > o.timeout {
            return Err(LockError::Timeout(file));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    fn ctx(dir: &tempfile::TempDir) -> Ctx {
        Ctx::with(
            dir.path().into(),
            dir.path().into(),
            Default::default(),
            0.0,
        )
    }
    #[test]
    fn refuses_path_names() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["../x", "a/b", "a\\b", "a..b"] {
            assert!(matches!(
                with_lock(&ctx(&dir), name, LockOptions::default(), || ()),
                Err(LockError::InvalidName)
            ));
        }
    }
    #[test]
    fn takes_over_stale_locks() {
        let dir = tempfile::tempdir().unwrap();
        let c = ctx(&dir);
        std::fs::create_dir_all(c.pacer_home.join("orca")).unwrap();
        let f = c.pacer_home.join("orca/strategy.lock");
        std::fs::write(&f, "").unwrap();
        let old = std::time::SystemTime::now() - Duration::from_secs(121);
        std::fs::File::options()
            .write(true)
            .open(&f)
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert_eq!(
            with_lock(&c, "strategy", LockOptions::default(), || 7).unwrap(),
            7
        );
        assert!(!f.exists());
    }
    fn lock_file(c: &Ctx, name: &str, content: &str) -> PathBuf {
        std::fs::create_dir_all(c.pacer_home.join("orca")).unwrap();
        let f = c.pacer_home.join(format!("orca/{name}.lock"));
        std::fs::write(&f, content).unwrap();
        f
    }

    fn quick() -> LockOptions {
        LockOptions {
            timeout: Duration::from_millis(300),
            ..Default::default()
        }
    }

    #[test]
    fn a_lock_whose_owner_died_is_taken_over_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let c = ctx(&dir);
        // A child that has exited and been reaped: its pid is free.
        let mut child = std::process::Command::new("/usr/bin/true").spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        let f = lock_file(&c, "dead", &format!("{pid}\tThu Jan  1 00:00:00 1970\n"));
        let started = Instant::now();
        assert_eq!(with_lock(&c, "dead", quick(), || 1).unwrap(), 1);
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(!f.exists());
    }

    #[test]
    fn a_lock_whose_owner_is_alive_is_not_taken() {
        let dir = tempfile::tempdir().unwrap();
        let c = ctx(&dir);
        lock_file(&c, "live", own_record());
        assert!(matches!(
            with_lock(&c, "live", quick(), || ()),
            Err(LockError::Timeout(_))
        ));
        // Even an old file: the owner is alive, so the age rule does not apply to it.
        let f = c.pacer_home.join("orca/live.lock");
        let old = std::time::SystemTime::now() - Duration::from_secs(600);
        std::fs::File::options()
            .write(true)
            .open(&f)
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert!(f.exists());
    }

    #[test]
    fn a_reused_pid_is_not_the_owner() {
        let dir = tempfile::tempdir().unwrap();
        let c = ctx(&dir);
        // This process's pid with another start time: the original owner died, the pid was reused.
        lock_file(
            &c,
            "reused",
            &format!("{}\tMon Jan  1 00:00:00 2001\n", std::process::id()),
        );
        assert_eq!(with_lock(&c, "reused", quick(), || 2).unwrap(), 2);
    }

    #[test]
    fn a_fresh_lock_without_an_owner_record_waits_for_the_age_rule() {
        let dir = tempfile::tempdir().unwrap();
        let c = ctx(&dir);
        let f = lock_file(&c, "plain", "");
        assert!(matches!(
            with_lock(&c, "plain", quick(), || ()),
            Err(LockError::Timeout(_))
        ));
        assert!(f.exists());
    }

    #[test]
    fn contending_takeovers_of_a_dead_lock_never_overlap() {
        let dir = tempfile::tempdir().unwrap();
        let c = ctx(&dir);
        let mut child = std::process::Command::new("/usr/bin/true").spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        lock_file(&c, "race", &format!("{pid}\tThu Jan  1 00:00:00 1970\n"));
        let inside = std::sync::atomic::AtomicUsize::new(0);
        let overlap = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            for _ in 0..6 {
                scope.spawn(|| {
                    with_lock(&c, "race", LockOptions::default(), || {
                        use std::sync::atomic::Ordering::SeqCst;
                        if inside.fetch_add(1, SeqCst) != 0 {
                            overlap.store(true, SeqCst);
                        }
                        std::thread::sleep(Duration::from_millis(30));
                        inside.fetch_sub(1, SeqCst);
                    })
                    .unwrap();
                });
            }
        });
        assert!(!overlap.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[test]
    fn times_out_on_a_held_lock() {
        let dir = tempfile::tempdir().unwrap();
        let c = ctx(&dir);
        std::fs::create_dir_all(c.pacer_home.join("orca")).unwrap();
        std::fs::write(c.pacer_home.join("orca/x.lock"), "").unwrap();
        let o = LockOptions {
            timeout: Duration::from_millis(120),
            ..Default::default()
        };
        assert!(matches!(
            with_lock(&c, "x", o, || ()),
            Err(LockError::Timeout(_))
        ));
    }
    #[test]
    fn releases_on_panic() {
        let dir = tempfile::tempdir().unwrap();
        let c = ctx(&dir);
        let _ = std::panic::catch_unwind(|| {
            with_lock(&c, "x", LockOptions::default(), || panic!("test"))
        });
        assert!(!c.pacer_home.join("orca/x.lock").exists());
    }
}

#[cfg(all(test, feature = "async"))]
#[allow(clippy::unwrap_used)]
mod async_tests {
    use super::*;
    #[tokio::test]
    async fn async_lock_shares_protocol_and_releases_on_cancellation() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = Ctx::with(
            dir.path().into(),
            dir.path().into(),
            Default::default(),
            0.0,
        );
        let path = ctx.pacer_home.join("orca/async.lock");
        let future = with_lock_async(&ctx, "async", LockOptions::default(), || async {
            assert!(path.exists());
            assert!(matches!(
                with_lock(
                    &ctx,
                    "async",
                    LockOptions {
                        timeout: Duration::ZERO,
                        ..Default::default()
                    },
                    || ()
                ),
                Err(LockError::Timeout(_))
            ));
            std::future::pending::<()>().await;
        });
        assert!(
            tokio::time::timeout(Duration::from_millis(10), future)
                .await
                .is_err()
        );
        assert!(!path.exists());
        assert_eq!(
            with_lock_async(&ctx, "async", LockOptions::default(), || async { 7 })
                .await
                .unwrap(),
            7
        );
    }
}
