//! Staging for one planner's changes: reads, edits, ownership-aware writes and agent commands,
//! collected into a pure plan with no file effect until the engine commits it. As
//! `packages/plugin-sdk/src/install/plan.ts` and `prepared.ts`.
use crate::fsio::{Fs, Image};
use crate::fsx::{backup_path, sha256_hex, shell_command};
use crate::journal::PendingFile;
use crate::managed::managed_content;
use crate::record::{CommandUndo, FileChange, Managed, PlannerRecord};
use crate::undo::{UndoOp, merge_undo};
use pacer_foundation::api::{Code, CoreError};
use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    Connect,
    /// Automatic refresh: never moves files aside and never runs agent commands.
    Reconcile,
}

/// A skill an enabled plugin contributes, as the host hands it to the planner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanSkill {
    pub plugin: String,
    pub name: String,
    pub installed_name: String,
    pub description: String,
    pub body: String,
}

#[derive(Clone, Debug, Default)]
pub struct PlanEnv {
    /// The environment agent commands start with (the context's, not the process's).
    pub process_env: BTreeMap<String, String>,
    /// The user's home, for `~` in a status line command and for default folders.
    pub home: String,
    /// The agent CLI the planner runs (`claude`), looked up before planning; `None` when absent
    /// or when the plan may not run commands.
    pub binary: Option<String>,
    /// Plugin skills to install; `None` writes and removes nothing.
    pub skills: Option<Vec<PlanSkill>>,
    /// Installed names a plugin holds in place: neither written nor retired.
    pub skills_keep: Vec<String>,
    /// What collecting the skills said about those it left out; shown with the connect's notes.
    pub skill_notes: Vec<String>,
    pub now: i64,
    pub pacer_argv: Vec<String>,
    pub mcp: Option<bool>,
    pub folder: Option<String>,
    pub planner_account: Option<String>,
    pub planner_key: String,
    pub config_env: Option<BTreeMap<String, String>>,
    pub mode: Mode,
    pub skill_folder: Option<String>,
    /// A freshness read: a provider planner is asked `planner.plan`, with no effect authority.
    pub prepare_only: bool,
}

#[derive(Clone, Debug)]
pub struct CmdResult {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Runs an agent CLI (`claude mcp add ...`). Implementations bound the run to 30 seconds.
pub trait CommandRunner: Send + Sync {
    fn run(&self, argv: &[String], env: &BTreeMap<String, String>) -> Result<CmdResult, String>;
}

/// A runner that refuses everything: previews and tests that must not execute commands.
pub struct NoCommands;
impl CommandRunner for NoCommands {
    fn run(&self, argv: &[String], _: &BTreeMap<String, String>) -> Result<CmdResult, String> {
        Err(format!(
            "commands are not available: {}",
            shell_command(argv)
        ))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Created {
    Created,
    Updated,
    Unchanged,
    Restored,
    Kept,
    Edited,
}

#[derive(Default)]
struct Pending {
    order: Vec<String>,
    map: HashMap<String, PendingFile>,
}

impl Pending {
    fn get(&self, path: &str) -> Option<&PendingFile> {
        self.map.get(path)
    }
    fn set(&mut self, file: PendingFile) {
        if !self.map.contains_key(&file.path) {
            self.order.push(file.path.clone());
        }
        self.map.insert(file.path.clone(), file);
    }
    fn files(&self) -> Vec<PendingFile> {
        self.order
            .iter()
            .filter_map(|p| self.map.get(p).cloned())
            .collect()
    }
}

/// The result of planning: everything the engine needs to commit.
pub struct Prepared {
    pub record: PlannerRecord,
    pub files: Vec<PendingFile>,
    pub touched: Vec<String>,
    pub notes: Vec<String>,
}

pub struct Plan<'a> {
    fs: &'a Fs,
    runner: &'a dyn CommandRunner,
    pub env: PlanEnv,
    pub record: PlannerRecord,
    pub touched: Vec<String>,
    pub notes: Vec<String>,
    pending: Pending,
    command_undos: Vec<Vec<String>>,
    prior: Option<PlannerRecord>,
}

/// A planner failure: the TypeScript host reports these as `plugin_unavailable`.
fn fail(message: String) -> CoreError {
    CoreError::new(Code::PluginUnavailable, message)
}

fn unsafe_file(e: &CoreError) -> bool {
    e.code == Code::CapabilityDenied && e.message.starts_with("unsafe integration file")
}

impl<'a> Plan<'a> {
    pub fn new(
        fs: &'a Fs,
        runner: &'a dyn CommandRunner,
        env: PlanEnv,
        prior: Option<PlannerRecord>,
    ) -> Self {
        let original = prior.clone();
        let mut record =
            prior.unwrap_or_else(|| PlannerRecord::new(&env.planner_key, env.now, &env.pacer_argv));
        record.pacer_argv = env.pacer_argv.clone();
        if env.mcp.is_some() && env.mode != Mode::Reconcile {
            record.mcp = env.mcp;
        }
        if let Some(a) = &env.planner_account {
            record.account = Some(a.clone());
        }
        if let Some(f) = &env.folder {
            record.folder = Some(f.clone());
        }
        if let Some(c) = &env.config_env {
            record.config_env = Some(c.clone());
        }
        Self {
            fs,
            runner,
            env,
            record,
            touched: vec![],
            notes: vec![],
            pending: Pending::default(),
            command_undos: vec![],
            prior: original,
        }
    }

