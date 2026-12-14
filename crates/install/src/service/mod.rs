//! Registering and controlling the login service (`service.install`, `service.status` and
//! `pacer service install|uninstall|status|restart|logs`).
//!
//! Every manager call goes through the [`ServiceManager`] the gate chose: the real launchd or
//! systemd only for the installed pacer acting on the account's own roots, the recording Fake
//! under `test-seams`, otherwise one that refuses. Install is a transaction: probe, refuse a
//! foreign owner, back up, write, activate, wait for "running and healthy", and on any failure
//! put the old file and the old job back.
use crate::{
    atomic,
    devbin::is_dev_binary,
    guard::{ALLOW_ENV, Guard, account_home},
    render::{self, MARKER, ServiceDef},
    roots::InstallRoots,
    service_manager::{JobState, ServiceError, ServiceManager},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub mod health;
pub mod lock;
pub mod reload;
pub mod verbs;

#[cfg(test)]
mod tests;

pub use health::Health;

/// The default service port.
pub const DEFAULT_PORT: u16 = 4317;
/// Install note that the job reloads after the call returns; clients wait for the new process.
pub const RELOAD_AFTER_RETURN: &str =
    "The pacer service restarts in a moment to load its new registration.";
const DEV_REFUSAL: &str = "Refusing development service command; install a release binary or set PACER_BIN to a stable pacer executable.";

/// Why a service call did not do what was asked.
#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    /// Another installation owns the service (`--replace` overrides).
    Conflict(String),
    /// Refused before anything changed.
    NotAllowed(String),
    /// The environment could not do it, or it failed and was rolled back.
    Failed(String),
}

impl Failure {
    pub fn message(&self) -> &str {
        match self {
            Self::Conflict(m) | Self::NotAllowed(m) | Self::Failed(m) => m,
        }
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl From<ServiceError> for Failure {
    fn from(error: ServiceError) -> Self {
        Self::Failed(error.to_string())
    }
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Self::Failed(error.to_string())
    }
}

/// What `service status` reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    pub installed: bool,
    pub loaded: bool,
    pub running: bool,
    pub pid: Option<u32>,
    pub health_pid: Option<u32>,
    pub warning: Option<String>,
    pub healthy: bool,
    pub plist_path: PathBuf,
    pub binary_path: Option<String>,
    pub binary_matches: bool,
}

impl Status {
    /// The TypeScript shape (`lastExitCode` is not read from the manager: always null).
    pub fn to_json(&self) -> Value {
        let mut value = json!({
            "pid": self.pid, "lastExitCode": null, "loaded": self.loaded, "running": self.running,
            "healthPid": self.health_pid,
        });
        if let Some(warning) = &self.warning {
            value["warning"] = json!(warning);
        }
        for (key, item) in [
            ("installed", json!(self.installed)),
            ("healthy", json!(self.healthy)),
            ("plistPath", json!(self.plist_path.display().to_string())),
            ("binaryPath", json!(self.binary_path)),
            ("binaryMatches", json!(self.binary_matches)),
        ] {
            value[key] = item;
        }
        value
    }
}

/// The result of a completed install.
#[derive(Debug, PartialEq, Eq)]
pub struct InstallReport {
    pub notes: Vec<String>,
    /// A detached helper reloads the caller's own job after the reply.
    pub reload_pending: bool,
}

/// This process and its parent: the service's own front door runs as the job.
#[derive(Clone, Copy, Debug)]
pub struct Me {
    pub pid: u32,
    pub ppid: u32,
}

impl Me {
    pub fn current() -> Self {
        Self {
            pid: std::process::id(),
            ppid: nix::unistd::getppid().as_raw().unsigned_abs(),
        }
    }
}

/// Everything a run resolved once: roots, guard and manager, built by the gate.
pub struct Setup {
    pub roots: InstallRoots,
    pub guard: Guard,
    pub manager: Box<dyn ServiceManager>,
    pub env: HashMap<String, String>,
    pub exe: PathBuf,
}

impl Setup {
    pub fn from_env(env: &HashMap<String, String>, exe: &Path) -> Result<Self, String> {
        let roots = InstallRoots::resolve(env).map_err(|e| e.to_string())?;
        let guard = crate::gate::guard_for(env, exe, &roots)?;
        let manager = crate::gate::manager_for(env, &guard, &roots, exe);
        Ok(Self {
            roots,
            guard,
            manager,
            env: env.clone(),
            exe: exe.to_path_buf(),
        })
    }

