//! The service-manager seam: every launchd or systemd call goes through [`ServiceManager`].
//!
//! `Launchd` and `SystemdUser` run the real tools. `Fake` is a file-backed stand-in that exists
//! only under the cargo feature `test-seams`; a build without it
//! does not contain it, so `PACER_TEST_SERVICE_ROOT` is ignored there. All three refuse the real
//! service label through the [`Guard`] before doing anything.
use crate::guard::Guard;
use std::{
    collections::HashMap,
    fmt, io,
    path::{Path, PathBuf},
    process::Command,
};

/// What the manager reports about a job.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JobState {
    pub loaded: bool,
    pub running: bool,
    pub pid: Option<u32>,
}

#[derive(Debug)]
pub enum ServiceError {
    /// The guard refused (real label or real path).
    Refused(crate::guard::GuardError),
    /// The tool failed: what was run and what it said.
    Failed(String),
}

impl fmt::Display for ServiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(error) => error.fmt(f),
            Self::Failed(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for ServiceError {}

impl From<crate::guard::GuardError> for ServiceError {
    fn from(error: crate::guard::GuardError) -> Self {
        Self::Refused(error)
    }
}

impl From<io::Error> for ServiceError {
    fn from(error: io::Error) -> Self {
        Self::Failed(error.to_string())
    }
}

fn non_empty_env<'a>(def: &'a crate::render::ServiceDef, name: &str) -> Option<&'a String> {
    def.env.get(name).filter(|v| !v.is_empty())
}

/// Refuse a registration file whose contents would load or run the real install, whatever
/// `label` says: the manager registers the label *inside* the file. The file must be one
/// pacer's renderer wrote (a plist for `.plist`, a unit otherwise); its label must equal
/// `label` and pass the guard; its program and log paths and its data home must not be real
/// install paths.
pub(crate) fn check_definition(
    guard: &Guard,
    label: &str,
    file: &Path,
) -> Result<(), ServiceError> {
    guard.check_path(file, "register a service from")?;
    let text = std::fs::read_to_string(file)?;
    let is_plist = file.extension().is_some_and(|e| e == "plist");
    let unreadable = |error: &dyn std::fmt::Display| {
        ServiceError::Failed(format!("{}: {error}", file.display()))
    };
    let def = if is_plist {
        crate::render::parse_plist(&text)
    } else {
        crate::render::parse_unit(&text)
    }
    .map_err(|error| unreadable(&error))?;
    // Only pacer's exact rendering is accepted: the parsers read the first match of each key, so
    // a comment, an entity, an extra key or a second assignment could hide what the service
    // manager would actually load.
    let again = if is_plist {
        crate::render::render_plist(&def)
    } else {
        crate::render::render_unit(&def)
    }
    .map_err(|error| unreadable(&error))?;
    if again != text {
        return Err(unreadable(&"not pacer's own rendering of a registration"));
    }
    guard.check_label(&def.label, "register a service labelled")?;
    let strip = |name: &str| name.trim_end_matches(".service").to_owned();
    if strip(&def.label) != strip(label) {
        return Err(ServiceError::Failed(format!(
            "{} registers {:?}, not {label:?}",
            file.display(),
            def.label
        )));
    }
    let program = def.argv.first().ok_or_else(|| unreadable(&"no program"))?;
    // A bare name is resolved through the manager's PATH, which may include the real install.
    // Shell and `env` programs that run another path are for S4.1 to refuse.
    if !Path::new(program).is_absolute() {
        return Err(unreadable(&"the program path is not absolute"));
    }
    // The program is a pacer executable running `serve`, never a shell, `env` or another
    // launcher that would run the real install on its arguments.
    let name = Path::new(program)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    if !name.starts_with("pacer") {
        return Err(unreadable(&"the program is not a pacer executable"));
    }
    // What the program resolves to is a pacer executable too, and not the real install: a link
    // called `pacer` that points at a shell or `env` is a launcher.
    if let Ok(real) = std::fs::canonicalize(program) {
        let target = real.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if !target.starts_with("pacer") {
            return Err(unreadable(
                &"the program resolves to something that is not pacer",
            ));
        }
        guard.check_path(&real, "register a service that runs")?;
    }
    if def.argv.get(1).map(String::as_str) != Some("serve") {
        return Err(unreadable(&"the command is not `serve`"));
    }
    for arg in def.argv.iter().filter(|a| Path::new(a).is_absolute()) {
        guard.check_path(Path::new(arg), "register a service that runs")?;
    }
    // The manager resolves a relative path against the job's directory, not ours: refuse every
    // path the file names unless it is absolute.
    let absolute = |what: &str, value: &str| {
        if Path::new(value).is_absolute() {
            Ok(())
        } else {
            Err(unreadable(&format!("{what} is not an absolute path")))
        }
    };
    absolute("the log path", &def.log)?;
    for name in ["PACER_HOME", "HOME"] {
        if let Some(value) = non_empty_env(&def, name) {
            absolute(name, value)?;
        }
    }
    guard.check_path(Path::new(&def.log), "register a service that logs to")?;
    // The service manager supplies the account's real HOME when the file sets none, so an
    // absent data home means the account's own `.pacer`.
    match (
        non_empty_env(&def, "PACER_HOME"),
        non_empty_env(&def, "HOME"),
    ) {
        (Some(home), _) => {
            guard.check_path(Path::new(home), "register a service whose data home is")?
        }
        (None, Some(home)) => guard.check_path(
            &Path::new(home).join(".pacer"),
            "register a service whose data home is",
        )?,
        (None, None) => guard.check_account_data_home("register a service with no data home")?,
    }
    Ok(())
}