    /// The record this install replaces, as the manifest holds it.
    pub fn prior(&self) -> Option<&PlannerRecord> {
        self.prior.as_ref()
    }

    /// The engine's file layer, for a provider planner answering the plugin's reads.
    pub fn fs(&self) -> &Fs {
        self.fs
    }

    /// Run one command a provider planner asked for, with exactly `env`, and note its undo for
    /// compensation before the command starts (the TypeScript lease pins both first). The record
    /// is the provider's to return, so only the compensation list changes here.
    pub fn run_admitted(
        &mut self,
        argv: &[String],
        undo: Option<&[String]>,
        env: &BTreeMap<String, String>,
    ) -> Result<CmdResult, String> {
        if let Some(undo) = undo
            && !self.command_undos.iter().any(|c| c == undo)
        {
            self.command_undos.push(undo.to_vec());
        }
        self.runner.run(argv, env)
    }

    /// The environment of a command the lease admits (before the planner filter).
    pub fn command_environment(&self) -> BTreeMap<String, String> {
        self.command_env()
    }

    /// Take a provider planner's prepared plan as this plan's result: the record, the file
    /// images, what it touched and its notes. The caller has already validated all of it.
    pub fn adopt(
        &mut self,
        record: PlannerRecord,
        files: Vec<PendingFile>,
        touched: Vec<String>,
        notes: Vec<String>,
    ) {
        self.record = record;
        self.pending = Pending::default();
        for file in files {
            self.pending.set(file);
        }
        self.touched = touched;
        self.notes = notes;
    }

    /// The regular files directly under `dir` whose name matches `glob` (`*` wildcards), as
    /// `capability.fs.list` returned them. A missing directory lists nothing; a link or a
    /// directory that is not a regular one is refused.
    pub fn list(&self, dir: &str, glob: &str) -> Result<Vec<String>, CoreError> {
        let path = self.fs.confine(Path::new(dir))?;
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(fail(format!("cannot list {dir}: {e}"))),
        };
        if !meta.is_dir() {
            return Err(CoreError::new(
                Code::CapabilityDenied,
                "planner discovery requires a regular directory",
            ));
        }
        let mut out = Vec::new();
        for entry in
            std::fs::read_dir(&path).map_err(|e| fail(format!("cannot list {dir}: {e}")))?
        {
            let entry = entry.map_err(|e| fail(format!("cannot list {dir}: {e}")))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let is_file = entry.file_type().is_ok_and(|t| t.is_file());
            if is_file && glob_match(glob, &name) {
                out.push(entry.path().to_string_lossy().into_owned());
            }
            if out.len() > 1000 {
                return Err(CoreError::new(
                    Code::TooLarge,
                    "planner source discovery exceeds limit",
                ));
            }
        }
        out.sort();
        Ok(out)
    }