    pub fn service(&self) -> Service<'_> {
        Service::new(
            &self.roots,
            &self.guard,
            self.manager.as_ref(),
            &self.env,
            &self.exe,
        )
    }
}

/// `service.status`: whether a registration exists, and the job's running state and pid. A
/// manager that refuses (a development binary, temporary roots) reads as not running; no tool
/// runs in that case.
pub fn status_brief(env: &HashMap<String, String>) -> (bool, bool, Option<u32>) {
    let Ok(exe) = std::env::current_exe().and_then(|p| p.canonicalize()) else {
        return (false, false, None);
    };
    let Ok(setup) = Setup::from_env(env, &exe) else {
        return (false, false, None);
    };
    let svc = setup.service();
    let installed = svc.file().is_file();
    match setup.manager.state(&setup.roots.service_label) {
        Ok(state) if state.running => (installed, true, state.pid),
        _ => (installed, false, None),
    }
}

type Probe<'a> = &'a (dyn Fn(u16, Duration) -> Health + Sync);

/// One service, ready to act. The public fields are test seams with real defaults.
pub struct Service<'a> {
    pub roots: &'a InstallRoots,
    pub guard: &'a Guard,
    pub manager: &'a dyn ServiceManager,
    pub env: &'a HashMap<String, String>,
    pub exe: &'a Path,
    pub port: u16,
    pub me: Me,
    /// How long install waits for "running and healthy".
    pub wait: Duration,
    pub poll: Duration,
    pub probe: Probe<'a>,
    /// Starts the detached helper that reloads the caller's own job.
    pub spawn_reload: &'a (dyn Fn(&reload::Reload) -> io::Result<()> + Sync),
    pub now: u64,
}

fn same_path(a: &Path, b: &Path) -> bool {
    a == b
        || match (fs::canonicalize(a), fs::canonicalize(b)) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        }
}

impl<'a> Service<'a> {
    pub fn new(
        roots: &'a InstallRoots,
        guard: &'a Guard,
        manager: &'a dyn ServiceManager,
        env: &'a HashMap<String, String>,
        exe: &'a Path,
    ) -> Self {
        let port = env
            .get("PACER_PORT")
            .and_then(|p| p.trim().parse().ok())
            .unwrap_or(DEFAULT_PORT);
        #[cfg(feature = "test-seams")]
        let wait = env
            .get("PACER_TEST_SERVICE_WAIT_MS")
            .and_then(|v| v.parse().ok())
            .map_or(Duration::from_secs(10), Duration::from_millis);
        #[cfg(not(feature = "test-seams"))]
        let wait = Duration::from_secs(10);
        Self {
            roots,
            guard,
            manager,
            env,
            exe,
            port,
            me: Me::current(),
            wait,
            poll: Duration::from_millis(200),
            probe: &health::probe,
            spawn_reload: &|r| reload::spawn(r),
            now: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
        }
    }

    fn label(&self) -> &str {
        &self.roots.service_label
    }

    pub fn file(&self) -> PathBuf {
        if self.plist() {
            self.roots.plist(self.label())
        } else {
            self.roots.unit(&format!("{}.service", self.label()))
        }
    }

    pub fn log_path(&self) -> PathBuf {
        self.roots.logs_dir().join("serve.log")
    }

    /// A launchd plist for launchd, a systemd user unit for systemd; the platform's for the Fake.
    fn plist(&self) -> bool {
        match self.manager.kind() {
            "launchd" => true,
            "systemd" => false,
            _ => cfg!(target_os = "macos"),
        }
    }

