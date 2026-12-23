//! The seal of one call: what the host, never the plugin, issues for it.
//!
//! A plugin cannot choose a path, a command, a host or a secret. The trusted code that
//! makes a call (an operation, a task, the service) hands the registry a [`CallSeal`]: the
//! exact files it may read, the exact paths it may write, the exact argv it may run (with
//! pinned executables), the HTTP hosts and origins it may reach, and the credentials a
//! request may carry. The manifest's declared scopes and the person's grant then narrow
//! that further; the call deadline ends it. Every field is checked here before the child
//! sees the call, and anything not listed is refused (fail closed).
//!
//! Capabilities that outside plugins no longer have (run, remote, worktree, orca, duplex,
//! hosts, bundle and the assistant's tools) cannot be issued at all.

use crate::{tree::TreeGrant, usage_state::StateStore};
use pacer_plugin_host::{CallResources, valid_path, valid_reference};
use serde_json::Value;
use std::{
    collections::HashMap,
    fmt,
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
};

/// A refusal a delegate gives: the error code and the message the plugin is told.
pub type Refusal = (String, String);

/// Answers the capability requests of a planner call that no exact issue can express: reads under
/// the planner's roots, directory listings, the host's brokered integration commands and the
/// prior record. The trusted code that makes the call implements it (see `pacer-agent-connect`);
/// the registry has already checked that the plugin declared and was granted the capability the
/// method needs. See [`DELEGATED`].
pub trait CallDelegate: Send + Sync {
    fn answer<'a>(
        &'a self,
        method: &'a str,
        params: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, Refusal>> + Send + 'a>>;
}

/// The methods a [`CallDelegate`] answers, and the capability each needs.
pub const DELEGATED: &[(&str, &str)] = &[
    ("capability.fs.read", "fs.read"),
    ("capability.fs.list", "fs.read"),
    ("capability.fs.stat", "fs.read"),
    ("capability.fs.readRange", "fs.read"),
    ("capability.planner.readPriorRange", "fs.read"),
    ("capability.planner.run", "process.spawn"),
    ("capability.process.spawn", "process.spawn"),
    ("capability.process.outputChunk", "process.spawn"),
];

/// Most items of each kind one call may be issued.
pub const MAX_READS: usize = 256;
pub const MAX_WRITES: usize = 64;
pub const MAX_COMMANDS: usize = 16;
pub const MAX_CREDENTIALS: usize = 16;
/// Longest credential value, in bytes.
pub const MAX_CREDENTIAL_BYTES: usize = 64 * 1024;
/// Longest an issued command may run, in milliseconds.
pub const MAX_COMMAND_MS: u64 = 600_000;

/// Who asked for the call. Recorded with every refusal; it never widens what is sealed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Caller {
    /// A person or a client acting for them (an operation at a door).
    #[default]
    Operator,
    /// A task's own work (an executor reaching a plugin tool).
    Task,
    /// The service itself (a timer, a probe).
    System,
}

impl Caller {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Operator => "operator",
            Self::Task => "task",
            Self::System => "system",
        }
    }
}

/// How a lazily bound credential is read: its value, `None` when no key is set, or a failure.
pub type LazyCredential = std::sync::Arc<dyn Fn() -> Result<Option<String>, String> + Send + Sync>;

/// Asked before each command of a call runs, with its bare program name: a variable the host sets to
/// its own value in place of the one it issued, or why the command may not run.
pub type CommandGuard = Arc<dyn Fn(&str) -> Result<Option<(String, String)>, String> + Send + Sync>;

/// Marks a call the registry itself makes for a usage reader or a notifier ([`crate::consumers`]), whose
/// fixed commands TypeScript issues by bare name: one that is not installed answers 127, and the
/// child gets the minimal environment of that program. Only the registry can make one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FeatureCall {
    /// `usage.read`: the call may also be issued the account's Codex logs and one live Codex read.
    pub(crate) usage: bool,
}

