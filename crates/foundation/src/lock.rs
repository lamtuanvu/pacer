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

/// What a probe of a lock owner's pid found.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Probe {
    /// Positive proof that no such process exists (or it is a zombie).
    Gone,
    /// The process exists; its start time when it could be read.
    Alive(Option<String>),
}

/// Probes `pid`. Every failure to find out (a `ps` that cannot be spawned, an unreadable
/// `/proc` entry, output that does not parse) is `Alive`: a lock is only ever taken over on
/// positive proof that its owner is dead. The start time is numeric and locale-free on Linux
/// (`/proc/<pid>/stat` field 22 with the boot id); elsewhere it is `ps -o lstart=` with the locale
/// and the time zone pinned (`LC_ALL=C`, `TZ=UTC0`), so the text is the same whatever the
/// environment of the process that writes or reads it. (`proc_pidinfo` would be numeric on macOS
/// but needs `unsafe` and `libc`, and foundation allows neither: CRATE-2.)
///
/// Caveats: pids are only comparable inside one pid namespace and one uid view. A container
/// sharing `PACER_HOME` with the host, or a Linux `/proc` mounted with `hidepid=2` (another
/// uid's process is invisible, so it reads as gone), can make a live owner look gone. Both need
/// two namespaces or uids sharing one home, which is not supported. macOS `ps` is setuid and
/// sees every process.
fn probe(pid: u32) -> Probe {
    // One answer of "no such process" is not proof: under extreme load `ps` has been seen to exit
    // 1 with nothing to say, and a `/proc` read can fail the same way. Gone needs a second,
    // independent answer on every platform.
    confirm_gone(probe_once(pid), || {
        std::thread::sleep(CONFIRM_DELAY);
        probe_once(pid)
    })
}

/// One probe of `pid` (see [`probe`]).
fn probe_once(pid: u32) -> Probe {
    #[cfg(target_os = "linux")]
    {
        probe_proc(pid)
    }
    #[cfg(not(target_os = "linux"))]
    {
        probe_ps(pid)
    }
}