    /// The program is a pacer executable by what it resolves to as well as by its name, so a
    /// link called `pacer` cannot run a shell or `env`.
    fn check_program(&self, path: &Path) -> Result<PathBuf, Failure> {
        let resolved = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        if resolved
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("pacer"))
        {
            return Ok(resolved);
        }
        Err(Failure::NotAllowed(format!(
            "{} resolves to {}, which is not a pacer executable",
            path.display(),
            resolved.display()
        )))
    }

    /// The program the registration will run: `PACER_BIN`, else the installed command link when
    /// this is it, else the running executable. A development build is refused without
    /// `PACER_BIN`.
    pub fn executable(&self) -> Result<PathBuf, Failure> {
        if let Some(bin) = self.env.get("PACER_BIN").filter(|v| !v.is_empty()) {
            let bin = PathBuf::from(bin);
            if !bin.is_absolute() {
                return Err(Failure::NotAllowed(format!(
                    "PACER_BIN must be an absolute path, got {}",
                    bin.display()
                )));
            }
            let resolved = self.check_program(&bin)?;
            // `PACER_BIN` is inherited by every session a development pacer starts, so it can
            // name a development build: refused unless the real install was asked for.
            let allowed = self.env.get(ALLOW_ENV).is_some_and(|v| v == "1");
            let home = account_home().unwrap_or_else(|_| self.roots.home.clone());
            if !allowed
                && (is_dev_binary(&resolved, &home) || is_dev_binary(&resolved, &self.roots.home))
            {
                return Err(Failure::NotAllowed(format!(
                    "Refusing development service command: PACER_BIN {} resolves to a development build ({}).",
                    bin.display(),
                    resolved.display()
                )));
            }
            return Ok(bin);
        }
        let home = account_home().unwrap_or_else(|_| self.roots.home.clone());
        if is_dev_binary(self.exe, &home) || is_dev_binary(self.exe, &self.roots.home) {
            return Err(Failure::NotAllowed(DEV_REFUSAL.into()));
        }
        let exe = if same_path(self.exe, &self.roots.cli) {
            self.roots.cli.clone()
        } else {
            self.exe.to_path_buf()
        };
        self.check_program(&exe)?;
        Ok(exe)
    }

    /// `PATH` for the service: this process's absolute entries, the directory of each detected
    /// agent CLI, and the install directory.
    pub fn service_path(&self) -> String {
        let search = self.env.get("PATH").cloned().unwrap_or_default();
        let mut dirs: Vec<String> = search
            .split(':')
            .filter(|d| Path::new(d).is_absolute())
            .map(str::to_owned)
            .collect();
        for names in crate::AGENT_BINS {
            if let Some(found) = names.iter().find_map(|n| crate::which(n, &search))
                && let Some(dir) = Path::new(&found).parent()
            {
                dirs.push(dir.display().to_string());
            }
        }
        dirs.push(self.roots.bin_dir.display().to_string());
        let mut seen = std::collections::HashSet::new();
        dirs.retain(|d| seen.insert(d.clone()));
        dirs.join(":")
    }

    fn definition(&self, exe: &Path) -> ServiceDef {
        let mut env = BTreeMap::from([
            ("HOME".to_owned(), self.roots.home.display().to_string()),
            ("PATH".to_owned(), self.service_path()),
            (
                "PACER_HOME".to_owned(),
                self.roots.pacer_home.display().to_string(),
            ),
        ]);
        if let Some(port) = self.env.get("PACER_PORT").filter(|v| !v.is_empty()) {
            env.insert("PACER_PORT".into(), port.clone());
        }
        ServiceDef {
            label: self.label().to_owned(),
            argv: vec![exe.display().to_string(), "serve".into()],
            env,
            log: self.log_path().display().to_string(),
        }
    }

    fn render(&self, def: &ServiceDef) -> Result<String, Failure> {
        if self.plist() {
            render::render_plist(def)
        } else {
            render::render_unit(def)
        }
        .map_err(|e| Failure::NotAllowed(e.to_string()))
    }

    /// The registration file now: its text, and its parsed form when it is one this build
    /// wrote. A file without the pacer marker is not ours.
    fn existing(&self) -> Result<Option<(String, Option<ServiceDef>)>, Failure> {
        let file = self.file();
        let Ok(text) = fs::read_to_string(&file) else {
            return Ok(None);
        };
        if !text.contains(MARKER) {
            return Err(Failure::NotAllowed(format!(
                "{} is not a pacer registration; left unchanged",
                file.display()
            )));
        }
        // Read leniently: a file TypeScript wrote still names its owner.
        let def = if self.plist() {
            render::parse_plist(&text)
        } else {
            render::parse_unit_lenient(&text, self.label())
        };
        Ok(Some((text, def.ok())))
    }

    fn check_owner(
        &self,
        existing: Option<&(String, Option<ServiceDef>)>,
        loaded: bool,
    ) -> Result<(), Failure> {
        let conflict = |home: String, port: u16| {
            Failure::Conflict(format!(
                "Another pacer (PACER_HOME {home}, port {port}) owns the login service. Stop it with \"pacer service uninstall\" from that pacer, or rerun with --replace."
            ))
        };
        match existing {
            Some((_, Some(def))) => {
                let home = def
                    .env
                    .get("PACER_HOME")
                    .filter(|v| !v.is_empty())
                    .map_or_else(|| self.roots.home.join(".pacer"), PathBuf::from);
                let port = def
                    .env
                    .get("PACER_PORT")
                    .and_then(|p| p.trim().parse().ok())
                    .unwrap_or(DEFAULT_PORT);
                if same_path(&home, &self.roots.pacer_home) && port == self.port {
                    Ok(())
                } else {
                    Err(conflict(home.display().to_string(), port))
                }
            }
            Some((_, None)) => Err(Failure::Conflict(format!(
                "{} is a pacer registration this build cannot read, so its owner cannot be told. Rerun with --replace to take it over.",
                self.file().display()
            ))),
            None if loaded => Err(Failure::Conflict(format!(
                "A service named {} is loaded but its registration file is missing, so its owner cannot be told. Rerun with --replace to take it over.",
                self.label()
            ))),
            None => Ok(()),
        }
    }

    fn backup(&self, text: &str) -> Result<(), Failure> {
        let dir = self.roots.pacer_home.join("backups/service");
        atomic::ensure_dir(self.guard, &dir, 0o700)?;
        let ext = if self.plist() { "plist" } else { "service" };
        let name = format!("{}.{}-{}.{ext}", self.label(), self.now, self.me.pid);
        atomic::write_atomic(self.guard, &dir.join(name), text.as_bytes(), 0o600)?;
        Ok(())
    }

    /// Install or replace the registration and bring the job up.
    pub fn install(&self, replace: bool) -> Result<InstallReport, Failure> {
        let exe = self.executable()?;
        self.guard
            .check_label(self.label(), "register the service")
            .map_err(|e| Failure::NotAllowed(e.to_string()))?;
        let file = self.file();
        // The lock comes before anything is read, so two installs cannot both decide on the
        // same state.
        let _lock = lock::acquire(self.guard, self.roots)?;
        let state = self.manager.state(self.label())?;
        let existing = self.existing()?;
        if existing.is_none() && state.loaded && replace {
            // Nothing says how to start the old job again if the new one fails.
            return Err(Failure::NotAllowed(format!(
                "A service named {} is loaded but has no registration file at {}, so --replace could not put it back if the new service fails. Stop it yourself (launchctl bootout, or systemctl --user disable --now), then install again.",
                self.label(),
                file.display()
            )));
        }
        if !replace {
            self.check_owner(existing.as_ref(), state.loaded)?;
        }
        let def = self.definition(&exe);
        let text = self.render(&def)?;
        atomic::ensure_dir(self.guard, &self.roots.logs_dir(), 0o700)?;
        atomic::ensure_dir(self.guard, file.parent().unwrap_or(Path::new("/")), 0o755)?;
        let old = existing.map(|(text, _)| text);
        if let Some(old) = &old {
            self.backup(old)?;
        }
        // The service cannot boot its own job out and back in: its helper does it after the
        // reply. Sessions it started inherit its environment but are not the job, so the
        // manager's pid for the job is what counts.
        // On systemd too: `disable --now` would stop this very process.
        let from_inside = state
            .pid
            .is_some_and(|pid| pid == self.me.pid || pid == self.me.ppid);
        atomic::write_atomic(self.guard, &file, text.as_bytes(), 0o644)?;
        if from_inside {
            return self.reload_from_inside(&file, old.as_deref());
        }
        let restore = |why: String, activated: bool| {
            self.rollback(why, &file, old.as_deref(), &state, activated)
        };
        if state.loaded
            && let Err(error) = self.manager.bootout(self.label())
        {
            return Err(restore(
                format!("could not stop the old service: {error}"),
                false,
            ));
        }
        if let Err(error) = self.bootstrap(&file) {
            return Err(restore(
                format!("could not register the service: {error}"),
                true,
            ));
        }
        match self.wait_healthy() {
            Ok(()) => Ok(InstallReport {
                notes: vec![format!(
                    "registered {} naming {}",
                    file.display(),
                    exe.display()
                )],
                reload_pending: false,
            }),
            Err(why) => Err(restore(why, true)),
        }
    }

    /// `bootstrap`, once more after a second when launchd answers "Input/output error".
    fn bootstrap(&self, file: &Path) -> Result<(), ServiceError> {
        match self.manager.bootstrap(self.label(), file) {
            Err(ServiceError::Failed(m)) if m.contains("Input/output error") => {
                std::thread::sleep(Duration::from_secs(1));
                self.manager.bootstrap(self.label(), file)
            }
            other => other,
        }
    }

    fn wait_healthy(&self) -> Result<(), String> {
        let deadline = Instant::now() + self.wait;
        let mut last = None;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match self.status(remaining.max(Duration::from_millis(1))) {
                Ok(s) if s.running && s.healthy => return Ok(()),
                Ok(s) => last = s.warning.or(last),
                Err(error) => last = Some(error.to_string()),
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "{} (waited {} s); see {}",
                    last.unwrap_or_else(|| "the service did not become running and healthy".into()),
                    self.wait.as_secs(),
                    self.log_path().display()
                ));
            }
            std::thread::sleep(
                self.poll
                    .min(deadline.saturating_duration_since(Instant::now())),
            );
        }
    }

    /// Put the old file and the old job back; the error says what failed and what was restored.
    fn rollback(
        &self,
        why: String,
        file: &Path,
        old: Option<&str>,
        before: &JobState,
        activated: bool,
    ) -> Failure {
        let mut notes = Vec::new();
        if activated {
            let _ = self.manager.bootout(self.label());
        }
        // The old registration comes back as this renderer's copy of it: a file TypeScript wrote
        // would not pass the manager's check as it is.
        let mut readable = true;
        let restored = match old {
            Some(old) => {
                let text = self.reregistered(old).unwrap_or_else(|error| {
                    readable = false;
                    notes.push(error.message().to_owned());
                    old.to_owned()
                });
                atomic::write_atomic(self.guard, file, text.as_bytes(), 0o644)
            }
            None => atomic::remove_file(self.guard, file),
        };
        match restored {
            Ok(()) => notes.push("the previous registration was restored".to_owned()),
            Err(error) => notes.push(format!("restoring the old registration failed: {error}")),
        }
        if activated && before.loaded && old.is_some() && readable {
            match self.manager.bootstrap(self.label(), file) {
                Ok(()) => notes.push("the previous service was started again".into()),
                Err(error) => notes.push(format!(
                    "starting the previous service again failed: {error}"
                )),
            }
        }
        Failure::Failed(format!("{why}; {}", notes.join("; ")))
    }

    /// The text that puts a previous registration back: parsed (leniently, for a file
    /// TypeScript wrote), then rendered again by this build.
    pub(super) fn reregistered(&self, old: &str) -> Result<String, Failure> {
        let def = if self.plist() {
            render::parse_plist(old)
        } else {
            render::parse_unit_lenient(old, self.label())
        }
        .map_err(|e| {
            Failure::NotAllowed(format!("the previous registration cannot be read: {e}"))
        })?;
        let bare = |n: &str| n.trim_end_matches(".service").to_owned();
        if bare(&def.label) != bare(self.label()) {
            return Err(Failure::NotAllowed(format!(
                "the previous registration is for {:?}, not {:?}",
                def.label,
                self.label()
            )));
        }
        self.render(&def)
    }

    fn reload_from_inside(&self, file: &Path, old: Option<&str>) -> Result<InstallReport, Failure> {
        let previous = match old {
            Some(old) => {
                let dir = self.roots.pacer_home.join("backups/service");
                let path = dir.join(format!(
                    "{}.reload-{}-{}",
                    self.label(),
                    self.now,
                    self.me.pid
                ));
                atomic::write_atomic(self.guard, &path, old.as_bytes(), 0o600)?;
                Some(path)
            }
            None => None,
        };
        let request = reload::Reload {
            exe: self.exe.to_path_buf(),
            label: self.label().to_owned(),
            file: file.to_path_buf(),
            previous: previous.clone(),
            log: self.log_path(),
            env: self.env.clone(),
        };
        if let Err(error) = (self.spawn_reload)(&request) {
            if let Some(previous) = previous {
                let _ = fs::remove_file(previous);
            }
            return Err(Failure::Failed(format!(
                "The new service registration is saved, but pacer could not reload it: {error}. Quit and reopen the pacer app, or restart your Mac, to load it."
            )));
        }
        Ok(InstallReport {
            notes: vec![RELOAD_AFTER_RETURN.to_owned()],
            reload_pending: true,
        })
    }

    /// Stop the job and remove its registration. Refuses a file that is not pacer's.
    pub fn uninstall(&self) -> Result<(), Failure> {
        let file = self.file();
        if let Ok(text) = fs::read_to_string(&file)
            && !text.contains(MARKER)
        {
            return Err(Failure::NotAllowed(format!(
                "refusing to remove unrecognized service file {}",
                file.display()
            )));
        }
        let state = self.manager.state(self.label())?;
        if state.loaded {
            self.manager.bootout(self.label())?;
        }
        atomic::remove_file(self.guard, &file)?;
        Ok(())
    }

    /// Repair only an owned TS registration. Foreign jobs and unknown formats are never
    /// taken over. `install(false)` retains its backup, lock and activation rollback.
    pub fn migrate_registration(&self) -> Result<bool, Failure> {
        let Some((text, Some(def))) = self.existing()? else {
            return Ok(false);
        };
        let exe = self.executable()?;
        let core = exe.with_file_name("pacer-core");
        let ours = def
            .argv
            .first()
            .is_some_and(|p| same_path(Path::new(p), &exe) || same_path(Path::new(p), &core));
        let stale = def.argv != vec![exe.display().to_string(), "serve".into()]
            || text.contains("<string>Background</string>")
            || (!self.plist() && render::parse_unit(&text).is_err());
        // A process may have died after writing this definition and booting out the
        // old job. Registration bytes alone cannot prove activation completed.
        if !ours || (!stale && self.manager.state(self.label())?.loaded) {
            return Ok(false);
        }
        self.check_owner(Some(&(text, Some(def))), false)?;
        self.install(false)?;
        Ok(true)
    }

    pub fn restart(&self) -> Result<(), Failure> {
        self.guard
            .check_label(self.label(), "restart a service")
            .map_err(ServiceError::from)?;
        if self.migrate_registration()? {
            return Ok(());
        }
        if !self.plist() {
            let file = self.file();
            match fs::read_to_string(&file) {
                Ok(text) => {
                    let next = current_unit_text(&text);
                    if next != text {
                        atomic::write_atomic(self.guard, &file, next.as_bytes(), 0o644)?;
                        self.manager.daemon_reload(self.label())?;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(self.manager.restart(self.label())?)
    }

    /// The registration, the manager's state and the service's own `/health`.
    pub fn status(&self, timeout: Duration) -> Result<Status, Failure> {
        let deadline = Instant::now() + timeout;
        let file = self.file();
        let text = fs::read_to_string(&file).ok();
        let binary_path = text
            .as_deref()
            .and_then(|t| render::binary_in_file(t, self.plist()));
        let state = self.manager.state(self.label())?;
        let health = if state.running && Instant::now() < deadline {
            let left = deadline.saturating_duration_since(Instant::now());
            (self.probe)(self.port, left.min(Duration::from_millis(750)))
        } else {
            Health::default()
        };
        let warning = (health.ok && health.pid != state.pid).then(|| {
            format!(
                "health pid mismatch: manager reports {}, HTTP reports {}",
                state.pid.map_or("none".into(), |p| p.to_string()),
                health.pid.map_or("none".into(), |p| p.to_string())
            )
        });
        let binary_matches = binary_path.as_deref().is_some_and(|b| {
            self.executable()
                .is_ok_and(|exe| same_path(Path::new(b), &exe))
                || same_path(Path::new(b), self.exe)
        });
        Ok(Status {
            installed: text.is_some(),
            loaded: state.loaded,
            running: state.running,
            pid: state.pid,
            health_pid: health.pid,
            warning,
            healthy: health.ok && health.pid == state.pid,
            plist_path: file,
            binary_path,
            binary_matches,
        })
    }
}

/// TypeScript's line-anchored currentUnitText migration for managed units.
fn current_unit_text(text: &str) -> String {
    if !text.contains(MARKER) {
        return text.to_owned();
    }
    // JavaScript's dot and multiline anchors recognize all four line terminators.
    // Split the original text before removal so deletion cannot create new matches.
    let is_lt = |c| matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}');
    let cleaned: String = text
        .split_inclusive(is_lt)
        .filter(|line| !(line.starts_with("KillMode=") && line.ends_with('\n')))
        .collect();
    // The oracle's test accepts any LT or EOF, but its replacement requires LF.
    // A successful test without an LF match must not fall back to [Service].
    let anchor = if cleaned.split_inclusive(is_lt).any(|line| {
        line.strip_prefix("RestartSec=10")
            .is_some_and(|tail| tail.is_empty() || tail.starts_with(is_lt))
    }) {
        "RestartSec=10\n"
    } else {
        "[Service]\n"
    };
    let mut migrated = String::new();
    let mut inserted = false;
    for line in cleaned.split_inclusive(is_lt) {
        migrated.push_str(line);
        if !inserted && line == anchor {
            migrated.push_str("KillMode=process\n");
            inserted = true;
        }
    }
    migrated
}