/// Load, unload, restart and inspect one login job.
pub trait ServiceManager: Send + Sync {
    /// `launchd`, `systemd` or `fake`.
    fn kind(&self) -> &'static str;
    /// Register the job described by `definition` (a plist or a unit file) and start it.
    fn bootstrap(&self, label: &str, definition: &Path) -> Result<(), ServiceError>;
    /// Stop the job and remove its registration from the manager (the file stays).
    fn bootout(&self, label: &str) -> Result<(), ServiceError>;
    /// Reload changed registration files before restarting a systemd job.
    fn daemon_reload(&self, label: &str) -> Result<(), ServiceError> {
        let _ = label;
        Ok(())
    }
    /// Restart a loaded job.
    fn restart(&self, label: &str) -> Result<(), ServiceError>;
    fn state(&self, label: &str) -> Result<JobState, ServiceError>;
}

/// A unique label for a test job. Never the real one.
pub fn test_label(nonce: &str) -> String {
    format!("com.pacer.test.{nonce}")
}

/// The gui domain of the current user (`gui/<uid>`).
fn gui_domain() -> String {
    format!("gui/{}", nix::unistd::Uid::current().as_raw())
}

fn run(program: &Path, args: &[String]) -> Result<String, ServiceError> {
    let output = Command::new(program).args(args).output().map_err(|error| {
        ServiceError::Failed(format!("{} {}: {error}", program.display(), args.join(" ")))
    })?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    Err(ServiceError::Failed(format!(
        "{} {} failed ({}): {}",
        program.display(),
        args.join(" "),
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    )))
}

/// macOS launchd, through `launchctl`.
pub struct Launchd {
    guard: Guard,
    program: PathBuf,
}

impl Launchd {
    pub(crate) fn new(_permit: crate::gate::Permit, guard: Guard) -> Self {
        Self {
            guard,
            program: PathBuf::from("/bin/launchctl"),
        }
    }

    /// Use another `launchctl` (a recording stub in tests).
    pub fn with_program(mut self, program: PathBuf) -> Self {
        self.program = program;
        self
    }

    pub(crate) fn bootstrap_args(label: &str, plist: &Path) -> Vec<String> {
        let _ = label;
        vec![
            "bootstrap".into(),
            gui_domain(),
            plist.display().to_string(),
        ]
    }

    pub(crate) fn target(label: &str) -> String {
        format!("{}/{label}", gui_domain())
    }
}

impl ServiceManager for Launchd {
    fn kind(&self) -> &'static str {
        "launchd"
    }

    fn bootstrap(&self, label: &str, plist: &Path) -> Result<(), ServiceError> {
        self.guard.check_label(label, "bootstrap a launchd job")?;
        check_definition(&self.guard, label, plist)?;
        run(&self.program, &Self::bootstrap_args(label, plist)).map(|_| ())
    }

    fn bootout(&self, label: &str) -> Result<(), ServiceError> {
        self.guard.check_label(label, "boot out a launchd job")?;
        run(&self.program, &["bootout".into(), Self::target(label)]).map(|_| ())
    }

    fn restart(&self, label: &str) -> Result<(), ServiceError> {
        self.guard.check_label(label, "restart a launchd job")?;
        run(
            &self.program,
            &["kickstart".into(), "-k".into(), Self::target(label)],
        )
        .map(|_| ())
    }

    fn state(&self, label: &str) -> Result<JobState, ServiceError> {
        self.guard.check_label(label, "query a launchd job")?;
        let output = Command::new(&self.program)
            .args(["print", &Self::target(label)])
            .output()?;
        if !output.status.success() {
            return Ok(JobState::default());
        }
        Ok(parse_launchctl_print(&String::from_utf8_lossy(
            &output.stdout,
        )))
    }
}