/// The canvas project a call names, for a plugin that declares `canvas.projects`: checked for the caller
/// before the plugin is asked anything.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CanvasScope {
    pub project: String,
    /// The view the call acts in: `base`, or the executor's own task view.
    pub view: String,
    /// The real folder of that view.
    pub root: PathBuf,
    /// Where the host puts the report of a built screen: the call's read-only tree `built`.
    pub built: PathBuf,
}

/// What one call is issued. The default issues nothing: a plugin then gets `config.get`,
/// `log` and chunked results, and every other capability is denied.
#[derive(Default)]
pub struct CallSeal {
    pub caller: Caller,
    /// Exact reads (`kind` is `file`), writes, commands (absolute `argv[0]`), HTTP hosts
    /// and origins. Hosts, worktrees, Orca, executor claims and secret aliases cannot be
    /// issued to an outside plugin.
    pub resources: CallResources,
    /// The folder every issued write lies under (descriptors are pinned at issuance).
    pub write_root: Option<PathBuf>,
    /// Credential values by reference (`env:NAME`, `secrets:NAME`, `endpoint/NAME`). A
    /// request may carry one as a bearer (`authorization.secretRef`) or a command may take
    /// one in its environment; the plugin never reads the value.
    pub credentials: HashMap<String, String>,
    /// Credentials read only when a request names the reference (`secrets:NAME`): the host
    /// holds no value until then, and an unreadable source fails that request alone.
    pub lazy_credentials: HashMap<String, LazyCredential>,
    /// Directory trees (`fs.tree`): an executor's own task folder, issued by the host.
    pub trees: Vec<TreeGrant>,
    /// Usage state stores (`usage.state`): fixed by the host's own usage reader.
    pub stores: Vec<StateStore>,
    /// A planner call's own answerer for the [`DELEGATED`] methods.
    pub delegate: Option<Arc<dyn CallDelegate>>,
    /// Set only for the host's own endpoint test, whose fixed commands get `PACER_ROLE` and the
    /// account's `PACER_KEY_<NAME>`, as TypeScript issues them. A program named without a path was
    /// not found: running it answers 127.
    pub endpoint_test: Option<CommandGuard>,
    /// Set only for the host's own usage and notifier calls.
    pub feature: Option<FeatureCall>,
    /// The project whose built screens `canvas.projects` may report and record.
    pub canvas: Option<CanvasScope>,
    /// The account folder `${ACCOUNT_HOME}` stands for in the plugin's declared scopes.
    pub account_home: Option<PathBuf>,
}

impl fmt::Debug for CallSeal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Credential values never reach a log line.
        f.debug_struct("CallSeal")
            .field("caller", &self.caller)
            .field("resources", &self.resources)
            .field("write_root", &self.write_root)
            .field("credentials", &self.credentials.keys().collect::<Vec<_>>())
            .field(
                "lazy_credentials",
                &self.lazy_credentials.keys().collect::<Vec<_>>(),
            )
            .field(
                "trees",
                &self.trees.iter().map(|t| &t.name).collect::<Vec<_>>(),
            )
            .field(
                "stores",
                &self.stores.iter().map(|s| &s.id).collect::<Vec<_>>(),
            )
            .field("delegate", &self.delegate.is_some())
            .field("endpoint_test", &self.endpoint_test.is_some())
            .field("feature", &self.feature)
            .field("canvas", &self.canvas)
            .field("account_home", &self.account_home)
            .finish()
    }
}