#[cfg(target_os = "linux")]
fn probe_proc(pid: u32) -> Probe {
    match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => {
            // `pid (comm) S ...`: the command may hold spaces and parentheses, so split after
            // the last `)`. Field 22 is the start time in clock ticks since boot.
            let Some(rest) = stat.rsplit_once(')').map(|(_, r)| r) else {
                return Probe::Alive(None);
            };
            let fields: Vec<&str> = rest.split_whitespace().collect();
            if fields.first().is_some_and(|s| s.starts_with('Z')) {
                return Probe::Gone;
            }
            let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")
                .map(|b| b.trim().to_owned())
                .unwrap_or_default();
            // After `)` the fields start at 3 (state), so field 22 is index 19.
            match fields.get(19) {
                Some(ticks) if !boot.is_empty() => Probe::Alive(Some(format!("{boot}:{ticks}"))),
                _ => Probe::Alive(None),
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Probe::Gone,
        Err(_) => Probe::Alive(None),
    }
}

/// Pause before the confirming probe of a "gone" answer.
const CONFIRM_DELAY: Duration = Duration::from_millis(5);

/// Combines a first probe with a lazily taken second one. Only a first `Gone` is re-checked, and
/// the result is `Gone` only when the second probe agrees; any other second answer wins, so an
/// ambiguous or disagreeing pair reads as alive and a takeover never rests on one probe.
fn confirm_gone(first: Probe, second: impl FnOnce() -> Probe) -> Probe {
    match first {
        Probe::Gone => second(),
        alive => alive,
    }
}

/// Whether `text` has the shape of `ps -o lstart=` under `LC_ALL=C`: `Mon Dec 16 10:00:00 2026`
/// (weekday, month, day, time, year). A garbled or truncated line has some other shape and must
/// never be compared with a recorded start time.
#[cfg_attr(target_os = "linux", allow(dead_code))]
fn is_lstart(text: &str) -> bool {
    let words: Vec<&str> = text.split_whitespace().collect();
    let [weekday, month, day, time, year] = words.as_slice() else {
        return false;
    };
    let word = |w: &str| w.len() == 3 && w.bytes().all(|b| b.is_ascii_alphabetic());
    let digits = |w: &str, len: std::ops::RangeInclusive<usize>| {
        len.contains(&w.len()) && w.bytes().all(|b| b.is_ascii_digit())
    };
    let clock: Vec<&str> = time.split(':').collect();
    word(weekday)
        && word(month)
        && digits(day, 1..=2)
        && clock.len() == 3
        && clock.iter().all(|part| digits(part, 2..=2))
        && digits(year, 4..=4)
}

/// Classifies one `ps -o stat=,lstart= -p <pid>` run. Only a clean "no such process" (exit 1, no
/// output, no stderr) or a zombie is `Gone`; every other exit, stderr text or shape is `Alive`.
#[cfg_attr(target_os = "linux", allow(dead_code))]
fn classify_ps(code: Option<i32>, stdout: &str, stderr_empty: bool) -> Probe {
    let Some(line) = stdout
        .lines()
        .next()
        .map(str::trim)
        .filter(|l| !l.is_empty())
    else {
        // `ps -p` prints nothing and exits 1 when there is no such process.
        return if code == Some(1) && stderr_empty {
            Probe::Gone
        } else {
            Probe::Alive(None)
        };
    };
    let (stat, start) = match line.split_once(char::is_whitespace) {
        Some((s, r)) => (s, Some(r.split_whitespace().collect::<Vec<_>>().join(" "))),
        None => (line, None),
    };
    if stat.starts_with('Z') {
        return Probe::Gone;
    }
    // An unparseable start time is no start time: a garbled line must never read as a different
    // process (pid reuse), so it is plain "alive".
    Probe::Alive(start.filter(|s| is_lstart(s)))
}

#[cfg(not(target_os = "linux"))]
fn probe_ps(pid: u32) -> Probe {
    let Ok(out) = std::process::Command::new("/bin/ps")
        .args(["-o", "stat=,lstart=", "-p", &pid.to_string()])
        .env("LC_ALL", "C")
        .env("TZ", "UTC0")
        .output()
    else {
        eprintln!("pacer: lock owner probe: cannot run ps for pid {pid}; treating it as alive");
        return Probe::Alive(None);
    };
    classify_ps(
        out.status.code(),
        &String::from_utf8_lossy(&out.stdout),
        out.stderr.is_empty(),
    )
}

/// This process's owner record: `<pid>\t<start time>\n`, or `<pid>\n` when the start time could
/// not be read.
fn own_record() -> &'static str {
    static RECORD: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    RECORD.get_or_init(|| {
        let pid = std::process::id();
        match probe(pid) {
            Probe::Alive(Some(start)) => format!("{pid}\t{start}\n"),
            _ => format!("{pid}\n"),
        }
    })
}

/// Whether the process a lock file names is provably gone: no such pid, or a pid now held by a
/// process with a different start time (the pid was reused). Anything else, including a record
/// that cannot be read and a probe that fails, is "alive".
///
/// A record with a pid but no start time (the writer could not read its own) is freed only when
/// the pid is gone; while some process holds that pid it stays, because nothing proves that
/// process is not the owner. The 120 s age rule applies to records with no readable pid (an empty
/// file left by a crash between create and write, or a TS token).
fn owner_is_gone(content: &str, probe_fn: &dyn Fn(u32) -> Probe) -> bool {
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
    match probe_fn(pid) {
        Probe::Gone => true,
        Probe::Alive(Some(now)) => start.is_some_and(|s| {
            let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
            !s.is_empty() && s != now
        }),
        Probe::Alive(None) => false,
    }
}

/// Child records extend the original owner line; legacy single-line locks still work.
/// Unknown identities remain owned: lack of a successful probe never permits takeover.
fn children_gone(content: &str, probe_fn: &dyn Fn(u32) -> Probe) -> bool {
    content.lines().skip(1).all(|line| {
        line.strip_prefix("child\t")
            .is_some_and(|record| owner_is_gone(record, probe_fn))
    })
}