/// `launchctl print` lists `state = running` and `pid = <n>` for a running job.
pub(crate) fn parse_launchctl_print(text: &str) -> JobState {
    let field = |name: &str| {
        text.lines()
            .find_map(|l| l.trim().strip_prefix(name)?.strip_prefix(" = "))
            .map(str::trim)
    };
    JobState {
        loaded: true,
        running: field("state") == Some("running"),
        pid: field("pid").and_then(|p| p.parse().ok()),
    }
}

/// Linux systemd user units, through `systemctl --user`.
pub struct SystemdUser {
    guard: Guard,
    program: PathBuf,
}

impl SystemdUser {
    pub(crate) fn new(_permit: crate::gate::Permit, guard: Guard) -> Self {
        Self {
            guard,
            program: PathBuf::from("systemctl"),
        }
    }

    pub fn with_program(mut self, program: PathBuf) -> Self {
        self.program = program;
        self
    }

    fn unit(label: &str) -> String {
        if label.ends_with(".service") {
            label.to_owned()
        } else {
            format!("{label}.service")
        }
    }

    fn systemctl(&self, args: &[&str]) -> Result<String, ServiceError> {
        let args: Vec<String> = ["--user"]
            .into_iter()
            .chain(args.iter().copied())
            .map(Into::into)
            .collect();
        run(&self.program, &args)
    }
}

impl SystemdUser {
    /// The manager's loaded unit is `unit_file` (when given) and has no drop-ins.
    fn verify_loaded(&self, unit: &str, unit_file: Option<&Path>) -> Result<(), ServiceError> {
        let shown = self.systemctl(&["show", unit, "--property=FragmentPath,DropInPaths"])?;
        let get = |name: &str| {
            shown
                .lines()
                .find_map(|l| l.strip_prefix(name)?.strip_prefix('='))
                .unwrap_or("")
                .trim()
        };
        // A vendor drop-in (root-owned, under /usr/lib or /lib) is the distribution's; any other
        // can change the command, and the user's own config directories are writable by anyone
        // running as the user.
        let vendor = |path: &str| {
            let path = Path::new(path);
            !path
                .components()
                .any(|c| c == std::path::Component::ParentDir)
                && (path.starts_with("/usr/lib/systemd/") || path.starts_with("/lib/systemd/"))
        };
        if get("DropInPaths").split_whitespace().any(|p| !vendor(p)) {
            return Err(ServiceError::Failed(format!(
                "refusing {unit}: systemd drop-ins ({}) could override its command",
                get("DropInPaths")
            )));
        }
        if let Some(file) = unit_file {
            let loaded = std::fs::canonicalize(get("FragmentPath"));
            if get("FragmentPath").is_empty() || loaded.ok() != std::fs::canonicalize(file).ok() {
                return Err(ServiceError::Failed(format!(
                    "refusing {unit}: systemd loads {:?}, not {}",
                    get("FragmentPath"),
                    file.display()
                )));
            }
        }
        Ok(())
    }
}