    pub fn pacer_home(&self) -> &Path {
        self.fs.pacer_home()
    }

    /// Admit one script outside the agent's folder that the planner has vetted (a status line
    /// script), for reading and editing in this transaction.
    pub fn allow_source(&self, path: &str) {
        self.fs.allow_file(Path::new(path));
    }

    fn external(&self, path: &str) -> Result<Option<Image>, CoreError> {
        self.fs.read(Path::new(path))
    }

    fn image(&self, path: &str) -> Result<Option<Image>, CoreError> {
        match self.pending.get(path) {
            None => self.external(path),
            Some(p) => Ok(p.after.as_ref().map(|text| Image {
                text: text.clone(),
                mode: p.mode.or(p.before_mode).unwrap_or(0o600),
            })),
        }
    }

    pub fn read(&self, path: &str) -> Result<Option<String>, CoreError> {
        Ok(self.image(path)?.map(|i| i.text))
    }

    fn backup(&self, path: &str) -> Result<String, CoreError> {
        let mut occupied: std::collections::HashSet<String> =
            self.pending.map.keys().cloned().collect();
        loop {
            let candidate = backup_path(path, self.env.now, &|n| occupied.contains(n));
            if self.external(&candidate)?.is_none() && self.pending.get(&candidate).is_none() {
                return Ok(candidate);
            }
            occupied.insert(candidate);
        }
    }

    /// Replace the file's text with `f(old)`, recording `undo` so disconnect can take it out.
    pub fn edit(
        &mut self,
        path: &str,
        f: impl FnOnce(Option<&str>) -> Result<String, CoreError>,
        undo: Vec<UndoOp>,
        backup_dir: Option<&str>,
    ) -> Result<bool, CoreError> {
        self.stage(path, f, undo, backup_dir)
    }

    fn stage(
        &mut self,
        path: &str,
        f: impl FnOnce(Option<&str>) -> Result<String, CoreError>,
        undo: Vec<UndoOp>,
        backup_dir: Option<&str>,
    ) -> Result<bool, CoreError> {
        let image = self.image(path)?;
        let old = image.as_ref().map(|i| i.text.as_str());
        let next = f(old).map_err(|e| fail(format!("cannot update {path}: {}", e.message)))?;
        let prior_idx = self.record.files.iter().position(|x| x.path == path);
        if prior_idx.is_some_and(|i| self.record.files[i].action == "moved") {
            return Err(fail(format!("cannot update {path}: already moved aside")));
        }
        if prior_idx.is_none() && Some(next.as_str()) == old {
            return Ok(false);
        }
        let mut change = match prior_idx {
            Some(i) => self.record.files[i].clone(),
            None => FileChange {
                path: path.to_string(),
                action: if old.is_none() { "created" } else { "edited" }.into(),
                backup: match old {
                    None => None,
                    Some(_) => {
                        let base = match backup_dir {
                            Some(d) => Path::new(d)
                                .join(Path::new(path).file_name().unwrap_or_default())
                                .to_string_lossy()
                                .into_owned(),
                            None => path.to_string(),
                        };
                        Some(self.backup(&base)?)
                    }
                },
                exact: Some(true),
                undo: vec![],
                after_hash: None,
                managed: None,
            },
        };
        if prior_idx.is_some()
            && (old.is_none()
                || Some(sha256_hex(old.unwrap_or("").as_bytes())) != change.after_hash)
        {
            change.exact = Some(false);
        }
        change.undo = merge_undo(&change.undo, &undo);
        change.after_hash = Some(sha256_hex(next.as_bytes()));
        change.managed = Some(Managed {
            schema: 1,
            hash: sha256_hex(managed_content(&next, &change.undo)?.as_bytes()),
        });
        // Publish only after every read and computation succeeded. The first observed before
        // image and mode stay the precondition of the commit.
        if prior_idx.is_none()
            && let (Some(backup), Some(img)) = (&change.backup, &image)
        {
            self.pending.set(PendingFile {
                path: backup.clone(),
                before: None,
                after: Some(img.text.clone()),
                mode: Some(img.mode & 0o700),
                before_mode: None,
            });
        }
        match prior_idx {
            Some(i) => self.record.files[i] = change,
            None => self.record.files.push(change),
        }
        let staged = self.pending.get(path).cloned();
        self.pending.set(PendingFile {
            path: path.to_string(),
            before: staged
                .as_ref()
                .map_or_else(|| old.map(str::to_string), |s| s.before.clone()),
            after: Some(next.clone()),
            mode: None,
            before_mode: match &staged {
                Some(s) => s.before_mode,
                None => image.as_ref().map(|i| i.mode & 0o700),
            },
        });
        let changed = Some(next.as_str()) != old;
        if changed && !self.touched.iter().any(|t| t == path) {
            self.touched.push(path.to_string());
        }
        Ok(changed)
    }