/// Environment names a seal may never put in a child: pacer's own, loader and interpreter
/// hooks that run code before the program does.
pub fn denied_env(name: &str) -> bool {
    const FIXED: &[&str] = &[
        "BASH_ENV",
        "ENV",
        "IFS",
        "PS4",
        "PROMPT_COMMAND",
        "NODE_OPTIONS",
        "NODE_PATH",
        "PYTHONSTARTUP",
        "PYTHONPATH",
        "PYTHONHOME",
        "PERL5OPT",
        "PERL5LIB",
        "RUBYOPT",
        "RUBYLIB",
        "JAVA_TOOL_OPTIONS",
        "GIT_EXEC_PATH",
        "GIT_SSH",
        "GIT_SSH_COMMAND",
        "GIT_ASKPASS",
        "GIT_CONFIG_GLOBAL",
        "GIT_CONFIG_SYSTEM",
        "GIT_CONFIG_COUNT",
        "GIT_PROXY_COMMAND",
        "SSH_ASKPASS",
        "EDITOR",
        "VISUAL",
        "PAGER",
    ];
    let upper = name.to_ascii_uppercase();
    upper.starts_with("PACER_")
        || upper.starts_with("DYLD_")
        || upper.starts_with("LD_")
        || upper.starts_with("BASH_FUNC_")
        || FIXED.contains(&upper.as_str())
}

fn within(root: &Path, path: &str) -> bool {
    Path::new(path).starts_with(root) && Path::new(path) != root
}

impl CallSeal {
    /// Nothing issued, asked by `caller`.
    pub fn none(caller: Caller) -> Self {
        Self {
            caller,
            ..Self::default()
        }
    }

    /// The first reason this seal cannot be honoured, if any.
    pub fn validate(&self) -> Result<(), String> {
        let r = &self.resources;
        if !r.hosts.is_empty()
            || r.worktree.is_some()
            || r.orca_attempt.is_some()
            || r.orca_live.is_some()
            || r.executor_claim.is_some()
            || !r.secret_aliases.is_empty()
        {
            return Err("hosts, worktrees, Orca, executor claims and secret aliases cannot be issued to an outside plugin".into());
        }
        if self.trees.len() > crate::tree::MAX_TREES
            || self.stores.len() > crate::usage_state::MAX_STORES
        {
            return Err("too many issued trees or stores".into());
        }
        if r.reads.len() > MAX_READS || r.writes.len() > MAX_WRITES {
            return Err("too many issued reads or writes".into());
        }
        if r.commands.len() > MAX_COMMANDS
            || self.credentials.len() + self.lazy_credentials.len() > MAX_CREDENTIALS
        {
            return Err("too many issued commands or credentials".into());
        }
        let usage = self.feature.is_some_and(|f| f.usage);
        // `codex-logs` is a whole folder: only the sessions of the account the call is for.
        let sessions = self.account_home.as_ref().map(|home| home.join("sessions"));
        for read in &r.reads {
            let logs = usage
                && read.kind == "codex-logs"
                && sessions.as_deref() == Some(Path::new(&read.path));
            if read.kind != "file" && !logs {
                return Err(format!("read kind {} cannot be issued", read.kind));
            }
            valid_path(&read.path).map_err(|e| e.to_string())?;
        }
        if !r.writes.is_empty() {
            let root = self
                .write_root
                .as_deref()
                .ok_or("writes need a write root")?;
            valid_path(&root.to_string_lossy()).map_err(|e| e.to_string())?;
            for write in &r.writes {
                valid_path(&write.path).map_err(|e| e.to_string())?;
                if !within(root, &write.path) {
                    return Err("an issued write lies outside the write root".into());
                }
                if !matches!(write.kind.as_str(), "file" | "directory")
                    || write.operations.is_empty()
                    || write
                        .operations
                        .iter()
                        .any(|o| !matches!(o.as_str(), "write" | "mkdir" | "remove"))
                {
                    return Err("an issued write is malformed".into());
                }
            }
        }
        let mut pinned: HashMap<&str, &str> = HashMap::new();
        for command in &r.commands {
            let exe = command
                .argv
                .first()
                .ok_or("an issued command has no argv")?;
            let absent =
                (self.endpoint_test.is_some() || self.feature.is_some()) && !exe.contains('/');
            if !absent && (!Path::new(exe).is_absolute() || valid_path(exe).is_err()) {
                return Err("an issued command needs an absolute executable path".into());
            }
            let name = Path::new(exe)
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or("an issued command has no executable name")?;
            if pinned.insert(name, exe).is_some_and(|other| other != exe) {
                return Err(format!("two executables named {name} were issued"));
            }
            // The broker checks the exact argv, account folder and time of a live read.
            let live = usage && command.mode == Some(pacer_plugin_host::SpawnMode::CodexLive);
            if (command.mode.is_some() && !live)
                || command.capture.is_some()
                || command.suppress_output
                || command.input.is_some()
                || command.input_sha256.is_some()
                || command.timeout_ms == 0
                || command.timeout_ms > MAX_COMMAND_MS
            {
                return Err("an issued command is malformed or uses a private mode".into());
            }
            let test = self.endpoint_test.is_some();
            let plain = command.env.iter().flatten().map(|(k, _)| k);
            let secret = command.secret_env.iter().flatten().map(|(k, _)| k);
            for (key, issued) in plain
                .map(|k| (k, test && k == "PACER_ROLE"))
                .chain(secret.map(|k| (k, test && k.starts_with("PACER_KEY_"))))
            {
                if denied_env(key) && !issued {
                    return Err(format!("environment {key} cannot be issued"));
                }
            }
            for reference in command.secret_env.iter().flatten().map(|(_, v)| v) {
                if !self.credentials.contains_key(reference)
                    && !self.lazy_credentials.contains_key(reference)
                {
                    return Err(format!("command credential {reference} was not issued"));
                }
            }
        }
        for (reference, value) in &self.credentials {
            if !valid_reference(reference)
                || value.is_empty()
                || value.len() > MAX_CREDENTIAL_BYTES
                || value.contains('\0')
            {
                return Err("an issued credential is malformed".into());
            }
        }
        if self.lazy_credentials.keys().any(|r| !valid_reference(r)) {
            return Err("an issued credential is malformed".into());
        }
        if let Some(http) = &r.http {
            if http.hosts.is_empty() {
                return Err("issued HTTP names no host".into());
            }
        } else if !(self.credentials.is_empty() && self.lazy_credentials.is_empty())
            && r.commands.iter().all(|c| c.secret_env.is_none())
        {
            return Err("credentials were issued with nothing to use them".into());
        }
        Ok(())
    }
}

