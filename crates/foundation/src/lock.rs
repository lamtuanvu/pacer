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
    #[cfg(target_os = "linux")]
    {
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
                    Some(ticks) if !boot.is_empty() => {
                        Probe::Alive(Some(format!("{boot}:{ticks}")))
                    }
                    _ => Probe::Alive(None),
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Probe::Gone,
            Err(_) => Probe::Alive(None),
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let Ok(out) = std::process::Command::new("/bin/ps")
            .args(["-o", "stat=,lstart=", "-p", &pid.to_string()])
            .env("LC_ALL", "C")
            .env("TZ", "UTC0")
            .output()
        else {
            eprintln!("pacer: lock owner probe: cannot run ps for pid {pid}; treating it as alive");
            return Probe::Alive(None);
        };
        let text = String::from_utf8_lossy(&out.stdout);
        let Some(line) = text.lines().next().map(str::trim).filter(|l| !l.is_empty()) else {
            // `ps -p` prints nothing and exits 1 when there is no such process.
            return if out.status.code() == Some(1) && out.stderr.is_empty() {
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
        Probe::Alive(start.filter(|s| !s.is_empty()))
    }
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
    fn child_verification_requires_exact_recorded_owner_and_start_identity() {
        let dir = tempfile::tempdir().unwrap();
        let c = ctx(&dir);
        let pid = std::process::id();
        with_lock(&c, "verified", quick(), || {
            assert!(!is_registered_child(&c, "verified", pid).unwrap());
            record_child(&c, "verified", pid).unwrap();
            assert!(is_registered_child(&c, "verified", pid).unwrap());
            assert!(!is_registered_child(&c, "verified", 1).unwrap());
            lock_file(
                &c,
                "verified",
                &format!("{}child\t{pid}\twrong-start\n", own_record()),
            );
            assert!(!is_registered_child(&c, "verified", pid).unwrap());
        })
        .unwrap();
        assert!(is_registered_child(&c, "absent", pid).is_err());
    }

    #[test]
    fn dead_owner_retains_live_child_and_reclaims_after_child_exits() {
        let dir = tempfile::tempdir().unwrap();
        let c = ctx(&dir);
        let mut owner = std::process::Command::new("/usr/bin/true").spawn().unwrap();
        let pid = owner.id();
        owner.wait().unwrap();
        let Probe::Alive(Some(start)) = probe(std::process::id()) else {
            panic!("identity unavailable")
        };
        let f = lock_file(
            &c,
            "child",
            &format!("{pid}\tdead\nchild\t{}\t{start}\n", std::process::id()),
        );
        assert!(matches!(
            with_lock(&c, "child", quick(), || ()),
            Err(LockError::Timeout(_))
        ));
        assert!(f.exists());
        // PID reuse is positive proof that the recorded child has exited.
        lock_file(
            &c,
            "child",
            &format!(
                "{pid}\tdead\nchild\t{}\tdifferent-start\n",
                std::process::id()
            ),
        );
        with_lock(&c, "child", quick(), || ()).unwrap();
        assert!(!f.exists());
    }

    #[test]
    fn child_registration_is_atomic_and_guard_retains_unfinished_children() {
        let dir = tempfile::tempdir().unwrap();
        let c = ctx(&dir);
        let path = c.pacer_home.join("orca/registered.lock");
        with_lock(&c, "registered", quick(), || {
            record_child(&c, "registered", std::process::id()).unwrap();
            let record = fs::read_to_string(&path).unwrap();
            assert!(record.starts_with(own_record()));
            assert!(record.contains(&format!("\nchild\t{}\t", std::process::id())));
        })
        .unwrap();
        assert!(
            path.exists(),
            "returning must not release a child that may still write"
        );
    }

    #[test]
    fn child_probe_uncertainty_never_allows_takeover() {
        let record = "1\towner\nchild\t2\tstart\n";
        assert!(!children_gone(record, &|_| Probe::Alive(None)));
        assert!(!children_gone(record, &|_| Probe::Alive(Some(
            "start".into()
        ))));
        assert!(children_gone(record, &|_| Probe::Alive(Some(
            "new start".into()
        ))));
        assert!(children_gone(record, &|_| Probe::Gone));
        assert!(!children_gone("1\towner\nchild\tunknown\n", &|_| {
            Probe::Gone
        }));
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
    fn a_probe_that_fails_counts_as_alive() {
        let record = "4242\tSome start\n";
        assert!(!owner_is_gone(record, &|_| Probe::Alive(None)));
        assert!(owner_is_gone(record, &|_| Probe::Gone));
        // A different start time is proof of reuse only when both times are known.
        assert!(owner_is_gone(record, &|_| Probe::Alive(Some(
            "Other".into()
        ))));
        assert!(!owner_is_gone("4242\n", &|_| Probe::Alive(Some(
            "Other".into()
        ))));
        assert!(owner_is_gone("4242\n", &|_| Probe::Gone));
        assert!(!owner_is_gone("not-a-pid\n", &|_| Probe::Gone));
    }

    /// Child half of the TZ/locale test: probes the pid it is given and writes what it saw.
    #[test]
    fn probe_child_probes_the_parent() {
        if let (Ok(path), Ok(pid)) = (
            std::env::var("PACER_LOCK_TEST_OUT"),
            std::env::var("PACER_LOCK_TEST_PID"),
        ) {
            std::fs::write(path, format!("{:?}", probe(pid.parse().unwrap()))).unwrap();
        }
    }

    #[test]
    fn a_record_written_under_one_tz_and_locale_is_alive_under_another() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("seen");
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "lock::tests::probe_child_probes_the_parent"])
            .env("PACER_LOCK_TEST_OUT", &out)
            .env("PACER_LOCK_TEST_PID", std::process::id().to_string())
            .env("TZ", "Asia/Tokyo")
            .env("LC_ALL", "de_DE.UTF-8")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
        let theirs = std::fs::read_to_string(&out).unwrap();
        let mine = format!("{:?}", probe(std::process::id()));
        assert!(mine.starts_with("Alive(Some("), "{mine}");
        assert_eq!(
            theirs, mine,
            "the start time depends on the prober's TZ or locale"
        );
        // So a record this process wrote is alive when a waiter in that environment reads it.
        assert!(!owner_is_gone(own_record(), &|_| probe(std::process::id())));
    }

    #[test]
    fn an_old_empty_lock_is_freed_by_the_age_rule() {
        let dir = tempfile::tempdir().unwrap();
        let c = ctx(&dir);
        let f = lock_file(&c, "empty", "");
        let old = std::time::SystemTime::now() - Duration::from_secs(121);
        std::fs::File::options()
            .write(true)
            .open(&f)
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert_eq!(with_lock(&c, "empty", quick(), || 3).unwrap(), 3);
    }

    #[test]
    fn a_guard_never_removes_a_lock_another_holder_now_owns() {
        let dir = tempfile::tempdir().unwrap();
        let c = ctx(&dir);
        let f = c.pacer_home.join("orca/swap.lock");
        let result = with_lock(&c, "swap", quick(), || {
            // A takeover replaced our lock while we ran.
            std::fs::write(&f, "999999\tother\n").unwrap();
        });
        assert!(result.is_ok());
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "999999\tother\n");
    }

    #[test]
    fn a_held_lock_file_always_holds_its_record() {
        let dir = tempfile::tempdir().unwrap();
        let c = ctx(&dir);
        let f = c.pacer_home.join("orca/rec.lock");
        with_lock(&c, "rec", quick(), || {
            assert_eq!(std::fs::read_to_string(&f).unwrap(), own_record());
        })
        .unwrap();
        // No temp file is left beside it.
        let left: Vec<_> = std::fs::read_dir(c.pacer_home.join("orca"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".tmp"))
            .collect();
        assert!(left.is_empty(), "{left:?}");
    }

    #[test]
    fn stale_temp_files_of_the_naming_pattern_are_swept_and_others_stay() {
        let dir = tempfile::tempdir().unwrap();
        let c = ctx(&dir);
        let orca = c.pacer_home.join("orca");
        std::fs::create_dir_all(&orca).unwrap();
        let old = std::time::SystemTime::now() - Duration::from_secs(7200);
        for (name, aged) in [
            ("a.lock.tmp12-0", true),
            ("b.lock.tmp13-1", false),
            ("c.lock.tmpx", true),
            ("d.txt", true),
        ] {
            let f = std::fs::File::create(orca.join(name)).unwrap();
            if aged {
                f.set_modified(old).unwrap();
            }
        }
        with_lock(&c, "sw", quick(), || {}).unwrap();
        let mut left: Vec<_> = std::fs::read_dir(&orca)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left, ["b.lock.tmp13-1", "c.lock.tmpx", "d.txt"]);
    }

    #[test]
    fn a_filesystem_without_hard_links_falls_back_to_creating_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("x.lock");
        create_in_place(&f, b"1\tx\n").unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "1\tx\n");
        assert_eq!(
            create_in_place(&f, b"2\ty\n").unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert!(no_hard_links(&io::Error::from_raw_os_error(1)));
        assert!(!no_hard_links(&io::Error::from(
            io::ErrorKind::AlreadyExists
        )));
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
