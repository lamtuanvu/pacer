//! The throwaway world a scenario runs in.
use crate::{
    guard,
    http::{self, HttpReply, SseReader},
    rpc::Rpc,
    stub::Recipe,
};
use nix::{
    sys::signal::{Signal, killpg},
    unistd::Pid,
};
use pacer_foundation::core_off::SKIP_PREFIX;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader},
    os::unix::{fs::PermissionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// `PACER_CORE=off`: no TypeScript core exists. A tripwire guards `PACER_CORE_ARGV`.
    CoreOff,
    /// `PACER_CORE_ARGV` names `pacer-fake-core`, which answers every forwarded request.
    CoreOn,
}

#[derive(Debug, Clone)]
pub struct Opts {
    pub mode: Mode,
    /// Written to `$PACER_HOME/strategy.yaml` before anything starts.
    pub strategy_yaml: Option<String>,
}

impl Opts {
    pub fn core_off() -> Self {
        Self {
            mode: Mode::CoreOff,
            strategy_yaml: None,
        }
    }
    pub fn core_on() -> Self {
        Self {
            mode: Mode::CoreOn,
            strategy_yaml: None,
        }
    }
}

/// A finished CLI run.
#[derive(Debug)]
pub struct Output {
    /// The exit code; `-1` when a signal ended the process.
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// A long-running CLI process. Drop always stops and reaps its owned group.
pub struct CliProcess {
    child: Child,
}
impl CliProcess {
    pub fn pid(&self) -> u32 {
        self.child.id()
    }
    pub fn wait(&mut self, timeout: Duration) -> Option<i32> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Ok(Some(status)) = self.child.try_wait() {
                release_group(self.child.id());
                return Some(status.code().unwrap_or(-1));
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
impl Drop for CliProcess {
    fn drop(&mut self) {
        kill_group(&mut self.child);
    }
}

/// A running `pacer serve`.
pub struct Service {
    pub port: u16,
    pub token: String,
    pub pid: u32,
    child: Child,
}

impl Service {
    pub fn child_mut(&mut self) -> &mut Child {
        &mut self.child
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        kill_group(&mut self.child);
    }
}

pub struct Sandbox {
    root: tempfile::TempDir,
    mode: Mode,
    pacer: PathBuf,
    fake_core: PathBuf,
    stub_agent: PathBuf,
    marker: PathBuf,
    tripwire: PathBuf,
    pgids: Arc<Mutex<Vec<i32>>>,
    logs: Arc<Mutex<Vec<PathBuf>>>,
    allowed_skips: Vec<String>,
    extra_env: Vec<(String, String)>,
    cwd: Option<PathBuf>,
}

/// Process groups this harness created whose leader it has not reaped yet. A group is only
/// signalled while it is listed here: once the leader is reaped its pid can be reused, and a
/// signal to that group would hit somebody else.
static OWNED_GROUPS: Mutex<Vec<i32>> = Mutex::new(Vec::new());

fn owned_groups() -> std::sync::MutexGuard<'static, Vec<i32>> {
    OWNED_GROUPS.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn register_group(child: &Child) {
    if let Ok(pid) = i32::try_from(child.id()) {
        owned_groups().push(pid);
    }
}

/// Stops owning `pid`'s group; true when it was still owned.
pub(crate) fn release_group(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    let mut groups = owned_groups();
    let before = groups.len();
    groups.retain(|group| *group != pid);
    groups.len() != before
}

/// SIGKILLs the child's whole process group while the harness still owns it, then reaps it.
pub(crate) fn kill_group(child: &mut Child) {
    if release_group(child.id())
        && let Ok(pid) = i32::try_from(child.id())
    {
        let _ = killpg(Pid::from_raw(pid), Signal::SIGKILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// `<target>/debug`, found from the running test executable (`<target>/debug/deps/<test>`).
fn debug_dir() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_else(|e| panic!("no current exe: {e}"));
    exe.parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .unwrap_or_else(|| panic!("cannot place {} in a target directory", exe.display()))
}

/// The `pacer` under test: `PACER_ACCEPTANCE_PACER`, else `<target>/debug/pacer`, brought up to
/// date once per process so a stale binary can never answer for the tree. A `test-seams` harness
/// builds `pacer` with its seams and runs a private copy (`pacer-test-seams`), so a concurrent
/// plain build of the same target directory cannot swap the binary under a running suite.
fn locate_pacer() -> PathBuf {
    static BUILT: std::sync::Once = std::sync::Once::new();
    if let Some(path) = std::env::var_os("PACER_ACCEPTANCE_PACER") {
        return guarded(Path::new(&path));
    }
    BUILT.call_once(|| {
        let mut build = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
        // The developer's own PACER_* settings must not steer the build under test.
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("PACER_") {
                build.env_remove(key);
            }
        }
        build.args(["build", "-p", "pacer"]);
        #[cfg(feature = "test-seams")]
        build.args(["--features", "test-seams"]);
        let status = build
            .status()
            .unwrap_or_else(|e| panic!("cannot run cargo build -p pacer: {e}"));
        assert!(status.success(), "cargo build -p pacer failed");
        // Copy, then rename over the old copy: a process still running the old one keeps it.
        #[cfg(feature = "test-seams")]
        {
            let partial = debug_dir().join(format!("{PACER_BIN}.{}.tmp", std::process::id()));
            std::fs::copy(debug_dir().join("pacer"), &partial)
                .and_then(|_| std::fs::rename(&partial, debug_dir().join(PACER_BIN)))
                .unwrap_or_else(|e| panic!("cannot copy the seam build: {e}"));
        }
    });
    guarded(&debug_dir().join(PACER_BIN))
}

#[cfg(feature = "test-seams")]
const PACER_BIN: &str = "pacer-test-seams";
#[cfg(not(feature = "test-seams"))]
const PACER_BIN: &str = "pacer";

/// Refuses a binary override that resolves into the real install or outside this build tree.
fn guarded(path: &Path) -> PathBuf {
    #[allow(deprecated)]
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .or_else(std::env::home_dir)
        .unwrap_or_default();
    let target = debug_dir()
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let allow_real = std::env::var("PACER_ALLOW_REAL_INSTALL").as_deref() == Ok("1");
    guard::check_binary(path, &home, &[target, workspace], allow_real)
        .unwrap_or_else(|error| panic!("real-install guard: {error}"))
}

fn sibling(name: &str) -> PathBuf {
    let path = debug_dir().join(name);
    assert!(
        path.is_file(),
        "{} is missing; build it with `cargo build -p pacer-acceptance`",
        path.display()
    );
    guarded(&path)
}

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Acceptance")
        .env("GIT_AUTHOR_EMAIL", "acceptance@example.invalid")
        .env("GIT_COMMITTER_NAME", "Acceptance")
        .env("GIT_COMMITTER_EMAIL", "acceptance@example.invalid")
        .output()
        .unwrap_or_else(|e| panic!("cannot run git {args:?}: {e}"));
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn write_script(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap_or_else(|e| panic!("cannot write {}: {e}", path.display()));
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
        .unwrap_or_else(|e| panic!("cannot chmod {}: {e}", path.display()));
}

impl Sandbox {
    pub fn new(opts: Opts) -> Self {
        Self::create(opts, false)
    }

    /// A sandbox for an in-process domain tick with injected effects. It keeps
    /// the normal stubs and core tripwire, but never builds the service binary.
    /// CLI/service methods are unavailable (their executable path is absent).
    pub fn for_library(opts: Opts) -> Self {
        Self::create(opts, true)
    }

    fn create(opts: Opts, library: bool) -> Self {
        let root = tempfile::tempdir().unwrap_or_else(|e| panic!("cannot make a sandbox: {e}"));
        let base = root.path();
        for dir in ["home", "pacer-home", "stubs", "repo", "origin.git"] {
            std::fs::create_dir_all(base.join(dir))
                .unwrap_or_else(|e| panic!("cannot create {dir}: {e}"));
        }
        let (fake_core, stub_agent) = (sibling("pacer-fake-core"), sibling("pacer-stub-agent"));
        // A repository with one commit and a bare origin it has pushed to.
        git(&base.join("origin.git"), &["init", "--bare", "-b", "main"]);
        let repo = base.join("repo");
        git(&repo, &["init", "-b", "main"]);
        std::fs::write(repo.join("README.md"), "acceptance\n")
            .unwrap_or_else(|e| panic!("cannot write README: {e}"));
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "init"]);
        let origin = base.join("origin.git");
        git(
            &repo,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        git(&repo, &["push", "-u", "origin", "main"]);
        // Never reach the real desktop notifier: recording stubs for every OS notification
        // command sit first on the sandbox PATH. A scenario can overwrite them (`stub_script`).
        let notify_log = base.join("os-notifications.log");
        for name in ["osascript", "notify-send"] {
            write_script(
                &base.join("stubs").join(name),
                &format!(
                    "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\" >> '{}'; done\nexit 0\n",
                    notify_log.display()
                ),
            );
        }
        if let Some(yaml) = &opts.strategy_yaml {
            std::fs::write(base.join("pacer-home/strategy.yaml"), yaml)
                .unwrap_or_else(|e| panic!("cannot write strategy.yaml: {e}"));
        }
        // The tripwire: running it is the failure. It names the marker it leaves behind.
        let marker = base.join("core-spawned");
        let tripwire = base.join("tripwire.sh");
        write_script(
            &tripwire,
            &format!(
                "#!/bin/sh\necho spawned > '{}'\nexit 99\n",
                marker.display()
            ),
        );
        let pacer = if library {
            base.join("no-service-binary")
        } else {
            locate_pacer()
        };
        Self {
            root,
            mode: opts.mode,
            pacer,
            fake_core,
            stub_agent,
            marker,
            tripwire,
            pgids: Arc::default(),
            logs: Arc::default(),
            allowed_skips: Vec::new(),
            extra_env: Vec::new(),
            cwd: None,
        }
    }

    /// Adds or replaces one variable for every process started afterwards.
    pub fn set_env(&mut self, key: &str, value: &str) {
        self.extra_env.retain(|(k, _)| k != key);
        self.extra_env.push((key.into(), value.into()));
    }

    /// Runs the pacer binary from `dir` instead of the repository (an executor's worktree).
    pub fn set_cwd(&mut self, dir: PathBuf) {
        self.cwd = Some(dir);
    }

    /// Removes one variable set with `set_env`, for every process started afterwards.
    pub fn unset_env(&mut self, key: &str) {
        self.extra_env.retain(|(k, _)| k != key);
    }

    /// Installs an executable `script` named `name` on the sandbox `PATH`, ahead of the system tools.
    pub fn stub_script(&self, name: &str, script: &str) {
        write_script(&self.root.path().join("stubs").join(name), script);
    }

    /// The directory holding the sandbox `PATH` stubs.
    pub fn stubs_dir(&self) -> PathBuf {
        self.root.path().join("stubs")
    }

    /// A scratch directory inside the sandbox.
    pub fn scratch(&self, name: &str) -> PathBuf {
        let dir = self.root.path().join(name);
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("cannot create {name}: {e}"));
        dir
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }
    /// The pacer binary every scenario runs (a service registration names it).
    pub fn pacer_bin(&self) -> &std::path::Path {
        &self.pacer
    }
    /// Run this sandbox from an owned copy of the already guarded build. Self-update
    /// scenarios may replace this copy, never the shared Cargo output or another install. It has
    /// no `pacer-assistant-pacer` beside it, whatever a workspace build left beside the original.
    pub fn use_install_copy(&mut self) -> PathBuf {
        let install = self.scratch("install").join("pacer");
        std::fs::copy(&self.pacer, &install)
            .unwrap_or_else(|e| panic!("cannot make disposable install copy: {e}"));
        self.pacer = install.clone();
        install
    }

    pub fn home(&self) -> PathBuf {
        self.root.path().join("home")
    }
    pub fn pacer_home(&self) -> PathBuf {
        self.root.path().join("pacer-home")
    }
    pub fn repo(&self) -> PathBuf {
        self.root.path().join("repo")
    }
    pub fn origin(&self) -> PathBuf {
        self.root.path().join("origin.git")
    }
    /// The file the tripwire writes when something starts the TypeScript core.
    pub fn marker(&self) -> &Path {
        &self.marker
    }
    pub fn marker_present(&self) -> bool {
        self.marker.exists()
    }

    /// The cleared environment every child runs with.
    fn env(&self) -> Vec<(String, String)> {
        let stubs = self.root.path().join("stubs");
        let path = format!("{}:/usr/bin:/bin:/usr/sbin:/sbin", stubs.display());
        let core_argv = match self.mode {
            Mode::CoreOff => json!([self.tripwire]),
            Mode::CoreOn => json!([self.fake_core]),
        };
        let mut env = vec![
            ("PATH".into(), path),
            ("HOME".into(), self.home().to_string_lossy().into_owned()),
            (
                "PACER_HOME".into(),
                self.pacer_home().to_string_lossy().into_owned(),
            ),
            ("PACER_CORE_ARGV".into(), core_argv.to_string()),
            ("PACER_DISCOVERY".into(), "off".into()),
            ("PACER_LOGIN_ENV".into(), "off".into()),
            ("PACER_NO_SELF_REPAIR".into(), "1".into()),
            // Nothing in a sandbox contacts the release host; a scenario that points
            // PACER_RELEASE_BASE at a fixture sets this to "0".
            ("PACER_NO_UPDATE_CHECK".into(), "1".into()),
            ("PACER_SERVE_ANNOUNCE".into(), "1".into()),
            ("GIT_CONFIG_GLOBAL".into(), "/dev/null".into()),
            // Never run the user's login shell: its PATH would put real agent CLIs first.
            ("PACER_LOGIN_ENV".into(), "off".into()),
            // Control sockets live under the sandbox, never in the shared `/tmp/pacer-<uid>`.
            (
                "PACER_RUNTIME_DIR".into(),
                self.root.path().join("rt").to_string_lossy().into_owned(),
            ),
        ];
        if self.mode == Mode::CoreOff {
            env.push(("PACER_CORE".into(), "off".into()));
        }
        env.extend(self.extra_env.iter().cloned());
        // The stub directory stays first even when a scenario sets its own PATH.
        let stubs = stubs.display().to_string();
        for (key, value) in &mut env {
            if key == "PATH" && !value.starts_with(&format!("{stubs}:")) {
                *value = format!("{stubs}:{value}");
            }
        }
        env
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(&self.pacer);
        command
            .args(args)
            .env_clear()
            .envs(self.env())
            .current_dir(self.cwd.clone().unwrap_or_else(|| self.repo()))
            .process_group(0);
        command
    }

    /// A fresh stderr log for a long-running child; `Drop` scans it for the core-off skip line.
    fn stderr_log(&self, what: &str) -> Stdio {
        let mut logs = self.logs.lock().unwrap_or_else(|e| e.into_inner());
        let path = self
            .root
            .path()
            .join(format!("stderr-{what}-{}.log", logs.len()));
        let file = std::fs::File::create(&path)
            .unwrap_or_else(|e| panic!("cannot create {}: {e}", path.display()));
        logs.push(path);
        Stdio::from(file)
    }

    /// Declares that this scenario expects the core-off attempt `what` (an op, an effect or a
    /// route): the skip line for it no longer fails the sandbox on drop.
    ///
    /// `what` must equal the whole text after the skip prefix (for example `canvas.finding.list` or
    /// `_internal.host-read.parts`); it is never a substring match. An empty string panics, and an
    /// allowance that no skip line matched fails the sandbox on drop, so it cannot go stale.
    pub fn allow_core_reach(&mut self, what: &str) {
        assert!(
            !what.trim().is_empty(),
            "allow_core_reach needs the exact text of the skip it allows"
        );
        self.allowed_skips.push(what.to_owned());
    }

    /// Every stderr line the sandbox's long-running children have written so far.
    pub fn stderr_lines(&self) -> Vec<String> {
        let logs = self.logs.lock().unwrap_or_else(|e| e.into_inner());
        logs.iter()
            .filter_map(|path| std::fs::read_to_string(path).ok())
            .flat_map(|text| text.lines().map(str::to_owned).collect::<Vec<_>>())
            .collect()
    }

    /// The core-off skip lines the sandbox's long-running children have written so far.
    pub fn core_skips(&self) -> Vec<String> {
        let logs = self.logs.lock().unwrap_or_else(|e| e.into_inner());
        logs.iter()
            .filter_map(|path| std::fs::read_to_string(path).ok())
            .flat_map(|text| {
                text.lines()
                    .filter_map(|line| line.strip_prefix(SKIP_PREFIX).map(str::to_owned))
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    fn track(&self, child: &Child) {
        register_group(child);
        if let Ok(pid) = i32::try_from(child.id()) {
            self.pgids
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(pid);
        }
    }

    /// Installs `agent` on the sandbox `PATH`, playing `recipe` when run.
    pub fn stub(&self, agent: &str, recipe: Recipe) {
        let dir = self.root.path().join("stubs");
        let script = dir.join(format!("{agent}.recipe.json"));
        std::fs::write(&script, recipe.to_json().to_string())
            .unwrap_or_else(|e| panic!("cannot write the recipe: {e}"));
        write_script(
            &dir.join(agent),
            &format!(
                "#!/bin/sh\nPACER_STUB_SCRIPT='{}' exec '{}' \"$@\"\n",
                script.display(),
                self.stub_agent.display()
            ),
        );
    }

    /// `pacer serve --port 0`, started and announced.
    pub fn serve(&self) -> Service {
        let mut command = self.command(&["serve", "--port", "0"]);
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(self.stderr_log("serve"))
            .spawn()
            .unwrap_or_else(|e| panic!("cannot start pacer serve: {e}"));
        self.track(&child);
        let stdout = child
            .stdout
            .take()
            .unwrap_or_else(|| panic!("serve has no stdout"));
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            let _ = reader.read_line(&mut line);
            let _ = tx.send(line);
            // Keep draining so the service never blocks on a full pipe.
            let mut sink = String::new();
            while reader.read_line(&mut sink).unwrap_or(0) > 0 {
                sink.clear();
            }
        });
        let line = rx
            .recv_timeout(Duration::from_secs(60))
            .unwrap_or_else(|_| {
                kill_group(&mut child);
                panic!("pacer serve did not announce its port within 60 s")
            });
        let port = serde_json::from_str::<Value>(&line)
            .ok()
            .and_then(|v| v["port"].as_u64())
            .and_then(|p| u16::try_from(p).ok())
            .unwrap_or_else(|| panic!("pacer serve announced {line:?}"));
        let token_file = self.pacer_home().join("token");
        assert!(
            self.wait_until(Duration::from_secs(10), || token_file.exists()),
            "serve wrote no token"
        );
        let token = std::fs::read_to_string(&token_file)
            .unwrap_or_default()
            .trim()
            .to_owned();
        let pid = child.id();
        Service {
            port,
            token,
            pid,
            child,
        }
    }

    /// Start a native service and wait for the first successful status refresh.
    /// The old core-skip trace is absent when status is native; `/health` exposes
    /// the actual scheduler completion. No core reach is allowed by this helper.
    pub fn serve_ready(&self) -> Service {
        let service = self.serve();
        self.wait_status_ready(&service);
        service
    }

    /// Wait for this service's first successful native status tick, without allowing
    /// any core-off reach as a side effect of waiting.
    pub fn wait_status_ready(&self, service: &Service) {
        assert!(
            self.wait_until(Duration::from_secs(30), || {
                let reply = self.http_raw(service, "GET", "/health");
                let health = reply.json();
                let status = &health["runtime"]["loops"]["status"];
                reply.status == 200
                    && health["runtime"]["pid"] == service.pid
                    && status["ok"] == true
                    && status["ticks"].as_u64().is_some_and(|n| n > 0)
            }),
            "native status did not complete its first successful refresh"
        );
    }

    /// An isolated native PTY host, owned by the same process-group drop guard as stdio doors.
    pub fn session(&self, dir: &Path) -> Rpc {
        let child = self
            .command(&["_session", &dir.to_string_lossy()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(self.stderr_log("session"))
            .spawn()
            .unwrap_or_else(|e| panic!("cannot start fixture session: {e}"));
        self.track(&child);
        Rpc::session(child)
    }

    /// `pacer api --stdio`, with its stdin and stdout piped.
    pub fn stdio(&self) -> Rpc {
        let mut command = self.command(&["api", "--stdio"]);
        let child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(self.stderr_log("stdio"))
            .spawn()
            .unwrap_or_else(|e| panic!("cannot start pacer api --stdio: {e}"));
        self.track(&child);
        Rpc::new(child)
    }

    /// Newline-delimited JSON session I/O with a bounded timeout.
    pub fn session_io(&self, id: &str) -> Rpc {
        let child = self
            .command(&["session", "io", id, "--json", "--timeout", "5"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(self.stderr_log("session-io"))
            .spawn()
            .unwrap_or_else(|e| panic!("cannot start session I/O: {e}"));
        self.track(&child);
        Rpc::new(child)
    }

    /// An owned CLI stream for cancellation and line-oriented protocol tests.
    pub fn stream_cli(&self, args: &[&str]) -> Rpc {
        self.mcp_args(args)
    }

    /// Native stdio MCP session, owned and stopped like an API session.
    pub fn mcp(&self) -> Rpc {
        self.mcp_args(&["mcp"])
    }

    /// One-turn assistant tool server, using the same owned stdio process guard.
    pub fn assistant_mcp(&self) -> Rpc {
        self.mcp_args(&["mcp", "--assistant"])
    }

    fn mcp_args(&self, args: &[&str]) -> Rpc {
        let mut command = self.command(args);
        let child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(self.stderr_log("mcp"))
            .spawn()
            .unwrap_or_else(|e| panic!("cannot start pacer mcp: {e}"));
        self.track(&child);
        Rpc::new(child)
    }

    /// `POST /v3/ops/<op>` with `params` against a running service.
    pub fn http(&self, service: &Service, op: &str, params: Value) -> HttpReply {
        http::send(
            "POST",
            &format!("/v3/ops/{op}"),
            service.port,
            &service.token,
            Some(&params.to_string()),
        )
    }

    /// `POST /v3/ops/<op>` presenting `token` instead of the service token.
    pub fn http_with_token(
        &self,
        service: &Service,
        token: &str,
        op: &str,
        params: Value,
    ) -> HttpReply {
        http::send(
            "POST",
            &format!("/v3/ops/{op}"),
            service.port,
            token,
            Some(&params.to_string()),
        )
    }

    /// Any authenticated request.
    pub fn http_raw(&self, service: &Service, method: &str, path: &str) -> HttpReply {
        http::send(method, path, service.port, &service.token, None)
    }

    /// Any authenticated request with extra headers and a binary body.
    pub fn http_request(
        &self,
        service: &Service,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: Option<&[u8]>,
    ) -> HttpReply {
        http::send_with((method, path, service.port, &service.token), headers, body)
    }

    /// Opens `/v3/events`, optionally resuming after `since`.
    pub fn events(&self, service: &Service, since: Option<&str>) -> SseReader {
        let path = match since {
            Some(id) => format!("/v3/events?since={id}"),
            None => "/v3/events".to_owned(),
        };
        SseReader::open(service.port, &service.token, &path)
    }

    /// Runs prompts with a real terminal on stdin, retaining the sandbox environment.
    pub fn cli_tty(&self, args: &[&str], answers: &str) -> Output {
        use std::{fs::File, io::Write, process::Child};
        struct OwnedChild(Option<Child>);
        impl Drop for OwnedChild {
            fn drop(&mut self) {
                if let Some(child) = &mut self.0 {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
        }
        let pty = nix::pty::openpty(None, None).unwrap_or_else(|e| panic!("pty: {e}"));
        let mut master = File::from(pty.master);
        let child = self
            .command(args)
            .stdin(Stdio::from(File::from(pty.slave)))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|e| panic!("tty spawn: {e}"));
        let mut guard = OwnedChild(Some(child));
        master
            .write_all(answers.as_bytes())
            .unwrap_or_else(|e| panic!("tty input: {e}"));
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        let child = guard.0.as_mut().unwrap_or_else(|| unreachable!());
        while child
            .try_wait()
            .unwrap_or_else(|e| panic!("tty wait: {e}"))
            .is_none()
        {
            assert!(
                std::time::Instant::now() < deadline,
                "tty command timed out"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let output = guard
            .0
            .take()
            .unwrap_or_else(|| unreachable!())
            .wait_with_output()
            .unwrap_or_else(|e| panic!("tty output: {e}"));
        Output {
            code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }

    /// Starts a terminal viewer with the supplied private PTY stdin. The returned
    /// guard owns the process even when an assertion fails.
    pub fn terminal_cli(&self, args: &[&str], input: Stdio) -> CliProcess {
        let child = self
            .command(args)
            .stdin(input)
            .stdout(Stdio::null())
            .stderr(self.stderr_log("terminal-cli"))
            .spawn()
            .unwrap_or_else(|e| panic!("cannot start terminal CLI: {e}"));
        self.track(&child);
        CliProcess { child }
    }

    /// Runs a CLI with an owned input handle (for private-PTY caller tests).
    pub fn cli_with_input(&self, args: &[&str], input: Stdio) -> Output {
        let output = self
            .command(args)
            .stdin(input)
            .output()
            .unwrap_or_else(|e| panic!("cannot run CLI: {e}"));
        Output {
            code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }

    /// Certifies `runner` for strict work in the sandbox repository: the host's own canary
    /// (`pacer dispatch probe`, a job) runs the stub Claude, whose guard hook denies the native
    /// subagent tool, and `service` stores the certificate. Waits until the runner reads as
    /// certified. Returns the CLI's output, with exit code 1 when it never did.
    pub fn certify(&self, service: &Service, runner: &str) -> Output {
        let repo = self.repo().to_string_lossy().into_owned();
        let port = service.port.to_string();
        let env = [("PACER_PORT", port.as_str())];
        let started = self.cli_with_env(
            &env,
            &["dispatch", "probe", "--repo", &repo, "--executor", runner],
        );
        if started.code != 0 {
            return started;
        }
        let mut last = started;
        let certified = self.wait_until(Duration::from_secs(60), || {
            let read = self.cli_with_env(&env, &["dispatch", "enforcement", "--repo", &repo]);
            let found = serde_json::from_str::<Value>(&read.stdout).is_ok_and(|v| {
                v["runners"].as_array().into_iter().flatten().any(|row| {
                    row["runner"] == runner && row.to_string().contains("\"state\":\"certified\"")
                })
            });
            last = read;
            found
        });
        if !certified {
            last.code = 1;
        }
        last
    }

    /// Opens an authenticated event stream.
    pub fn sse(&self, service: &Service, path: &str) -> SseReader {
        SseReader::open(service.port, &service.token, path)
    }

    /// Runs one CLI invocation to completion.
    pub fn cli(&self, args: &[&str]) -> Output {
        self.cli_in(&self.repo(), args)
    }

    /// Drives a real terminal using the endpoint oracle's Python PTY helper. Every
    /// prompt has a deadline and the helper reaps its own child process group.
    pub fn cli_pty(&self, args: &[&str], steps: &[(&str, &str)]) -> Output {
        self.cli_pty_in(&self.repo(), args, steps)
    }

    /// Drives a terminal in a selected caller directory.
    pub fn cli_pty_in(&self, cwd: &Path, args: &[&str], steps: &[(&str, &str)]) -> Output {
        let output = Command::new("/usr/bin/python3")
            .args([
                "-c",
                include_str!("cli_pty.py"),
                &serde_json::to_string(steps).unwrap_or_default(),
            ])
            .arg(&self.pacer)
            .args(args)
            .env_clear()
            .envs(self.env())
            .current_dir(cwd)
            .stdin(Stdio::null())
            .output()
            .unwrap_or_else(|e| panic!("cannot run terminal helper: {e}"));
        Output {
            code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }

    /// Runs one CLI invocation to completion from `cwd`.
    /// Runs the CLI with extra variables for this call only (for example `PACER_PORT`, so a test
    /// never depends on what answers on the default port).
    pub fn cli_with_env(&self, extra: &[(&str, &str)], args: &[&str]) -> Output {
        let output = self
            .command(args)
            .envs(extra.iter().copied())
            .current_dir(self.repo())
            .stdin(Stdio::null())
            .output()
            .unwrap_or_else(|e| panic!("cannot run pacer {args:?}: {e}"));
        Output {
            code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }

    pub fn cli_in(&self, cwd: &Path, args: &[&str]) -> Output {
        let output = self
            .command(args)
            .current_dir(cwd)
            .stdin(Stdio::null())
            .output()
            .unwrap_or_else(|e| panic!("cannot run pacer {args:?}: {e}"));
        Output {
            code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }

    /// Runs a planner hook with its payload on stdin, in the sandbox's cleared environment.
    pub fn hook(&self, args: &[&str], input: &str) -> Output {
        use std::io::Write;
        let mut child = self
            .command(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|e| panic!("cannot start hook: {e}"));
        self.track(&child);
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(input.as_bytes());
        }
        let output = child
            .wait_with_output()
            .unwrap_or_else(|e| panic!("cannot wait for hook: {e}"));
        Output {
            code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }

    /// A hook deadline test must reap its own child even when the hook stalls.
    pub fn hook_with_deadline(
        &self,
        args: &[&str],
        input: &str,
        delay: Duration,
        deadline: Duration,
    ) -> Output {
        use std::io::Write;
        let mut child = self
            .command(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|e| panic!("cannot start hook: {e}"));
        self.track(&child);
        let start = Instant::now();
        std::thread::sleep(delay);
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(input.as_bytes());
        }
        while child
            .try_wait()
            .unwrap_or_else(|e| panic!("cannot poll hook: {e}"))
            .is_none()
        {
            if start.elapsed() >= deadline {
                kill_group(&mut child);
                panic!("hook exceeded subprocess deadline {deadline:?}");
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let output = child
            .wait_with_output()
            .unwrap_or_else(|e| panic!("cannot reap hook: {e}"));
        Output {
            code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }

    /// Runs `program` (found on the sandbox `PATH`, so a stub agent) in the repository.
    pub fn run_on_path(&self, program: &str, args: &[&str]) -> Output {
        let output = Command::new(program)
            .args(args)
            .env_clear()
            .envs(self.env())
            .current_dir(self.repo())
            .stdin(Stdio::null())
            .output()
            .unwrap_or_else(|e| panic!("cannot run {program}: {e}"));
        Output {
            code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }

    /// The command lines of every live process in process group `pgid` (a service's pid).
    pub fn group_processes(&self, pgid: u32) -> Vec<String> {
        let output = Command::new("/bin/ps")
            .args(["-A", "-o", "pid=,pgid=,stat=,command="])
            .output()
            .unwrap_or_else(|e| panic!("cannot run ps: {e}"));
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| {
                let mut fields = line.split_whitespace();
                let (_pid, group) = (fields.next()?, fields.next()?);
                let state = fields.next()?;
                // Match pacer_exec::procs::Proc::is_dead: an exited wrapper can
                // remain in ps until the service's asynchronous reaper collects it.
                if matches!(state.chars().next(), Some('Z' | 'E' | 'X')) {
                    return None;
                }
                (group.parse::<u32>().ok()? == pgid).then(|| fields.collect::<Vec<_>>().join(" "))
            })
            .collect()
    }

    /// Polls `predicate` every 50 ms; false when `timeout` passes first.
    pub fn wait_until(&self, timeout: Duration, mut predicate: impl FnMut() -> bool) -> bool {
        let end = Instant::now() + timeout;
        loop {
            if predicate() {
                return true;
            }
            if Instant::now() >= end {
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// Fault-injection points. They exist only in a `test-seams` build of the harness.
#[cfg(feature = "test-seams")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Who {
    Serve,
    Wrapper,
}

/// Where in an attempt the kill lands. The attempt steps arrive with the process layer (S1.4).
#[cfg(feature = "test-seams")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Immediately,
}

#[cfg(feature = "test-seams")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seam {
    Kill { who: Who, after: Step },
}

#[cfg(feature = "test-seams")]
impl Sandbox {
    /// Applies a seam to a running service. `Wrapper` needs the attempt wrapper, which does not exist yet.
    pub fn seam(&self, service: &mut Service, seam: Seam) {
        match seam {
            Seam::Kill {
                who: Who::Serve, ..
            } => kill_group(service.child_mut()),
            Seam::Kill {
                who: Who::Wrapper, ..
            } => panic!("the attempt wrapper does not exist before S1.4"),
        }
    }
}

#[cfg(feature = "test-seams")]
impl Sandbox {
    /// Moves the clock of every service of this sandbox forward by `secs` (a `test-seams`
    /// build reads `<pacer home>/.test-clock-offset-s` on each request). Nothing is restarted.
    pub fn advance_clock(&self, secs: f64) {
        let file = self.pacer_home().join(".test-clock-offset-s");
        let before = std::fs::read_to_string(&file)
            .ok()
            .and_then(|text| text.trim().parse::<f64>().ok())
            .unwrap_or(0.0);
        std::fs::write(&file, format!("{}", before + secs))
            .unwrap_or_else(|e| panic!("cannot write {}: {e}", file.display()));
    }
}

/// Whether `pid` is alive, leads group `pgid` and started at `lstart` (`ps -o lstart=`).
fn leader_is(pid: i64, pgid: i64, lstart: &str) -> bool {
    let Ok(out) = Command::new("/bin/ps")
        .args(["-o", "pgid=,lstart=", "-p", &pid.to_string()])
        .output()
    else {
        return false;
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let mut fields = text.split_whitespace();
    let Some(group) = fields.next().and_then(|g| g.parse::<i64>().ok()) else {
        return false;
    };
    let now = fields.collect::<Vec<_>>().join(" ");
    let recorded = lstart.split_whitespace().collect::<Vec<_>>().join(" ");
    group == pgid && !now.is_empty() && now == recorded
}

impl Sandbox {
    /// Attempt wrappers outlive the service that started them (they are their own session), so
    /// the groups above do not cover them. Kill every wrapper whose command names this sandbox
    /// and every agent group recorded in its run directories.
    fn kill_run_groups(&self) {
        let root = self.root.path().to_string_lossy().into_owned();
        let mut groups = std::collections::BTreeSet::new();
        if let Ok(out) = Command::new("/bin/ps")
            .args(["-A", "-o", "pid=,pgid=,command="])
            .output()
        {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let mut fields = line.split_whitespace();
                let (_pid, pgid) = (fields.next(), fields.next());
                let command = fields.collect::<Vec<_>>().join(" ");
                if command.contains(&root)
                    && let Some(pgid) = pgid.and_then(|g| g.parse::<i32>().ok())
                    && pgid > 1
                {
                    groups.insert(pgid);
                }
            }
        }
        let runs = self.pacer_home().join("runs");
        for task in std::fs::read_dir(runs).into_iter().flatten().flatten() {
            for attempt in std::fs::read_dir(task.path())
                .into_iter()
                .flatten()
                .flatten()
            {
                let child = std::fs::read(attempt.path().join("child"))
                    .ok()
                    .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
                // A recorded group is signalled only while its leader is still the process the
                // wrapper recorded: same pid, same group, same start time. A group that ended
                // has its id free for anybody.
                if let Some(child) = child
                    && let (Some(pid), Some(pgid), Some(lstart)) = (
                        child["pid"].as_i64(),
                        child["pgid"].as_i64(),
                        child["lstart"].as_str(),
                    )
                    && pgid > 1
                    && leader_is(pid, pgid, lstart)
                {
                    groups.insert(pgid as i32);
                }
            }
        }
        for pgid in groups {
            let _ = killpg(Pid::from_raw(pgid), Signal::SIGKILL);
        }
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        // Strays first, so the checks below see the final state of the world. Only groups whose
        // leader is still unreaped are signalled (see `OWNED_GROUPS`).
        for pgid in self
            .pgids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
        {
            if release_group(u32::try_from(pgid).unwrap_or(0)) {
                let _ = killpg(Pid::from_raw(pgid), Signal::SIGKILL);
            }
        }
        self.kill_run_groups();
        if self.mode != Mode::CoreOff || std::thread::panicking() {
            return;
        }
        if self.marker.exists() {
            panic!(
                "tripwire: the TypeScript core was started in a core-off run ({})",
                self.marker.display()
            );
        }
        let skips = self.core_skips();
        let unexpected: Vec<&String> = skips
            .iter()
            .filter(|what| !self.allowed_skips.contains(what))
            .collect();
        assert!(
            unexpected.is_empty(),
            "core-off run tried to reach the TypeScript core and the scenario did not allow it \
             (`allow_core_reach`): {unexpected:?}"
        );
        let unused: Vec<&String> = self
            .allowed_skips
            .iter()
            .filter(|ok| !skips.contains(ok))
            .collect();
        assert!(
            unused.is_empty(),
            "the scenario allowed core-off skips that never happened (`allow_core_reach`): \
             {unused:?}; seen: {skips:?}"
        );
    }
}