    /// Write a file pacer may own, never one it does not. An existing file pacer did not record
    /// is kept as is. A recorded file the person has not edited follows the new text; an edited
    /// one is left and reported; one that was deleted comes back.
    pub fn create_if_absent(&mut self, path: &str, text: &str) -> Result<Created, CoreError> {
        let image = match self.image(path) {
            Ok(i) => i,
            Err(e) if unsafe_file(&e) => {
                let prior = self.record.files.iter().position(|f| f.path == path);
                if let Some(i) = prior {
                    self.record.files.remove(i);
                    self.notes.push(format!("left {path}: it is no longer a regular file pacer wrote, so pacer forgot it"));
                } else {
                    self.notes.push(format!("kept {path}: something that is not a regular file is there, and pacer did not write it"));
                }
                return Ok(Created::Kept);
            }
            Err(e) => return Err(e),
        };
        let prior = self.record.files.iter().position(|f| f.path == path);
        if let Some(i) = prior
            && self.record.files[i].action == "moved"
        {
            self.notes
                .push(format!("kept {path}: pacer moved the original aside"));
            return Ok(Created::Kept);
        }
        let Some(i) = prior else {
            if image.is_some() {
                self.notes.push(format!(
                    "kept {path}: it already exists and pacer did not write it"
                ));
                return Ok(Created::Kept);
            }
            self.stage(path, |_| Ok(text.to_string()), vec![], None)?;
            return Ok(Created::Created);
        };
        let Some(image) = image else {
            // The person deleted it; a fresh record entry says pacer wrote this copy.
            self.record.files.remove(i);
            self.stage(path, |_| Ok(text.to_string()), vec![], None)?;
            return Ok(Created::Restored);
        };
        if Some(sha256_hex(image.text.as_bytes())) != self.record.files[i].after_hash {
            self.notes.push(format!("left {path} as you changed it"));
            return Ok(Created::Edited);
        }
        Ok(
            if self.stage(path, |_| Ok(text.to_string()), vec![], None)? {
                Created::Updated
            } else {
                Created::Unchanged
            },
        )
    }

