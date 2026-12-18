//! Provider planners (A14): a planner plugin from outside this binary prepares a connect, a
//! refresh or an uninstall, and the engine commits it. As `src/plugins/planner-install.ts` and
//! `planner-resources.ts` (the lease).
//!
//! The plugin never writes: it reads through the host (`capability.fs.read`, `fs.list`), may ask
//! the host to run an admitted integration command (`capability.planner.run`), and returns a
//! prepared plan. The host checks that plan against the lease (roots, declared scopes, the
//! identity of the record, the commands it ran) before anything is staged, then the engine
//! commits it exactly as it commits a compiled-in planner's.
use pacer_agent_connect::fsio::Fs;
use pacer_agent_connect::fsx::sha256_hex;
use pacer_agent_connect::journal::PendingFile;
use pacer_agent_connect::plan::{CmdResult, Plan};
use pacer_agent_connect::record::PlannerRecord;
use pacer_agent_connect::undo::apply_undo;
use pacer_foundation::api::{Code, CoreError};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::Duration,
};

/// A refusal the host gives a plugin's request: the error code and the message it is told.
pub type Refusal = (String, String);
/// Answers one `capability.*` request of the plugin during a call.
pub type Answer<'a> = &'a mut dyn FnMut(&str, Value) -> Result<Value, Refusal>;

/// Reads a missing-or-odd skill file reads as (`NOT_A_REGULAR_FILE` of the plugin SDK).
pub const NOT_A_REGULAR_FILE: &str = "\u{0}pacer:not-a-regular-file\u{0}";
const CHUNK: usize = 262_144;
const MAX_COMMANDS: usize = 64;
const MAX_COMMAND_BYTES: usize = 1_048_576;
const CLEANUP_BUDGET_MS: u64 = 480_000;
const MAX_LIST: usize = 1000;
/// The deadline of `planner.install` and `planner.uninstall`; the read-only methods have 5 s.
pub const WRITE_DEADLINE: Duration = Duration::from_secs(120);
pub const READ_DEADLINE: Duration = Duration::from_secs(5);

/// The deadline of a call. A test-seams build lets a scenario shorten it
/// (`PACER_TEST_SEAM_PLANNER_DEADLINE_MS`); a release build never reads the variable.
fn bounded(deadline: Duration) -> Duration {
    #[cfg(feature = "test-seams")]
    if let Some(ms) = std::env::var("PACER_TEST_SEAM_PLANNER_DEADLINE_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
    {
        return Duration::from_millis(ms);
    }
    deadline
}

/// The planner plugin the lane selected, with what its manifest declares and the person granted.
#[derive(Clone, Debug, Default)]
pub struct Provider {
    pub id: String,
    /// Declared capabilities and their scopes.
    pub capabilities: BTreeMap<String, Vec<String>>,
    pub granted: Vec<String>,
}

impl Provider {
    /// Declared in the manifest and granted by the person.
    pub fn grants(&self, name: &str) -> bool {
        self.capabilities.contains_key(name) && self.granted.iter().any(|g| g == name)
    }
}

/// One call to the provider.
pub struct LaneCall<'a> {
    pub provider: &'a str,
    pub method: &'a str,
    pub params: Value,
    pub deadline: Duration,
    /// What `${ACCOUNT_HOME}` stands for in the plugin's scopes.
    pub account_home: Option<&'a str>,
}

/// The way to a running planner plugin (implemented where plugins run).
pub trait ProviderLane: Send + Sync {
    /// The enabled plugin serving `agent`, if any (state `idle`, `starting` or `ready`).
    fn provider(&self, agent: &str) -> Result<Option<Provider>, CoreError>;
    /// The first enabled plugin serving every one of `agents` (`planner.detect` needs one that
    /// serves them all).
    fn provider_for_all(&self, agents: &[&str]) -> Result<Option<Provider>, CoreError>;
    /// Whether the plugin's declared scopes of `capability` cover `path` (or, for a directory,
    /// something under it).
    fn declares(
        &self,
        provider: &Provider,
        capability: &str,
        path: &str,
        directory: bool,
        account_home: Option<&str>,
    ) -> bool;
    /// The features the plugin negotiated at its hello.
    fn features(&self, provider: &Provider) -> Result<Vec<String>, CoreError>;
    /// Sends one request; the plugin's own requests during it go to `answer`.
    fn call(&self, call: LaneCall<'_>, answer: Answer<'_>) -> Result<Value, CoreError>;
}