/// Verify this process's exact child identity and its parent's identity in a held lock.
/// Unreadable records or unavailable start identities fail closed.
pub fn is_registered_child(ctx: &Ctx, name: &str, parent: u32) -> Result<bool, LockError> {
    let content = fs::read_to_string(lock_path(ctx, name)?)?;
    let (Probe::Alive(Some(owner)), Probe::Alive(Some(child))) =
        (probe(parent), probe(std::process::id()))
    else {
        return Ok(false);
    };
    Ok(
        content.lines().next() == Some(format!("{parent}\t{owner}").as_str())
            && content
                .lines()
                .skip(1)
                .any(|line| line == format!("child\t{}\t{child}", std::process::id())),
    )
}

/// Atomically attach a gated child before allowing it to execute Git. The caller must
/// hold this lock and must reap the child before returning or leave its record owned.
pub fn record_child(ctx: &Ctx, name: &str, pid: u32) -> Result<(), LockError> {
    let file = lock_path(ctx, name)?;
    let content = fs::read_to_string(&file)?;
    if !content.starts_with(own_record()) {
        return Err(io::Error::other("child registration requires the owned lock").into());
    }
    let Probe::Alive(Some(start)) = probe(pid) else {
        return Err(io::Error::other("cannot verify gated child start identity").into());
    };
    let mut record = own_record().to_owned();
    // Finished children need no retained record; a crash always leaves every live child.
    for line in content.lines().skip(1) {
        if !line
            .strip_prefix("child\t")
            .is_some_and(|r| owner_is_gone(r, &probe))
        {
            record.push_str(line);
            record.push('\n');
        }
    }
    record.push_str(&format!("child\t{pid}\t{start}\n"));
    crate::fsutil::write_private(&file, record.as_bytes())?;
    Ok(())
}

/// A record whose pid cannot be read: only the age decides.
fn owner_unreadable(content: &str) -> bool {
    content
        .lines()
        .next()
        .and_then(|l| l.split('\t').next())
        .is_none_or(|p| p.trim().parse::<u32>().is_err())
}

/// The last probe of a lock's owner, kept about a second so a waiter polling every 50 ms does
/// not spawn a process each time.
struct Cache {
    content: String,
    gone: bool,
    at: Instant,
}