    /// Stop owning a recorded file pacer created: removed when unedited, otherwise left and
    /// reported. Either way the record forgets it. Returns `removed|edited|absent|unowned`.
    pub fn remove_owned(&mut self, path: &str) -> Result<&'static str, CoreError> {
        let Some(i) = self.record.files.iter().position(|f| f.path == path) else {
            return Ok("unowned");
        };
        if self.record.files[i].action != "created" {
            return Ok("unowned");
        }
        let image = match self.image(path) {
            Ok(i) => i,
            Err(e) if unsafe_file(&e) => {
                self.record.files.remove(i);
                self.notes.push(format!(
                    "left {path}: it is no longer a regular file pacer wrote, so pacer forgot it"
                ));
                return Ok("edited");
            }
            Err(e) => return Err(e),
        };
        let prior = self.record.files.remove(i);
        let Some(image) = image else {
            return Ok("absent");
        };
        if Some(sha256_hex(image.text.as_bytes())) != prior.after_hash {
            self.notes.push(format!("left {path} as you changed it"));
            return Ok("edited");
        }
        let staged = self.pending.get(path).cloned();
        self.pending.set(PendingFile {
            path: path.to_string(),
            before: Some(
                staged
                    .as_ref()
                    .and_then(|s| s.before.clone())
                    .unwrap_or_else(|| image.text.clone()),
            ),
            after: None,
            mode: None,
            before_mode: staged
                .as_ref()
                .map_or(Some(image.mode & 0o700), |s| s.before_mode),
        });
        if !self.touched.iter().any(|t| t == path) {
            self.touched.push(path.to_string());
        }
        Ok("removed")
    }

    /// Move a file pacer replaces out of the way, keeping it as a backup.
    pub fn move_aside(&mut self, path: &str) -> Result<(), CoreError> {
        if self.env.mode == Mode::Reconcile {
            return Ok(());
        }
        if self.record.files.iter().any(|f| f.path == path) {
            self.notes
                .push(format!("{path} already recorded; skipping move"));
            return Ok(());
        }
        let Some(image) = self.image(path)? else {
            return Ok(());
        };
        let backup = self.backup(path)?;
        self.pending.set(PendingFile {
            path: backup.clone(),
            before: None,
            after: Some(image.text.clone()),
            mode: Some(image.mode & 0o700),
            before_mode: None,
        });
        self.pending.set(PendingFile {
            path: path.to_string(),
            before: Some(image.text),
            after: None,
            mode: None,
            before_mode: Some(image.mode & 0o700),
        });
        self.record.files.push(FileChange {
            path: path.to_string(),
            action: "moved".into(),
            backup: Some(backup),
            exact: None,
            undo: vec![],
            after_hash: None,
            managed: None,
        });
        self.touched.push(path.to_string());
        Ok(())
    }

    fn record_undo(&mut self, undo: Option<&[String]>) {
        let Some(undo) = undo else { return };
        if !self.record.commands.iter().any(|c| c.undo == undo) {
            self.record.commands.push(CommandUndo {
                undo: undo.to_vec(),
            });
        }
        if !self.command_undos.iter().any(|c| c == undo) {
            self.command_undos.push(undo.to_vec());
        }
    }

    /// The request context's environment with its HOME, plus the account's config variable. The
    /// process environment is never consulted, so a context built over a temp home stays there.
    fn command_env(&self) -> BTreeMap<String, String> {
        let mut env: BTreeMap<String, String> = self.env.process_env.clone();
        if !self.env.home.is_empty() {
            env.insert("HOME".into(), self.env.home.clone());
        }
        env.extend(self.env.config_env.clone().unwrap_or_default());
        env
    }

    /// Run an agent command and note a failure. `undo` is recorded even when the run failed.
    pub fn run(
        &mut self,
        argv: &[String],
        undo: Option<&[String]>,
        quiet: bool,
        success_note: Option<&str>,
    ) -> Result<(), CoreError> {
        if self.env.mode == Mode::Reconcile {
            return Err(fail(
                "automatic refresh cannot execute agent commands".into(),
            ));
        }
        match self.runner.run(argv, &self.command_env()) {
            Ok(r) => {
                if r.code == 0
                    && let Some(n) = success_note
                {
                    self.notes.push(n.to_string());
                }
                if !quiet && r.code != 0 {
                    let first = if r.stderr.is_empty() {
                        &r.stdout
                    } else {
                        &r.stderr
                    };
                    self.notes.push(format!(
                        "`{}` failed (exit {}): {}",
                        shell_command(argv),
                        r.code,
                        first.lines().next().unwrap_or("")
                    ));
                }
            }
            Err(e) if !quiet => self
                .notes
                .push(format!("`{}` failed: {e}", shell_command(argv))),
            Err(_) => {}
        }
        self.record_undo(undo);
        Ok(())
    }