/// What the host does for the lease: the file layer and one command at a time.
pub trait Io {
    /// The file layer; a call that reads nothing has none.
    fn fs(&self) -> Option<&Fs>;
    /// Runs `argv` with exactly `env`; `undo` is noted for compensation before it starts.
    fn run(
        &mut self,
        argv: &[String],
        undo: Option<&[String]>,
        env: &BTreeMap<String, String>,
    ) -> Result<CmdResult, String>;
}

impl Io for Plan<'_> {
    fn fs(&self) -> Option<&Fs> {
        Some(Plan::fs(self))
    }
    fn run(
        &mut self,
        argv: &[String],
        undo: Option<&[String]>,
        env: &BTreeMap<String, String>,
    ) -> Result<CmdResult, String> {
        self.run_admitted(argv, undo, env)
    }
}

/// An `Io` with no plan to compensate: reads, and commands that carry no undo.
pub struct Bare<'a> {
    pub fs: Option<&'a Fs>,
    pub runner: &'a dyn pacer_agent_connect::plan::CommandRunner,
}

impl Io for Bare<'_> {
    fn fs(&self) -> Option<&Fs> {
        self.fs
    }
    fn run(
        &mut self,
        argv: &[String],
        _: Option<&[String]>,
        env: &BTreeMap<String, String>,
    ) -> Result<CmdResult, String> {
        self.runner.run(argv, env)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    Install,
    Reconcile,
    /// `planner.plan` and `planner.preview`: reads only.
    Preview,
    Uninstall,
}

/// Who may read and run what for one call (`PlannerResources`).
pub struct Lease<'a> {
    pub purpose: Purpose,
    /// The target's folders.
    pub roots: Vec<PathBuf>,
    /// Exact files beside them (the status line script, a record's files and backups).
    pub files: Vec<PathBuf>,
    pub private: &'a dyn Fn(&Path) -> bool,
    /// Host-selected executables by name, with their identity at admission.
    pub binaries: Vec<(String, Option<(String, Identity)>)>,
    pub pacer_argv: Vec<String>,
    /// The environment of a command: the planner filter of the request's.
    pub env: BTreeMap<String, String>,
    pub account_home: Option<String>,
    /// The one version probe `planner.detect` may spawn (`capability.process.spawn`).
    pub probe: Option<Vec<String>>,
}

pub type Identity = (u64, u64, u64, i64, u32);

fn identity(path: &str) -> Option<Identity> {
    let meta = std::fs::metadata(path).ok()?;
    Some((
        meta.dev(),
        meta.ino(),
        meta.size(),
        meta.mtime(),
        meta.mode(),
    ))
}

impl Lease<'_> {
    /// `PlannerResources.permits`: under a root, or exactly a selected file (or its backup).
    pub fn permits(&self, path: &str) -> bool {
        let p = Path::new(path);
        if (self.private)(p) {
            return false;
        }
        self.roots.iter().any(|root| p.starts_with(root))
            || self.files.iter().any(|file| {
                let file = file.to_string_lossy();
                path == file
                    || path
                        .strip_prefix(&format!("{file}.pacer-bak-"))
                        .is_some_and(backup_stamp)
            })
    }
}