/// Owns the lock file it created and removes it on drop, but only while it still holds the
/// record this guard wrote: after a takeover the file is another holder's.
struct Guard {
    path: PathBuf,
    written: Vec<u8>,
}
impl Drop for Guard {
    fn drop(&mut self) {
        if fs::read_to_string(&self.path).is_ok_and(|now| {
            now.as_bytes().starts_with(&self.written) && children_gone(&now, &probe)
        }) {
            let _ = fs::remove_file(&self.path);
        }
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

/// The inode of the lock file as opened, with its content: what a takeover must find unchanged.
fn read_with_inode(file: &PathBuf) -> io::Result<(u64, String)> {
    use std::io::Read;
    use std::os::unix::fs::MetadataExt;
    let mut f = fs::File::open(file)?;
    let ino = f.metadata()?.ino();
    let mut content = String::new();
    f.read_to_string(&mut content)?;
    Ok((ino, content))
}

fn aged(file: &PathBuf, stale: Duration) -> bool {
    fs::metadata(file)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|m| m.elapsed().ok())
        .is_some_and(|age| age > stale)
}

/// Removes `file` when its owner is provably dead, or when it is stale with no readable owner
/// record. Takeovers are serialised by an exclusive `flock` on `<lock>.takeover`, which the
/// kernel releases when the holder dies, so a stalled or crashed waiter never leaves a guard that
/// another waiter must time out and steal. Under the `flock` the file is read again and removed
/// only if it is the same inode with the same content, and (for the age rule) still old.
fn take_over(
    file: &PathBuf,
    stale: Duration,
    cache: &mut Option<Cache>,
) -> Result<bool, LockError> {
    let (ino, content) = match read_with_inode(file) {
        Ok(v) => v,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(true),
        Err(e) => return Err(e.into()),
    };
    let by_age = content.trim().is_empty() || owner_unreadable(&content);
    let dead = if by_age {
        aged(file, stale) && children_gone(&content, &probe)
    } else {
        match cache {
            Some(c) if c.content == content && c.at.elapsed() < Duration::from_secs(1) => c.gone,
            _ => {
                let gone = owner_is_gone(&content, &probe) && children_gone(&content, &probe);
                *cache = Some(Cache {
                    content: content.clone(),
                    gone,
                    at: Instant::now(),
                });
                gone
            }
        }
    };
    if !dead {
        return Ok(false);
    }
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let guard = options.open(file.with_extension("lock.takeover"))?;
    match guard.try_lock() {
        Ok(()) => {}
        // Another waiter is taking it over: let it finish, then look again.
        Err(fs::TryLockError::WouldBlock) => return Ok(false),
        // A volume without `flock`: keep waiting; the timeout reports it.
        Err(fs::TryLockError::Error(_)) => return Ok(false),
    }
    let result = remove_if_unchanged(file, ino, &content, by_age.then_some(stale));
    let _ = guard.unlock();
    result
}

/// Inside the takeover guard: removes the lock only if it is still the file that was judged dead.
fn remove_if_unchanged(
    file: &PathBuf,
    ino: u64,
    content: &str,
    age_rule: Option<Duration>,
) -> Result<bool, LockError> {
    match read_with_inode(file) {
        Ok((now_ino, again)) if now_ino == ino && again == content => {
            if age_rule.is_some_and(|stale| !aged(file, stale)) {
                return Ok(false);
            }
            match fs::remove_file(file) {
                Ok(()) => Ok(true),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
                Err(e) => Err(e.into()),
            }
        }
        Ok(_) => Ok(false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(LockError::from(e)),
    }
}

/// Creates the lock by writing the owner record to a temp file beside it and linking that into
/// place: `hard_link` fails when the lock exists, so there is no window in which a lock file
/// exists without its record. `AlreadyExists` means the lock is held.
fn create_with_record(file: &PathBuf, record: &[u8]) -> io::Result<()> {
    use std::io::Write;
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let tmp = file.with_extension(format!(
        "lock.tmp{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut f = options.open(&tmp)?;
    let written = f.write_all(record).and_then(|()| f.flush());
    drop(f);
    let linked = written.and_then(|()| fs::hard_link(&tmp, file));
    let _ = fs::remove_file(&tmp);
    match linked {
        // A filesystem without hard links (FAT, some network and FUSE mounts) refuses `link`
        // with EPERM or ENOTSUP. This call falls back to creating the lock in place, as before
        // the temp-file scheme: `create_new` still decides who holds it, but a waiter may read
        // the file before the record is written (an empty file is taken over only after the
        // stale age, see `take_over`).
        Err(e) if no_hard_links(&e) => create_in_place(file, record),
        other => other,
    }
}

/// `link(2)` refused because the filesystem has no hard links: EPERM (1 everywhere) or ENOTSUP,
/// which is 45 on macOS and 95 on Linux (where it equals EOPNOTSUPP). std maps ENOTSUP to
/// `Unsupported` and EPERM to `PermissionDenied` on both, so the raw numbers only back that up.
fn no_hard_links(e: &io::Error) -> bool {
    #[cfg(target_os = "macos")]
    const ENOTSUP: i32 = 45;
    #[cfg(not(target_os = "macos"))]
    const ENOTSUP: i32 = 95;
    const EPERM: i32 = 1;
    e.kind() == io::ErrorKind::Unsupported
        || e.kind() == io::ErrorKind::PermissionDenied
        || matches!(e.raw_os_error(), Some(EPERM | ENOTSUP))
}

fn create_in_place(file: &PathBuf, record: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut f = options.open(file)?;
    if let Err(e) = f.write_all(record).and_then(|()| f.flush()) {
        drop(f);
        let _ = fs::remove_file(file);
        return Err(e);
    }
    Ok(())
}

/// Best effort: removes temp files of the naming pattern above that a crashed process left
/// behind, once they are over an hour old.
fn sweep_temps(file: &std::path::Path) {
    use std::{collections::HashMap, sync::Mutex};
    static LAST: Mutex<Option<HashMap<PathBuf, Instant>>> = Mutex::new(None);
    let Some(dir) = file.parent() else { return };
    // At most once a minute per directory in this process.
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let map = last.get_or_insert_with(HashMap::new);
        if map
            .get(dir)
            .is_some_and(|t| t.elapsed() < Duration::from_secs(60))
        {
            return;
        }
        map.insert(dir.to_path_buf(), Instant::now());
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some((_, tail)) = name.rsplit_once(".lock.tmp") else {
            continue;
        };
        if tail.is_empty() || !tail.chars().all(|c| c.is_ascii_digit() || c == '-') {
            continue;
        }
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|m| m.elapsed().ok())
            .is_some_and(|age| age > Duration::from_secs(3600));
        if old {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn try_acquire(
    file: &PathBuf,
    stale: Duration,
    cache: &mut Option<Cache>,
) -> Result<Option<Guard>, LockError> {
    loop {
        let record = own_record().as_bytes().to_vec();
        match create_with_record(file, &record) {
            Ok(()) => {
                return Ok(Some(Guard {
                    path: file.clone(),
                    written: record,
                }));
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                if take_over(file, stale, cache)? {
                    continue;
                }
                return Ok(None);
            }
            Err(e) => return Err(e.into()),
        }
    }
}

/// What a waiter that has waited a long time can say about the lock: its record, its age and
/// what a probe of the owner finds. Logged so the cause of a stall shows up.
fn describe(file: &PathBuf) -> String {
    let record = fs::read_to_string(file).unwrap_or_else(|e| format!("<unreadable: {e}>"));
    let age = fs::metadata(file)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|m| m.elapsed().ok())
        .map_or_else(|| "?".into(), |a| format!("{}s", a.as_secs()));
    let verdict = match record.lines().next().and_then(|l| l.split('\t').next()) {
        Some(pid) => match pid.trim().parse::<u32>() {
            Ok(pid) => format!("{:?}", probe(pid)),
            Err(_) => "no readable pid".into(),
        },
        None => "empty record".into(),
    };
    format!(
        "{} record={:?} age={age} owner probe={verdict}",
        file.display(),
        record.trim_end()
    )
}

fn note_wait(file: &PathBuf, waited: Duration, last_note: &mut Duration) {
    if waited >= *last_note + Duration::from_secs(10) {
        *last_note = waited - Duration::from_secs(waited.as_secs() % 10);
        eprintln!(
            "pacer: waiting {}s for lock {}",
            waited.as_secs(),
            describe(file)
        );
    }
}

pub fn with_lock<T>(
    ctx: &Ctx,
    name: &str,
    o: LockOptions,
    f: impl FnOnce() -> T,
) -> Result<T, LockError> {
    let file = lock_path(ctx, name)?;
    sweep_temps(&file);
    let start = Instant::now();
    let mut cache = None;
    let mut last_note = Duration::ZERO;
    loop {
        if let Some(_guard) = try_acquire(&file, o.stale, &mut cache)? {
            return Ok(f());
        }
        if start.elapsed() > o.timeout {
            eprintln!("pacer: timed out waiting for lock {}", describe(&file));
            return Err(LockError::Timeout(file));
        }
        note_wait(&file, start.elapsed(), &mut last_note);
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
    sweep_temps(&file);
    let start = Instant::now();
    let mut cache = None;
    let mut last_note = Duration::ZERO;
    loop {
        if let Some(_guard) = try_acquire(&file, o.stale, &mut cache)? {
            return Ok(f().await);
        }
        if start.elapsed() > o.timeout {
            eprintln!("pacer: timed out waiting for lock {}", describe(&file));
            return Err(LockError::Timeout(file));
        }
        note_wait(&file, start.elapsed(), &mut last_note);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
#[path = "lock/tests.rs"]
mod tests;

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