impl ServiceManager for SystemdUser {
    fn kind(&self) -> &'static str {
        "systemd"
    }

    fn bootstrap(&self, label: &str, unit_file: &Path) -> Result<(), ServiceError> {
        let unit = Self::unit(label);
        self.guard.check_label(label, "enable a systemd unit")?;
        self.guard.check_label(&unit, "enable a systemd unit")?;
        check_definition(&self.guard, label, unit_file)?;
        self.systemctl(&["daemon-reload"])?;
        // `enable` acts on the unit in the manager's search path, not on `unit_file`: it must
        // be that very file, with no drop-in that could override what was checked.
        self.verify_loaded(&unit, Some(unit_file))?;
        // The file may have changed since the first look (a reload reads it again).
        check_definition(&self.guard, label, unit_file)?;
        self.systemctl(&["enable", "--now", &unit]).map(|_| ())
    }

    fn bootout(&self, label: &str) -> Result<(), ServiceError> {
        let unit = Self::unit(label);
        self.guard.check_label(label, "disable a systemd unit")?;
        self.guard.check_label(&unit, "disable a systemd unit")?;
        self.systemctl(&["disable", "--now", &unit]).map(|_| ())
    }

    fn daemon_reload(&self, label: &str) -> Result<(), ServiceError> {
        self.guard.check_label(label, "reload a systemd unit")?;
        self.verify_loaded(&Self::unit(label), None)?;
        self.systemctl(&["daemon-reload"]).map(|_| ())
    }

    fn restart(&self, label: &str) -> Result<(), ServiceError> {
        let unit = Self::unit(label);
        self.guard.check_label(label, "restart a systemd unit")?;
        self.guard.check_label(&unit, "restart a systemd unit")?;
        self.verify_loaded(&unit, None)?;
        self.systemctl(&["restart", &unit]).map(|_| ())
    }

    fn state(&self, label: &str) -> Result<JobState, ServiceError> {
        let unit = Self::unit(label);
        self.guard.check_label(label, "query a systemd unit")?;
        self.guard.check_label(&unit, "query a systemd unit")?;
        let shown = self
            .systemctl(&["show", &unit, "--property=LoadState,ActiveState,MainPID"])
            .unwrap_or_default();
        let get = |name: &str| {
            shown
                .lines()
                .find_map(|l| l.strip_prefix(name)?.strip_prefix('='))
                .unwrap_or("")
        };
        let pid: u32 = get("MainPID").parse().unwrap_or(0);
        Ok(JobState {
            loaded: get("LoadState") == "loaded",
            running: get("ActiveState") == "active",
            pid: (pid != 0).then_some(pid),
        })
    }
}

/// The environment variable that selects the [`Fake`] manager, honoured only with `test-seams`.
pub const TEST_SERVICE_ROOT_ENV: &str = "PACER_TEST_SERVICE_ROOT";

/// `test-seams` builds only: make the Fake act as `launchd` or `systemd` (registration format,
/// and what code that tells the two apart does).
#[cfg(feature = "test-seams")]
pub const TEST_SERVICE_KIND_ENV: &str = "PACER_TEST_SERVICE_KIND";

/// `test-seams` builds only: the `launchctl` and `systemctl` to run instead of the system's.
#[cfg(feature = "test-seams")]
pub const TEST_LAUNCHCTL_ENV: &str = "PACER_TEST_LAUNCHCTL";
#[cfg(feature = "test-seams")]
pub const TEST_SYSTEMCTL_ENV: &str = "PACER_TEST_SYSTEMCTL";

/// The manager for this process: the platform's, or the Fake when the `test-seams` build has
/// `PACER_TEST_SERVICE_ROOT` set. A build without the feature never reads the variable.
pub(crate) fn service_manager(
    permit: crate::gate::Permit,
    guard: Guard,
    env: &HashMap<String, String>,
) -> Box<dyn ServiceManager> {
    #[cfg(feature = "test-seams")]
    if let Some(root) = env.get(TEST_SERVICE_ROOT_ENV).filter(|v| !v.is_empty()) {
        let fake = fake::Fake::new(guard, PathBuf::from(root));
        return Box::new(match env.get(TEST_SERVICE_KIND_ENV).map(String::as_str) {
            Some("systemd") => fake.with_kind("systemd"),
            Some("launchd") => fake.with_kind("launchd"),
            _ => fake,
        });
    }
    let _ = env;
    // Test builds can point the tools at recording stubs, so a test can prove they never ran.
    #[cfg(feature = "test-seams")]
    let tool = |name: &str| env.get(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    if cfg!(target_os = "macos") {
        let manager = Launchd::new(permit, guard);
        #[cfg(feature = "test-seams")]
        let manager = match tool(TEST_LAUNCHCTL_ENV) {
            Some(program) => manager.with_program(program),
            None => manager,
        };
        Box::new(manager)
    } else {
        let manager = SystemdUser::new(permit, guard);
        #[cfg(feature = "test-seams")]
        let manager = match tool(TEST_SYSTEMCTL_ENV) {
            Some(program) => manager.with_program(program),
            None => manager,
        };
        Box::new(manager)
    }
}

/// True when this build contains the Fake manager.
pub const FAKE_COMPILED_IN: bool = cfg!(feature = "test-seams");

#[cfg(feature = "test-seams")]
pub mod fake;

#[cfg(test)]
mod tests;