fn backup_stamp(rest: &str) -> bool {
    let (stamp, count) = match rest.split_once('-') {
        Some((day, tail)) if day.len() == 8 => match tail.split_once('-') {
            Some((time, n)) => (format!("{day}{time}"), Some(n)),
            None => (format!("{day}{tail}"), None),
        },
        _ => return false,
    };
    stamp.len() == 14
        && stamp.bytes().all(|b| b.is_ascii_digit())
        && count.is_none_or(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

fn denied(message: impl Into<String>) -> Refusal {
    ("capability_denied".into(), message.into())
}

fn invalid(message: impl Into<String>) -> Refusal {
    ("invalid_input".into(), message.into())
}

fn from_core(error: CoreError) -> Refusal {
    let code = serde_json::to_value(error.code)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| "plugin_unavailable".into());
    (code, error.message)
}

/// `absolutePath`: an absolute path with no `.` or `..` part, normalised.
fn absolute(value: &Value) -> Result<String, Refusal> {
    let text = value.as_str().filter(|t| {
        !t.is_empty()
            && t.len() <= 4096
            && !t.contains('\0')
            && t.starts_with('/')
            && !t.split('/').any(|part| part == "." || part == "..")
    });
    let text = text.ok_or_else(|| denied("path is outside the owning call's read scope"))?;
    let mut out = String::from("/");
    out.push_str(
        &text
            .split('/')
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("/"),
    );
    Ok(out)
}

/// `<folder>/skills/<name>/SKILL.md`, never pacer's own: a plugin skill file.
fn is_plugin_skill(path: &str) -> bool {
    let Some(head) = path.strip_suffix("/SKILL.md") else {
        return false;
    };
    let mut parts = head.rsplitn(3, '/');
    let (Some(name), Some("skills")) = (parts.next(), parts.next()) else {
        return false;
    };
    name != "pacer"
        && (2..=64).contains(&name.len())
        && name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// A link, directory, special file or multiply linked file where a plugin skill goes.
fn not_regular_skill_file(path: &str) -> bool {
    if !is_plugin_skill(path) {
        return false;
    }
    let odd = |target: &Path, dir: bool| match std::fs::symlink_metadata(target) {
        Ok(meta) => {
            meta.file_type().is_symlink()
                || if dir {
                    !meta.is_dir()
                } else {
                    !meta.is_file() || meta.nlink() != 1
                }
        }
        Err(_) => false,
    };
    let p = Path::new(path);
    p.parent().is_some_and(|d| odd(d, true)) || odd(p, false)
}

fn info(path: &str, meta: &std::fs::Metadata) -> Value {
    json!({
        "path": path,
        "size": meta.size(),
        "inode": meta.ino(),
        "device": meta.dev(),
        "mtimeMs": meta.mtime() as f64 * 1000.0 + meta.mtime_nsec() as f64 / 1e6,
        "mode": meta.mode(),
    })
}

/// A single path segment glob or a `**` path glob, as Bun's `Glob` matches under `dir`.
fn glob_segments(segments: &[&str], name: &[&str]) -> bool {
    match segments.split_first() {
        None => name.is_empty(),
        Some((&"**", rest)) => (0..=name.len()).any(|n| glob_segments(rest, &name[n..])),
        Some((first, rest)) => name.split_first().is_some_and(|(n, tail)| {
            pacer_agent_connect::plan::glob_match(first, n) && glob_segments(rest, tail)
        }),
    }
}

fn scan(dir: &Path, rel: &mut Vec<String>, glob: &[&str], out: &mut Vec<PathBuf>, depth: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        rel.push(name);
        if kind.is_file() {
            let parts: Vec<&str> = rel.iter().map(String::as_str).collect();
            if glob_segments(glob, &parts) {
                out.push(entry.path());
            }
        } else if kind.is_dir() && depth < 16 {
            scan(&entry.path(), rel, glob, out, depth + 1);
        }
        rel.pop();
        if out.len() > MAX_LIST {
            return;
        }
    }
}

/// What one call may do, and what it has done so far.
struct Call<'a, 'l> {
    lane: &'a dyn ProviderLane,
    provider: &'a Provider,
    lease: &'a Lease<'l>,
    count: usize,
    bytes: usize,
    undos: Vec<Vec<String>>,
    reserved_ms: u64,
    prior: Option<(String, Vec<u8>)>,
}

impl Call<'_, '_> {
    fn declared(&self, capability: &str, path: &str, directory: bool) -> bool {
        self.lane.declares(
            self.provider,
            capability,
            path,
            directory,
            self.lease.account_home.as_deref(),
        )
    }

    fn answer(&mut self, io: &mut dyn Io, method: &str, params: &Value) -> Result<Value, Refusal> {
        match method {
            "capability.fs.read" | "capability.fs.stat" | "capability.fs.readRange" => {
                self.read(io, method, params)
            }
            "capability.fs.list" => self.list(params),
            "capability.planner.run" => self.run(io, params),
            "capability.process.spawn" => self.probe(io, params),
            "capability.planner.readPriorRange" => self.prior_range(params),
            _ => Err(denied(format!(
                "{method} is not available to a planner call"
            ))),
        }
    }

    fn source(&self, params: &Value) -> Result<String, Refusal> {
        let path = absolute(&params["path"])?;
        if !self.lease.permits(&path) || !self.declared("fs.read", &path, false) {
            return Err(denied(
                "planner source outside selected root or declared scope",
            ));
        }
        // A hard link is another name for a file somewhere else.
        if let Ok(meta) = std::fs::symlink_metadata(&path)
            && meta.is_file()
            && meta.nlink() != 1
        {
            return Err(denied("planner source hardlink refused"));
        }
        Ok(path)
    }

    fn read(&self, io: &mut dyn Io, method: &str, params: &Value) -> Result<Value, Refusal> {
        let path = self.source(params)?;
        if method == "capability.fs.read" && not_regular_skill_file(&path) {
            return Ok(json!({"text": NOT_A_REGULAR_FILE, "mode": 0o600}));
        }
        let Some(fs) = io.fs() else {
            return Err(denied(
                "planner source outside selected root or declared scope",
            ));
        };
        let Some(image) = fs.read(Path::new(&path)).map_err(from_core)? else {
            return Ok(json!({"missing": true}));
        };
        let meta =
            std::fs::metadata(&path).map_err(|e| ("plugin_unavailable".into(), e.to_string()))?;
        let here = info(&path, &meta);
        if method == "capability.fs.stat" {
            return Ok(json!({"info": here}));
        }
        if method == "capability.fs.read" {
            let reply = json!({"text": image.text, "mtime": meta.mtime(), "mode": meta.mode()});
            return Ok(
                if image.text.len() > CHUNK || reply.to_string().len() > 768 * 1024 {
                    json!({"ranged": here})
                } else {
                    reply
                },
            );
        }
        let (offset, length) = (
            params["offset"].as_u64().unwrap_or(u64::MAX) as usize,
            params["length"].as_u64().unwrap_or(u64::MAX) as usize,
        );
        if length > CHUNK {
            return Err(invalid("invalid read range"));
        }
        let expected = &params["expected"];
        if !expected.is_object() {
            return Err(invalid("expected file identity is required"));
        }
        let same = ["size", "inode", "device"]
            .iter()
            .all(|k| expected[k] == here[k])
            && expected["mtimeMs"] == here["mtimeMs"];
        if !same {
            return Err(("conflict".into(), "read contents changed".into()));
        }
        let bytes = image.text.as_bytes();
        let end = offset.saturating_add(length).min(bytes.len());
        let slice = bytes.get(offset.min(end)..end).unwrap_or_default();
        Ok(json!({"base64": base64_encode(slice), "info": here}))
    }

    fn list(&self, params: &Value) -> Result<Value, Refusal> {
        let dir = absolute(&params["dir"])?;
        if !self.lease.permits(&dir) || !self.declared("fs.read", &dir, true) {
            return Err(denied("planner discovery outside selected root"));
        }
        let glob = params["glob"]
            .as_str()
            .filter(|g| !g.is_empty() && g.len() <= 256 && !g.contains('\0') && !g.starts_with('/'))
            .ok_or_else(|| invalid("invalid read glob or list limit"))?;
        let meta = match std::fs::symlink_metadata(&dir) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(json!({"files": [], "complete": true}));
            }
            Err(e) => return Err(("plugin_unavailable".into(), e.to_string())),
        };
        if !meta.is_dir() {
            return Err(denied("planner discovery requires a regular directory"));
        }
        let segments: Vec<&str> = glob.split('/').collect();
        let mut found = Vec::new();
        scan(Path::new(&dir), &mut Vec::new(), &segments, &mut found, 0);
        found.sort();
        let mut files = Vec::new();
        for path in found {
            let text = path.to_string_lossy().into_owned();
            if !self.lease.permits(&text) || !self.declared("fs.read", &text, false) {
                continue;
            }
            if let Ok(meta) = std::fs::metadata(&path) {
                files.push(info(&text, &meta));
            }
            if files.len() > MAX_LIST {
                return Err((
                    "too_large".into(),
                    "planner source discovery exceeds limit".into(),
                ));
            }
        }
        Ok(json!({"files": files, "complete": true}))
    }

    fn prior_range(&self, params: &Value) -> Result<Value, Refusal> {
        let Some((handle, bytes)) = &self.prior else {
            return Err(denied(
                "prior record handle does not belong to active planning call",
            ));
        };
        if params["handle"] != json!(handle) {
            return Err(denied(
                "prior record handle does not belong to active planning call",
            ));
        }
        let (offset, length) = (params["offset"].as_u64(), params["length"].as_u64());
        let (Some(offset), Some(length)) = (offset, length) else {
            return Err(invalid("invalid prior record range"));
        };
        let (offset, length) = (offset as usize, length as usize);
        if length > CHUNK || offset.saturating_add(length) > bytes.len() {
            return Err(invalid("invalid prior record range"));
        }
        Ok(json!({"base64": base64_encode(&bytes[offset..offset + length])}))
    }

    /// `PlannerResources.pin`: the executable is one the host selected, the plugin declared, and
    /// the only commands that may run are the integration operations.
    fn pin(&self, argv: &[String]) -> Result<(String, String), Refusal> {
        let first = argv.first().map(String::as_str).unwrap_or_default();
        let (scope, selected) = self
            .lease
            .binaries
            .iter()
            .find(|(name, sel)| first == name || sel.as_ref().is_some_and(|(p, _)| p == first))
            .ok_or_else(|| denied("planner executable is outside host selection"))?;
        let declared = self
            .provider
            .capabilities
            .get("process.spawn")
            .is_some_and(|scopes| scopes.iter().any(|s| s == scope));
        if !declared {
            return Err(denied("planner executable was not declared"));
        }
        if !allowed_command(scope, argv, &self.lease.pacer_argv) {
            return Err(denied(
                "planner command is not an allowed integration operation",
            ));
        }
        let Some((path, was)) = selected else {
            return Err(denied("planner executable unavailable"));
        };
        if identity(path) != Some(*was) {
            return Err(denied("planner executable changed since admission"));
        }
        Ok((scope.clone(), path.clone()))
    }

    /// The detection probe: exactly the command the host issued, run once and bounded by its own
    /// runner.
    fn probe(&self, io: &mut dyn Io, params: &Value) -> Result<Value, Refusal> {
        let argv: Vec<String> = params["argv"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        if self.lease.probe.as_deref() != Some(&argv) || argv.is_empty() {
            return Err(denied("command is not admitted"));
        }
        let env = BTreeMap::new();
        let result = io
            .run(&argv, None, &env)
            .map_err(|e| ("plugin_unavailable".to_owned(), e))?;
        Ok(json!({
            "code": result.code, "stdout": result.stdout, "stderr": result.stderr,
            "timedOut": false,
        }))
    }

    fn run(&mut self, io: &mut dyn Io, params: &Value) -> Result<Value, Refusal> {
        if matches!(self.lease.purpose, Purpose::Reconcile | Purpose::Preview) {
            return Err(denied("planner effect admission is closed or read-only"));
        }
        let intent: Intent = serde_json::from_value(params.clone())
            .map_err(|_| invalid("invalid planner command intent"))?;
        intent.check()?;
        let size = params.to_string().len();
        if self.count >= MAX_COMMANDS || self.bytes + size > MAX_COMMAND_BYTES {
            return Err(("too_large".into(), "planner command budget exceeded".into()));
        }
        let new_undo = intent
            .undo
            .as_ref()
            .filter(|u| !self.undos.contains(u))
            .cloned();
        if new_undo.is_some() && self.reserved_ms + intent.timeout_ms > CLEANUP_BUDGET_MS {
            return Err((
                "too_large".into(),
                "planner undo work exceeds reserved cleanup budget".into(),
            ));
        }
        let (_, path) = self.pin(&intent.argv)?;
        if let Some(undo) = &new_undo {
            self.pin(undo)?;
        }
        self.count += 1;
        self.bytes += size;
        if let Some(undo) = new_undo {
            self.undos.push(undo);
            self.reserved_ms += intent.timeout_ms;
        }
        let mut argv = intent.argv.clone();
        argv[0] = path;
        match io.run(&argv, intent.undo.as_deref(), &self.lease.env) {
            Ok(result) => {
                if result.stdout.len() > 1 << 19 || result.stderr.len() > 1 << 19 {
                    return Err(("too_large".into(), "invalid planner command output".into()));
                }
                Ok(json!({
                    "code": result.code, "stdout": result.stdout, "stderr": result.stderr,
                    "timedOut": false,
                }))
            }
            Err(e) if e == "timed out" => Ok(json!({
                "code": -1, "stdout": "", "stderr": "", "timedOut": true,
            })),
            Err(e) => Err(("plugin_unavailable".into(), e)),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Intent {
    argv: Vec<String>,
    undo: Option<Vec<String>>,
    #[serde(rename = "timeoutMs")]
    timeout_ms: u64,
}

impl Intent {
    fn check(&self) -> Result<(), Refusal> {
        let argv_ok = |a: &Vec<String>| {
            (1..=32).contains(&a.len()) && a.iter().all(|s| s.len() <= 4096 && !s.contains('\0'))
        };
        if argv_ok(&self.argv)
            && self.undo.as_ref().is_none_or(argv_ok)
            && (1..=30_000).contains(&self.timeout_ms)
        {
            Ok(())
        } else {
            Err(invalid("invalid planner command intent"))
        }
    }
}

/// Only host-owned Claude MCP registration may invoke a planner binary
/// (`allowedPlannerCommand`).
pub fn allowed_command(scope: &str, argv: &[String], pacer_argv: &[String]) -> bool {
    if scope != "claude" || argv.is_empty() {
        return false;
    }
    let args: Vec<&str> = argv[1..].iter().map(String::as_str).collect();
    if args == ["mcp", "get", "pacer"] || args == ["mcp", "remove", "-s", "user", "pacer"] {
        return true;
    }
    let mut expected = vec!["mcp", "add", "-s", "user", "pacer", "--"];
    expected.extend(pacer_argv.iter().map(String::as_str));
    expected.push("mcp");
    args == expected
}

/// The environment a planner command gets (`plannerEnvironment`).
pub fn planner_environment(env: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    const ALLOWED: [&str; 13] = [
        "HOME",
        "PATH",
        "TMPDIR",
        "LANG",
        "LC_ALL",
        "LC_CTYPE",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "USER",
        "LOGNAME",
        "CLAUDE_CONFIG_DIR",
        "CODEX_HOME",
        "OPENCODE_CONFIG_DIR",
    ];
    env.iter()
        .filter(|(k, _)| ALLOWED.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

fn base64_encode(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// One request to the provider: the method, its protocol parameters and the lease it runs under.
pub struct Request<'a> {
    pub method: &'static str,
    pub deadline: Duration,
    pub params: Value,
    pub lease: &'a Lease<'a>,
}

/// Sends `request` and answers the plugin's own requests under its lease. Returns the plugin's
/// reply and the undo commands the call admitted (for the record check).
pub fn call(
    lane: &dyn ProviderLane,
    provider: &Provider,
    io: &mut dyn Io,
    request: Request<'_>,
) -> Result<(Value, Vec<Vec<String>>), CoreError> {
    let Request {
        method,
        deadline,
        mut params,
        lease,
    } = request;
    let mut call = Call {
        lane,
        provider,
        lease,
        count: 0,
        bytes: 0,
        undos: Vec::new(),
        reserved_ms: 0,
        prior: None,
    };
    // The prior record travels in a handle when the frame would be too large.
    if params.to_string().len() > 384 * 1024 && params.get("prior").is_some() {
        let prior = params["prior"].take();
        let bytes = prior.to_string().into_bytes();
        let handle = format!("prior-{}", sha256_hex(&bytes));
        params.as_object_mut().map(|o| o.remove("prior"));
        params["priorRange"] = json!({"handle": handle, "bytes": bytes.len()});
        if params.to_string().len() > 384 * 1024 {
            return Err(CoreError::new(
                Code::TooLarge,
                "planner input metadata exceeds frame limit",
            ));
        }
        call.prior = Some((handle, bytes));
    }
    let reply = lane.call(
        LaneCall {
            provider: &provider.id,
            method,
            params,
            deadline: bounded(deadline),
            account_home: lease.account_home.as_deref(),
        },
        &mut |name, params| call.answer(io, name, &params),
    )?;
    Ok((reply, call.undos))
}

// ---------------------------------------------------------------------------------------------
// The prepared plan the plugin returns, and the checks the host makes before staging it.

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireFile {
    path: String,
    before: Option<String>,
    after: Option<String>,
    mode: Option<u32>,
    #[serde(rename = "beforeMode")]
    before_mode: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireReport {
    planner: String,
    restored: Vec<String>,
    removed: Vec<String>,
    reverted: Vec<String>,
    notes: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WirePlan {
    schema: u32,
    record: Value,
    files: Vec<WireFile>,
    touched: Vec<String>,
    notes: Vec<String>,
    #[serde(rename = "uninstallReport")]
    report: Option<WireReport>,
}

/// The restored, removed, reverted and note lines of an uninstall.
pub type Report = (Vec<String>, Vec<String>, Vec<String>, Vec<String>);

/// What a checked plan adds up to.
pub struct Checked {
    pub record: PlannerRecord,
    pub files: Vec<PendingFile>,
    pub touched: Vec<String>,
    pub notes: Vec<String>,
    pub report: Option<Report>,
}

fn refused(message: &str) -> CoreError {
    CoreError::new(Code::PluginRefused, message)
}

fn mode_ok(mode: Option<u32>) -> bool {
    mode.is_none_or(|m| m & !0o700 == 0)
}

/// JSON with integral floats as integers, so two spellings of one number agree.
fn norm(value: &Value) -> Value {
    match value {
        Value::Number(n) => match n.as_f64() {
            Some(f) if n.is_f64() && f.fract() == 0.0 && f.abs() < 9e15 => json!(f as i64),
            _ => value.clone(),
        },
        Value::Array(items) => Value::Array(items.iter().map(norm).collect()),
        Value::Object(map) => {
            Value::Object(map.iter().map(|(k, v)| (k.clone(), norm(v))).collect())
        }
        _ => value.clone(),
    }
}

fn same(a: Option<&Value>, b: Option<&Value>) -> bool {
    a.map(norm) == b.map(norm)
}

/// What the host expects the plugin's record to say of the installation's identity.
pub struct Expected {
    pub planner: String,
    pub installed_at: i64,
    pub pacer_argv: Vec<String>,
    pub account: Option<String>,
    pub folder: Option<String>,
    pub config_env: Option<BTreeMap<String, String>>,
    pub mcp: Option<bool>,
}

/// The checks of `withPlannerInstall` on a plugin's prepared plan (`install`: not an uninstall).
#[allow(clippy::too_many_arguments)]
pub fn check(
    lane: &dyn ProviderLane,
    provider: &Provider,
    io: &dyn Io,
    lease: &Lease<'_>,
    reply: Value,
    prior: Option<&PlannerRecord>,
    expected: &Expected,
    admitted: &[Vec<String>],
    skills_keep: &[String],
    install: bool,
) -> Result<Checked, CoreError> {
    let plan: WirePlan = serde_json::from_value(reply)
        .map_err(|_| refused("planner returned invalid preparation data"))?;
    if plan.schema != 1
        || plan.files.len() > 512
        || plan.touched.len() > 512
        || plan.notes.len() > 512
        || plan.files.iter().any(|f| {
            f.path.is_empty() || f.path.len() > 4096 || !mode_ok(f.mode) || !mode_ok(f.before_mode)
        })
        || plan.touched.iter().any(|t| t.is_empty() || t.len() > 4096)
    {
        return Err(refused("planner returned invalid preparation data"));
    }
    let Value::Object(mut record) = plan.record.clone() else {
        return Err(refused("planner record malformed"));
    };
    if ["files", "commands", "notes"]
        .iter()
        .any(|k| !record.get(*k).is_some_and(Value::is_array))
    {
        return Err(refused("planner record malformed"));
    }
    let want = |k: &str, v: Option<Value>| (k.to_owned(), v);
    let identity = [
        want("planner", Some(json!(expected.planner))),
        want("installedAt", Some(json!(expected.installed_at))),
        want("pacerArgv", Some(json!(expected.pacer_argv))),
        want("account", expected.account.as_ref().map(|v| json!(v))),
        want("folder", expected.folder.as_ref().map(|v| json!(v))),
        want("configEnv", expected.config_env.as_ref().map(|v| json!(v))),
        want("mcp", expected.mcp.map(|v| json!(v))),
    ];
    for (key, value) in &identity {
        if !same(record.get(key), value.as_ref()) {
            return Err(refused("planner changed captured installation identity"));
        }
    }
    if install {
        record.remove("undoConnect");
        record.remove("undoneAt");
    }
    let mut commands: Vec<Value> = prior
        .map(|p| p.commands.iter().map(|c| json!({"undo": c.undo})).collect())
        .unwrap_or_default();
    for undo in admitted {
        if !commands
            .iter()
            .any(|c| same(c.get("undo"), Some(&json!(undo))))
        {
            commands.push(json!({"undo": undo}));
        }
    }
    if !same(record.get("commands"), Some(&Value::Array(commands)))
        || (install && !same(record.get("notes"), Some(&json!(plan.notes))))
    {
        return Err(refused("planner changed admitted command claims or notes"));
    }
    let valid_path = |raw: &str| -> Result<String, CoreError> {
        let path = absolute(&json!(raw)).map_err(|_| {
            CoreError::new(
                Code::CapabilityDenied,
                "planner destination is outside captured file policy",
            )
        })?;
        let declared = lane.declares(
            provider,
            "fs.write",
            &path,
            false,
            lease.account_home.as_deref(),
        );
        if path != raw || !lease.permits(&path) || !declared {
            return Err(CoreError::new(
                Code::CapabilityDenied,
                "planner destination is outside captured file policy",
            ));
        }
        Ok(path)
    };
    let mut pending: BTreeMap<String, &WireFile> = BTreeMap::new();
    for file in &plan.files {
        pending.insert(valid_path(&file.path)?, file);
    }
    if pending.len() != plan.files.len() {
        return Err(refused("planner returned duplicate file destination"));
    }
    for file in &plan.files {
        let kept = skills_keep.iter().any(|name| {
            file.path
                .strip_suffix("/SKILL.md")
                .and_then(|h| h.rsplit_once("/skills/"))
                .is_some_and(|(_, n)| n == name)
        });
        if kept && file.before != file.after {
            return Err(refused(&format!(
                "the planner changed a plugin skill that was to be kept: {}",
                file.path
            )));
        }
    }
    let old_file = |path: &str| prior.and_then(|p| p.files.iter().find(|f| f.path == path));
    let mut associated: HashSet<String> = HashSet::new();
    let items = record["files"].as_array().cloned().unwrap_or_default();
    for item in &items {
        let (Some(path), Some(action), Some(undo)) = (
            item.get("path").and_then(Value::as_str),
            item.get("action").and_then(Value::as_str),
            item.get("undo").filter(|u| u.is_array()),
        ) else {
            return Err(refused("planner file record malformed"));
        };
        let _ = undo;
        if !["created", "edited", "moved"].contains(&action) {
            return Err(refused("planner file record malformed"));
        }
        valid_path(path)?;
        associated.insert(path.to_owned());
        let change = pending.get(path);
        let old = old_file(path);
        if change.is_none() && old.is_none() {
            return Err(refused("planner file record lacks prepared image"));
        }
        if install
            && let Some(change) = change
            && let Some(after) = &change.after
            && item.get("afterHash").and_then(Value::as_str) != Some(&sha256_hex(after.as_bytes()))
        {
            return Err(refused("planner after-image hash mismatch"));
        }
        if let Some(backup) = item
            .get("backup")
            .and_then(Value::as_str)
            .filter(|b| !b.is_empty())
        {
            valid_path(backup)?;
            associated.insert(backup.to_owned());
            match old.and_then(|o| o.backup.as_deref()) {
                None => {
                    let ok = change.is_some_and(|c| {
                        pending.get(backup).is_some_and(|b| {
                            b.before.is_none() && b.after == c.before && b.mode == c.before_mode
                        })
                    });
                    if !ok {
                        return Err(refused("planner backup association mismatch"));
                    }
                }
                Some(old_backup) if old_backup != backup => {
                    return Err(refused("planner replaced prior backup association"));
                }
                Some(_) => {}
            }
        }
    }
    let record_paths: HashSet<&str> = items
        .iter()
        .filter_map(|i| i.get("path").and_then(Value::as_str))
        .collect();
    for (path, change) in &pending {
        if associated.contains(path) {
            continue;
        }
        let old = old_file(path);
        let retired_whole = old.is_some_and(|o| {
            o.action == "created"
                && o.undo.is_empty()
                && change.after.is_none()
                && change
                    .before
                    .as_ref()
                    .is_some_and(|b| Some(sha256_hex(b.as_bytes())) == o.after_hash)
        });
        let bad = match (old, &change.before) {
            (None, _) | (_, None) => true,
            (Some(o), Some(before)) => {
                o.action == "moved"
                    || (!retired_whole
                        && change.after.as_deref() != Some(before.as_str())
                        && change.after.as_deref()
                            != apply_undo(before.clone(), &o.undo, &mut Vec::new())
                                .ok()
                                .as_deref())
            }
        };
        if bad {
            return Err(refused("planner prepared an unassociated file destination"));
        }
    }
    if plan.touched.iter().any(|path| {
        !pending.contains_key(path.as_str())
            || (!record_paths.contains(path.as_str()) && old_file(path).is_none())
    }) {
        return Err(refused("planner touched list does not match preparation"));
    }
    // The before images are what is on disk now.
    for file in pending.values() {
        let fs = io
            .fs()
            .ok_or_else(|| refused("planner has no file layer"))?;
        let image = fs.read(Path::new(&file.path))?;
        let mode_differs = image.as_ref().is_some_and(|_| {
            std::fs::symlink_metadata(&file.path)
                .map_or(true, |m| m.mode() & 0o700 != file.before_mode.unwrap_or(0))
        });
        if image.as_ref().map(|i| i.text.as_str()) != file.before.as_deref() || mode_differs {
            return Err(CoreError::new(
                Code::Conflict,
                "installation before-image or mode changed",
            ));
        }
    }
    let typed: PlannerRecord = serde_json::from_value(Value::Object(record.clone()))
        .map_err(|_| refused("planner record malformed"))?;
    let files = plan
        .files
        .iter()
        .map(|f| PendingFile {
            path: f.path.clone(),
            before: f.before.clone(),
            after: f.after.clone(),
            mode: f.mode,
            before_mode: f.before_mode,
        })
        .collect();
    let report = plan.report.map(|r| {
        let _ = r.planner;
        (r.restored, r.removed, r.reverted, r.notes)
    });
    Ok(Checked {
        record: typed,
        files,
        touched: plan.touched,
        notes: plan.notes,
        report,
    })
}

/// A planner that only undoes files: what a compiled-in planner becomes when its bundle is off
/// and no provider serves the agent. A record with command undos pending cannot be removed.
pub struct FilesOnly(pub std::sync::Arc<dyn pacer_agent_connect::engine::Planner>);

impl pacer_agent_connect::engine::Planner for FilesOnly {
    fn agent(&self) -> &str {
        self.0.agent()
    }
    fn plan(&self, plan: &mut Plan) -> Result<(), CoreError> {
        self.0.plan(plan)
    }
    fn preview_files(
        &self,
        env: &pacer_agent_connect::plan::PlanEnv,
        fs: &Fs,
    ) -> Result<pacer_agent_connect::engine::PreviewFiles, CoreError> {
        self.0.preview_files(env, fs)
    }
    fn config_variable(&self) -> Option<&str> {
        self.0.config_variable()
    }
    fn files_only(&self) -> bool {
        true
    }
}