/// Makes the seal for each call the registry places on its own account (a probe, a
/// plugin operation). Callers that hold their own authority use `Host::call_sealed`.
pub trait Sealer: Send + Sync {
    fn seal(&self, plugin: &str, method: &str) -> CallSeal;
}

/// Issues nothing.
pub struct NoSeal;

impl Sealer for NoSeal {
    fn seal(&self, _plugin: &str, _method: &str) -> CallSeal {
        CallSeal::none(Caller::Operator)
    }
}

/// A `test-seams` build only: the seal of a call is read from
/// `$PACER_HOME/test-seals/<plugin>.json`, so black-box scenarios can issue resources to a
/// fixture plugin through the real service. A missing, unreadable or malformed file issues
/// nothing. The production build has no such door.
#[cfg(feature = "test-seams")]
pub struct FileSealer {
    pacer_home: PathBuf,
}

#[cfg(feature = "test-seams")]
impl FileSealer {
    pub fn new(pacer_home: &Path) -> Self {
        Self {
            pacer_home: pacer_home.to_path_buf(),
        }
    }
}

#[cfg(feature = "test-seams")]
impl Sealer for FileSealer {
    fn seal(&self, plugin: &str, _method: &str) -> CallSeal {
        let none = || CallSeal::none(Caller::Operator);
        let path = self
            .pacer_home
            .join("test-seals")
            .join(format!("{plugin}.json"));
        let Ok(bytes) = std::fs::read(path) else {
            return none();
        };
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            return none();
        };
        let caller = match value["caller"].as_str() {
            Some("task") => Caller::Task,
            Some("system") => Caller::System,
            _ => Caller::Operator,
        };
        let Ok(resources) = serde_json::from_value::<CallResources>(value["resources"].clone())
        else {
            return none();
        };
        let credentials = value["credentials"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
            .collect();
        CallSeal {
            caller,
            resources,
            write_root: value["writeRoot"].as_str().map(PathBuf::from),
            credentials,
            lazy_credentials: HashMap::new(),
            trees: value["trees"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|t| {
                    Some(TreeGrant {
                        name: t["name"].as_str()?.to_owned(),
                        path: PathBuf::from(t["path"].as_str()?),
                        mode: if t["mode"] == "read-write" {
                            crate::tree::TreeMode::ReadWrite
                        } else {
                            crate::tree::TreeMode::Read
                        },
                    })
                })
                .collect(),
            stores: value["stores"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|s| {
                    Some(StateStore {
                        id: s["id"].as_str()?.to_owned(),
                        path: PathBuf::from(s["path"].as_str()?),
                        kind: if s["kind"] == "cursors" {
                            crate::usage_state::StoreKind::Cursors
                        } else {
                            crate::usage_state::StoreKind::Cache
                        },
                        version: s["version"].as_u64().map(|v| v as u32),
                        root: s["root"].as_str().map(PathBuf::from),
                    })
                })
                .collect(),
            delegate: None,
            endpoint_test: None,
            feature: None,
            canvas: None,
            account_home: None,
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use pacer_plugin_host::{CommandResource, ReadResource, WriteResource};

    fn command(argv: &[&str]) -> CommandResource {
        CommandResource {
            argv: argv.iter().map(|s| (*s).to_owned()).collect(),
            timeout_ms: 1000,
            ..CommandResource::default()
        }
    }

    #[test]
    fn an_empty_seal_is_valid_and_issues_nothing() {
        assert!(CallSeal::none(Caller::System).validate().is_ok());
    }

    /// Only pacer's own endpoint test issues `PACER_ROLE` (plain) and `PACER_KEY_*` (secret), and it
    /// issues no other refused name.
    #[test]
    fn only_the_endpoint_test_issues_a_key_or_a_role() {
        let issue = |test: bool, plain: &str, secret: &str| {
            let mut c = command(&["/usr/bin/true"]);
            let pair = |name: &str, value: &str| {
                (!name.is_empty()).then(|| HashMap::from([(name.to_owned(), value.to_owned())]))
            };
            c.env = pair(plain, "x");
            c.secret_env = pair(secret, "endpoint:ep");
            let mut seal = CallSeal::none(Caller::System);
            seal.resources.commands.push(c);
            if !secret.is_empty() {
                seal.credentials.insert("endpoint:ep".into(), "k".into());
            }
            if test {
                seal.endpoint_test = Some(Arc::new(|_| Ok(None)));
            }
            seal.validate()
        };
        for (plain, secret) in [("PACER_ROLE", ""), ("", "PACER_KEY_EP")] {
            let error = issue(false, plain, secret).unwrap_err();
            assert!(error.contains("cannot be issued"), "{error}");
            assert_eq!(issue(true, plain, secret), Ok(()));
        }
        for (plain, secret) in [
            ("PACER_KEY_EP", ""),
            ("LD_PRELOAD", ""),
            ("PACER_HOME", ""),
            ("", "PACER_ROLE"),
            ("", "PACER_TOKEN"),
            ("", "LD_PRELOAD"),
        ] {
            let error = issue(true, plain, secret).unwrap_err();
            assert!(
                error.contains("cannot be issued"),
                "{plain}{secret}: {error}"
            );
        }
    }

    #[test]
    fn reads_must_be_exact_absolute_files() {
        for (path, kind, ok) in [
            ("/data/a.json", "file", true),
            ("/data/../secrets/k", "file", false),
            ("relative.json", "file", false),
            ("/data/logs", "codex-logs", false),
        ] {
            let mut seal = CallSeal::none(Caller::Task);
            seal.resources.reads.push(ReadResource {
                path: path.into(),
                kind: kind.into(),
            });
            assert_eq!(seal.validate().is_ok(), ok, "{path} {kind}");
        }
    }

    #[test]
    fn writes_stay_under_the_root() {
        let mut seal = CallSeal::none(Caller::Task);
        seal.write_root = Some("/data/out".into());
        seal.resources.writes.push(WriteResource {
            path: "/data/out/a.txt".into(),
            kind: "file".into(),
            operations: vec!["write".into()],
        });
        assert!(seal.validate().is_ok());
        seal.resources.writes[0].path = "/data/other/a.txt".into();
        assert!(seal.validate().is_err());
        seal.resources.writes[0].path = "/data/out/a.txt".into();
        seal.resources.writes[0].operations = vec!["chmod".into()];
        assert!(seal.validate().is_err());
        seal.resources.writes[0].operations = vec!["write".into()];
        seal.write_root = None;
        assert!(seal.validate().is_err());
    }

    #[test]
    fn commands_need_absolute_executables_and_a_clean_environment() {
        let mut seal = CallSeal::none(Caller::Operator);
        seal.resources.commands.push(command(&["git", "status"]));
        assert!(seal.validate().is_err(), "a bare name is not pinned");
        seal.resources.commands[0] = command(&["/usr/bin/git", "status"]);
        assert!(seal.validate().is_ok());
        for name in [
            "PACER_KEY_X",
            "DYLD_INSERT_LIBRARIES",
            "LD_PRELOAD",
            "BASH_ENV",
            "pacer_token",
        ] {
            let mut c = command(&["/usr/bin/git", "status"]);
            c.env = Some(HashMap::from([(name.to_owned(), "x".to_owned())]));
            seal.resources.commands[0] = c;
            assert!(seal.validate().is_err(), "{name}");
        }
        seal.resources.commands = vec![command(&["/usr/bin/git"]), command(&["/opt/git"])];
        assert!(seal.validate().is_err(), "two executables with one name");
    }

    #[test]
    fn private_command_modes_cannot_be_issued() {
        let mut seal = CallSeal::none(Caller::Operator);
        let mut c = command(&["/usr/bin/ssh", "host"]);
        c.mode = Some(pacer_plugin_host::SpawnMode::SessionDuplex);
        seal.resources.commands.push(c);
        assert!(seal.validate().is_err());
    }

    #[test]
    fn removed_capabilities_cannot_be_issued() {
        let mut seal = CallSeal::none(Caller::Operator);
        seal.resources
            .secret_aliases
            .insert("a".into(), "env:A".into());
        assert!(seal.validate().is_err());
    }

    #[test]
    fn credentials_need_a_use_and_a_valid_reference() {
        let mut seal = CallSeal::none(Caller::Operator);
        seal.credentials.insert("env:TOKEN".into(), "s3".into());
        assert!(seal.validate().is_err(), "nothing uses it");
        seal.resources.http = Some(pacer_plugin_host::HttpResource {
            hosts: vec!["api.example.com".into()],
            origins: Some(vec!["https://api.example.com".into()]),
        });
        assert!(seal.validate().is_ok());
        seal.credentials
            .insert("not a reference".into(), "x".into());
        assert!(seal.validate().is_err());
    }

    #[test]
    fn a_seal_does_not_print_credentials() {
        let mut seal = CallSeal::none(Caller::Operator);
        seal.credentials
            .insert("env:TOKEN".into(), "hunter2".into());
        let text = format!("{seal:?}");
        assert!(text.contains("env:TOKEN") && !text.contains("hunter2"));
    }
}