    /// As `run`, but the result is returned for decisions.
    pub fn run_raw(
        &mut self,
        argv: &[String],
        undo: Option<&[String]>,
    ) -> Result<CmdResult, CoreError> {
        if self.env.mode == Mode::Reconcile {
            return Err(fail(
                "automatic refresh cannot execute agent commands".into(),
            ));
        }
        let result = self.runner.run(argv, &self.command_env());
        self.record_undo(undo);
        result.map_err(fail)
    }

    /// Undo commands this plan ran, newest first. Failures become notes.
    pub fn rollback(&mut self) {
        let undos: Vec<_> = self.command_undos.drain(..).rev().collect();
        for undo in undos {
            if let Err(e) = self.runner.run(&undo, &self.command_env()) {
                self.notes.push(format!("rollback command failed: {e}"));
            }
        }
        self.pending = Pending::default();
    }

    pub fn finish_ref(&self, reconcile_images: bool) -> Prepared {
        let mut record = self.record.clone();
        record.notes = self.notes.clone();
        let files = self
            .pending
            .files()
            .into_iter()
            .filter(|f| reconcile_images || f.before != f.after)
            .collect();
        Prepared {
            record,
            files,
            touched: self.touched.clone(),
            notes: self.notes.clone(),
        }
    }
}

/// Runs agent CLIs as child processes with exactly the environment given, each bounded to 30
/// seconds. Both pipes are drained while waiting, so a chatty child cannot block on a full pipe.
/// Children start in `cwd` (the user's home, as the TypeScript host did).
#[derive(Default)]
pub struct ProcessRunner {
    pub cwd: Option<std::path::PathBuf>,
}

/// A single-segment glob: `*` matches any run of characters, everything else matches itself.
pub fn glob_match(glob: &str, name: &str) -> bool {
    fn go(g: &[char], n: &[char]) -> bool {
        match g.split_first() {
            None => n.is_empty(),
            Some(('*', rest)) => (0..=n.len()).any(|i| go(rest, &n[i..])),
            Some((c, rest)) => n.first() == Some(c) && go(rest, &n[1..]),
        }
    }
    let (g, n): (Vec<char>, Vec<char>) = (glob.chars().collect(), name.chars().collect());
    go(&g, &n)
}

impl CommandRunner for ProcessRunner {
    fn run(&self, argv: &[String], env: &BTreeMap<String, String>) -> Result<CmdResult, String> {
        use std::{
            io::Read,
            process::{Command, Stdio},
            time::{Duration, Instant},
        };
        fn drain(mut pipe: impl Read + Send + 'static) -> std::thread::JoinHandle<Vec<u8>> {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = pipe.read_to_end(&mut buf);
                buf
            })
        }
        let (program, args) = argv.split_first().ok_or("empty command")?;
        let mut command = Command::new(program);
        if let Some(cwd) = &self.cwd {
            command.current_dir(cwd);
        }
        let mut child = command
            .args(args)
            .env_clear()
            .envs(env)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| e.to_string())?;
        let out = child.stdout.take().map(drain);
        let err = child.stderr.take().map(drain);
        let deadline = Instant::now() + Duration::from_secs(30);
        let status = loop {
            match child.try_wait().map_err(|e| e.to_string())? {
                Some(status) => break status,
                None if Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("timed out".into());
                }
                None => std::thread::sleep(Duration::from_millis(10)),
            }
        };
        let text = |h: Option<std::thread::JoinHandle<Vec<u8>>>| {
            h.and_then(|h| h.join().ok())
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_default()
        };
        Ok(CmdResult {
            code: status.code().unwrap_or(-1),
            stdout: text(out),
            stderr: text(err),
        })
    }
}
