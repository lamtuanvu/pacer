//! The connect transaction: preview with a revision, connect with consent bound to it, undo of
//! the last connect from its snapshot, disconnect from recorded actions, and crash recovery.
//! As `src/core/setup.ts`, `src/plugins/planner-install.ts` and the plugin SDK's uninstall.
use crate::fsio::Fs;
use crate::fsx::sha256_hex;
use crate::journal::{PendingFile, commit_install, manifest_path, recover_install};
use crate::lock::{wait_from_env, with_install_lock};
use crate::plan::{CommandRunner, Plan, PlanEnv, Prepared};
use crate::record::{Manifest, PlannerRecord};
use crate::snapshots::{self, Expect, SnapshotChange};
use crate::undo::apply_undo;
use pacer_foundation::api::{Code, CoreError};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path, time::Duration};

/// A repair can be undone for 7 days after the connect that changed files.
pub const UNDO_WINDOW_S: i64 = 7 * 86_400;
pub const UNDO_CAP_NOTE: &str =
    "Undo is unavailable for this connect: it changed more data than the snapshot size limit.";
pub const UNDO_SWAP_NOTE: &str =
    "Undo is unavailable for this connect: the saved snapshot could not be finalized.";
const REASON_TOO_LARGE: &str = "too large to keep a copy";
const REASON_SWAP: &str = "a saved copy could not be kept";
const REASON_NONE: &str = "no pacer file changes to undo";

/// What a planner wants previewed: the files it would write and the user-owned ones it leaves.
#[derive(Default)]
pub struct PreviewFiles {
    pub files: Vec<String>,
    pub kept: Vec<String>,
    /// Paths of contributed skills (written only where nothing of the person's is) and their text.
    pub skill_texts: BTreeMap<String, String>,
    pub detail: Option<Value>,
    /// A provider planner's own per-file verdicts and undo line, shown in place of the engine's.
    pub changes: Option<Vec<PreviewChange>>,
    pub undo: Option<String>,
}

/// What a provider planner needs to prepare an uninstall: the record, the file layer and the
/// way to run a recorded command's undo.
pub struct UninstallInput<'a> {
    pub fs: &'a Fs,
    pub runner: &'a dyn CommandRunner,
    pub key: &'a str,
    pub prior: &'a PlannerRecord,
    pub home: &'a str,
    pub search_path: &'a str,
}

/// A prepared uninstall: the file changes and the report.
pub type UninstallPlan = (Vec<PendingFile>, UninstallReport);

/// One compiled-in agent adapter (S4.4 supplies the four real ones).
pub trait Planner: Send + Sync {
    /// The agent id the operations use: `claude-code`, `codex`, `cursor`, `opencode`.
    fn agent(&self) -> &str;
    /// Stage everything a connect writes. Must be pure apart from `plan`'s own commands.
    fn plan(&self, plan: &mut Plan) -> Result<(), CoreError>;
    /// What a preview lists. `fs` reads the agent's files for the planner's `detail` text.
    fn preview_files(&self, env: &PlanEnv, fs: &Fs) -> Result<PreviewFiles, CoreError>;
    /// Binaries recorded undo commands may run (`claude` for `mcp remove`).
    fn command_binaries(&self) -> Vec<String> {
        vec![]
    }
    /// Runs one vetted recorded undo command; `true` when it exited 0. A planner may probe
    /// first and say what happened in `notes`.
    fn undo_command(
        &self,
        argv: &[String],
        env: &BTreeMap<String, String>,
        runner: &dyn CommandRunner,
        _notes: &mut Vec<String>,
    ) -> bool {
        runner.run(argv, env).is_ok_and(|r| r.code == 0)
    }
    /// The one environment variable naming this agent's account folder (`CLAUDE_CONFIG_DIR`).
    fn config_variable(&self) -> Option<&str> {
        None
    }
    /// A provider planner prepares its own uninstall (the plugin's `planner.uninstall`, which also
    /// runs the recorded command undos). `None` leaves the generic file undo and the vetted
    /// command undos to the engine.
    fn prepare_uninstall(
        &self,
        _input: &UninstallInput<'_>,
    ) -> Option<Result<UninstallPlan, CoreError>> {
        None
    }
    /// The planner is only the generic file undo of a planner nobody serves now: a record with
    /// pending command undos cannot be removed (`prepareMissing` of `src/install/uninstall.ts`).
    fn files_only(&self) -> bool {
        false
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PreviewChange {
    pub path: String,
    pub change: &'static str,
}

/// The last connect's snapshot: its revision, time and what undo would do to each file.
pub type UndoOffer = (String, i64, Vec<(String, &'static str)>);

#[derive(Debug, Clone)]
pub struct Preview {
    pub agent: String,
    pub files: Vec<String>,
    pub changes: Vec<PreviewChange>,
    pub undo: String,
    pub detail: Option<Value>,
    pub revision: String,
    /// The last connect's snapshot, when undo is still on offer.
    pub undo_snapshot: Option<UndoOffer>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct UndoInfo {
    pub available: bool,
    pub revision: Option<String>,
    pub reason: Option<String>,
}

#[derive(Debug)]
pub struct ConnectOutcome {
    pub installed: Vec<String>,
    pub notes: Vec<String>,
    pub undo: UndoInfo,
    /// The record the transaction wrote (or, for a prepare-only run, would write).
    pub record: PlannerRecord,
}

/// The reconcile check of the caller: sees the manifest and the prepared plan (unchanged images
/// included) before anything is written, may refuse it, and may amend the record.
pub type PrepareHook<'a> = &'a mut dyn FnMut(&Manifest, &mut Prepared) -> Result<(), CoreError>;

#[derive(Debug, Default)]
pub struct UndoOutcome {
    pub restored: Vec<String>,
    pub removed: Vec<String>,
    pub reverted: Vec<String>,
    pub kept: Vec<String>,
}

#[derive(Debug, Default)]
pub struct UninstallReport {
    pub restored: Vec<String>,
    pub removed: Vec<String>,
    pub reverted: Vec<String>,
    pub notes: Vec<String>,
    /// A file that could not be reverted: disconnect refuses and keeps the record.
    pub incomplete: bool,
}

pub struct Engine {
    pub fs: Fs,
    pub runner: Box<dyn CommandRunner>,
    pub lock_wait: Duration,
    /// Where an allowlisted agent CLI is looked up for recorded command undos.
    pub search_path: String,
    pub home: String,
}

/// Recorded cleanup limits: the stored vectors are arguments only.
const MAX_UNDO_COMMANDS: usize = 64;
const MAX_UNDO_BYTES: usize = 1_048_576;

pub fn which(name: &str, path: &str) -> Option<String> {
    use std::os::unix::fs::PermissionsExt;
    path.split(':')
        .filter(|d| d.starts_with('/'))
        .find_map(|dir| {
            let candidate = Path::new(dir).join(name);
            let meta = std::fs::metadata(&candidate).ok()?;
            (meta.is_file() && meta.permissions().mode() & 0o111 != 0)
                .then(|| candidate.to_string_lossy().into_owned())
        })
}

/// One recorded undo, vetted: the engine's own program, the stored arguments, a minimal environment.
struct VettedUndo {
    argv: Vec<String>,
    env: BTreeMap<String, String>,
}

fn read_manifest(fs: &Fs) -> Result<Manifest, CoreError> {
    match fs.read_text(&manifest_path(fs.pacer_home()))? {
        None => Ok(Manifest::default()),
        Some(text) => Manifest::parse(&text).map_err(|e| {
            CoreError::new(
                Code::Conflict,
                format!("install-manifest.json is not valid: {e}"),
            )
        }),
    }
}

fn prior_record(manifest: &Manifest, key: &str) -> Result<Option<PlannerRecord>, CoreError> {
    manifest.record(key).map_err(|e| {
        CoreError::new(
            Code::Conflict,
            format!("install-manifest.json record for {key} is not valid: {e}"),
        )
    })
}

impl Engine {
    pub fn new(fs: Fs, runner: Box<dyn CommandRunner>) -> Self {
        Self {
            fs,
            runner,
            lock_wait: wait_from_env(),
            search_path: std::env::var("PATH").unwrap_or_default(),
            home: std::env::var("HOME").unwrap_or_default(),
        }
    }

    /// Service start: roll back an interrupted transaction and drop expired snapshots. Best
    /// effort and never waits: a busy lock means a connect is in flight and will do the same.
    pub fn startup(&self, now: i64) -> Result<(), CoreError> {
        with_install_lock(&self.fs, Duration::ZERO, || {
            recover_install(&self.fs)?;
            snapshots::prune(&self.fs, "", now);
            Ok(())
        })
    }

    /// Drops expired undo snapshots only, for a long-running service that gets no connect or
    /// restart. Never waits: a busy lock means a connect is in flight and prunes itself.
    pub fn prune_expired(&self, now: i64) -> Result<(), CoreError> {
        with_install_lock(&self.fs, Duration::ZERO, || {
            snapshots::prune(&self.fs, "", now);
            Ok(())
        })
    }

    pub fn preview(&self, planner: &dyn Planner, env: &PlanEnv) -> Result<Preview, CoreError> {
        let manifest = read_manifest(&self.fs)?;
        let prior = prior_record(&manifest, &env.planner_key)?;
        let want = planner.preview_files(env, &self.fs)?;
        let given = want.changes.clone();
        let mut changes = Vec::new();
        for path in want.files.iter().filter(|_| given.is_none()) {
            let old = prior
                .as_ref()
                .and_then(|r| r.files.iter().find(|f| f.path == *path));
            let text = match self.fs.read_text(Path::new(path)) {
                Ok(t) => t,
                // Something that is not a regular file is there: never read, never touched.
                Err(e) if e.code == Code::CapabilityDenied => {
                    changes.push(PreviewChange {
                        path: path.clone(),
                        change: "kept",
                    });
                    continue;
                }
                Err(e) => return Err(e),
            };
            let hash = text.as_ref().map(|t| sha256_hex(t.as_bytes()));
            let change = if let Some(skill) = want.skill_texts.get(path) {
                match (old, &text) {
                    (None, None) => "create",
                    (None, Some(_)) => "kept",
                    (Some(_), None) => "restore",
                    (Some(o), Some(_)) if o.after_hash.is_none() || hash != o.after_hash => "kept",
                    (Some(_), Some(t)) if t == skill => "unchanged",
                    (Some(_), Some(_)) => "update",
                }
            } else if old
                .is_some_and(|o| o.after_hash.is_some() && text.is_some() && hash == o.after_hash)
            {
                "unchanged"
            } else if old.is_some() {
                "restore"
            } else if text.is_none() {
                "create"
            } else {
                "update"
            };
            changes.push(PreviewChange {
                path: path.clone(),
                change,
            });
        }
        changes.extend(
            want.kept
                .iter()
                .filter(|_| given.is_none())
                .map(|path| PreviewChange {
                    path: path.clone(),
                    change: "kept",
                }),
        );
        if let Some(given) = given {
            changes = given;
        }
        let undo = want
            .undo
            .clone()
            .unwrap_or_else(|| format!("pacer uninstall {}", env.planner_key));
        let basis = json!({
            "agent": planner.agent(),
            "key": env.planner_key,
            "folder": env.folder,
            "argv": env.pacer_argv,
            "mcp": env.mcp,
            "skillFolder": env.skill_folder,
            "files": want.files,
            "changes": changes.iter().map(|c| json!({"path": c.path, "change": c.change})).collect::<Vec<_>>(),
            "undo": undo,
            "detail": want.detail,
        });
        let undo_snapshot = prior
            .as_ref()
            .and_then(|r| r.undo_connect.as_ref())
            .map(|s| {
                (
                    s.revision.clone(),
                    s.at,
                    s.files
                        .iter()
                        .map(|f| {
                            (
                                f.path.clone(),
                                if f.before_hash.is_some() {
                                    "restore"
                                } else {
                                    "remove"
                                },
                            )
                        })
                        .collect(),
                )
            });
        Ok(Preview {
            agent: planner.agent().to_string(),
            files: want.files,
            changes,
            undo,
            detail: want.detail,
            revision: sha256_hex(pacer_js_json::stringify(&basis).as_bytes()),
            undo_snapshot,
        })
    }

    /// Apply the planner's changes as one transaction.
    pub fn connect(
        &self,
        planner: &dyn Planner,
        env: PlanEnv,
        consent: bool,
        preview_revision: Option<&str>,
    ) -> Result<ConnectOutcome, CoreError> {
        if !consent {
            return Err(
                CoreError::new(Code::NotAllowed, "connecting an agent requires consent")
                    .hint("Review agent.preview, then pass consent: true"),
            );
        }
        with_install_lock(&self.fs, self.lock_wait, || {
            recover_install(&self.fs)?;
            let preview = self.preview(planner, &env)?;
            if preview_revision.is_some_and(|r| r != preview.revision) {
                return Err(CoreError::new(
                    Code::Conflict,
                    "The integration target changed after preview",
                )
                .hint("Review a fresh repair preview before applying changes."));
            }
            let mut manifest = read_manifest(&self.fs)?;
            let prior = prior_record(&manifest, &env.planner_key)?;
            let mut plan = Plan::new(&self.fs, &*self.runner, env.clone(), prior.clone());
            let result = self.commit_plan(
                planner,
                &mut plan,
                &mut manifest,
                prior,
                (&preview.revision, &env),
                None,
            );
            if result.is_err() {
                plan.rollback();
            }
            result
        })
    }

    /// Bring a recorded integration up to date with this build's assets (`pacer integrations
    /// refresh`, the reconcile of `src/install/reconcile.ts`): never moves files aside and never
    /// runs agent commands. `check` runs on the prepared plan before anything is written. With
    /// `prepare_only` nothing is written, no lock is taken and no recovery runs (a freshness read).
    pub fn reconcile(
        &self,
        planner: &dyn Planner,
        env: PlanEnv,
        prepare_only: bool,
        check: PrepareHook<'_>,
    ) -> Result<ConnectOutcome, CoreError> {
        let mut run = || -> Result<ConnectOutcome, CoreError> {
            if !prepare_only {
                recover_install(&self.fs)?;
            }
            let mut manifest = read_manifest(&self.fs)?;
            let prior = prior_record(&manifest, &env.planner_key)?;
            let env = PlanEnv {
                prepare_only,
                ..env.clone()
            };
            let mut plan = Plan::new(&self.fs, &*self.runner, env.clone(), prior.clone());
            let result = self.commit_plan(
                planner,
                &mut plan,
                &mut manifest,
                prior,
                ("", &env),
                Some((prepare_only, check)),
            );
            if result.is_err() || prepare_only {
                plan.rollback();
            }
            result
        };
        if prepare_only {
            run()
        } else {
            with_install_lock(&self.fs, self.lock_wait, run)
        }
    }

    /// The record keys of one agent: `claude-code` and every `claude-code#account`.
    pub fn keys_of(&self, agent: &str) -> Result<Vec<String>, CoreError> {
        let manifest = read_manifest(&self.fs)?;
        Ok(manifest
            .planners
            .keys()
            .filter(|k| k.split('#').next() == Some(agent))
            .cloned()
            .collect())
    }

    /// The install manifest as it is now.
    pub fn manifest(&self) -> Result<Manifest, CoreError> {
        read_manifest(&self.fs)
    }

    /// The record of one key, when there is one.
    pub fn record(&self, key: &str) -> Result<Option<PlannerRecord>, CoreError> {
        prior_record(&read_manifest(&self.fs)?, key)
    }

    fn commit_plan(
        &self,
        planner: &dyn Planner,
        plan: &mut Plan,
        manifest: &mut Manifest,
        prior: Option<PlannerRecord>,
        (revision, env): (&str, &PlanEnv),
        hook: Option<(bool, PrepareHook<'_>)>,
    ) -> Result<ConnectOutcome, CoreError> {
        planner.plan(plan)?;
        let reconcile = env.mode == crate::plan::Mode::Reconcile;
        let mut prepared = plan.finish_ref(reconcile);
        for f in &prepared.files {
            let image = self.fs.read(Path::new(&f.path))?;
            let same_text = image.as_ref().map(|i| i.text.as_str()) == f.before.as_deref();
            let same_mode = match (&image, f.before_mode) {
                (Some(i), Some(m)) => i.mode & 0o700 == m,
                _ => true,
            };
            if !same_text || !same_mode {
                return Err(CoreError::new(
                    Code::Conflict,
                    "installation before-image or mode changed",
                ));
            }
        }
        let mut prepare_only = false;
        if let Some((only, check)) = hook {
            check(manifest, &mut prepared)?;
            prepare_only = only;
        }
        let Prepared {
            mut record,
            files,
            touched,
            notes,
        } = prepared;
        for f in &record.files {
            self.fs.confine(Path::new(&f.path))?;
        }
        if prepare_only {
            return Ok(ConnectOutcome {
                installed: touched,
                notes,
                undo: UndoInfo::default(),
                record,
            });
        }
        let changed: Vec<PendingFile> = files.into_iter().filter(|f| f.before != f.after).collect();
        let mut host_notes: Vec<String> = env.skill_notes.clone();
        let (mut staged, mut clear_after) = (None, false);
        record.undone_at = None;
        if !reconcile && !changed.is_empty() {
            let view: Vec<SnapshotChange> = changed
                .iter()
                .map(|f| SnapshotChange {
                    path: &f.path,
                    before: f.before.as_deref(),
                    mode: f.before_mode,
                    after: f.after.as_deref(),
                })
                .collect();
            // Staged beside the live snapshot; swapped in only after the manifest commits.
            match snapshots::stage(&self.fs, &env.planner_key, &view, Some(revision), env.now)? {
                Some(s) => {
                    record.undo_connect = Some(s.snapshot.clone());
                    staged = Some(s);
                }
                None => {
                    record.undo_connect = None;
                    host_notes.push(UNDO_CAP_NOTE.to_string());
                    clear_after = true;
                }
            }
        } else {
            record.undo_connect = prior.and_then(|p| p.undo_connect);
        }
        manifest.set(&env.planner_key, &record);
        let text = manifest.render();
        if let Err(e) = commit_install(&self.fs, &changed, &text) {
            if let Some(s) = &staged {
                snapshots::discard_staged(&s.dir);
            }
            return Err(e);
        }
        let swapped = match &staged {
            Some(s) => snapshots::commit_staged(&self.fs, &env.planner_key, &s.dir, env.now),
            None => {
                if clear_after {
                    snapshots::clear(&self.fs, &env.planner_key);
                }
                Ok(())
            }
        };
        if swapped.is_err() {
            // The commit landed; report undo as unavailable instead of failing later on a missing copy.
            if let Some(s) = &staged {
                snapshots::discard_staged(&s.dir);
            }
            snapshots::clear(&self.fs, &env.planner_key);
            record.undo_connect = None;
            manifest.set(&env.planner_key, &record);
            let _ = self.fs.write(
                &manifest_path(self.fs.pacer_home()),
                &manifest.render(),
                None,
            );
            host_notes.push(UNDO_SWAP_NOTE.to_string());
        }
        let undo = match &record.undo_connect {
            Some(s) => UndoInfo {
                available: true,
                revision: Some(s.revision.clone()),
                reason: None,
            },
            None => UndoInfo {
                available: false,
                revision: None,
                reason: Some(
                    if host_notes.iter().any(|n| n == UNDO_CAP_NOTE) {
                        REASON_TOO_LARGE
                    } else if host_notes.iter().any(|n| n == UNDO_SWAP_NOTE) {
                        REASON_SWAP
                    } else {
                        REASON_NONE
                    }
                    .into(),
                ),
            },
        };
        Ok(ConnectOutcome {
            installed: touched,
            notes: notes.into_iter().chain(host_notes).collect(),
            undo,
            record,
        })
    }

    /// Undo exactly the last file-changing connect, within seven days, bound to its snapshot.
    pub fn undo(
        &self,
        agent: &str,
        key: &str,
        now: i64,
        consent: bool,
        revision: Option<&str>,
    ) -> Result<UndoOutcome, CoreError> {
        if !consent {
            return Err(
                CoreError::new(Code::NotAllowed, "undoing a repair requires consent").hint(
                    "Review that pacer will restore the previous copies, then pass consent: true",
                ),
            );
        }
        let stale = || {
            CoreError::new(Code::Conflict, "The undo target changed after preview")
                .hint("Review a fresh repair preview before undoing.")
        };
        // The record is looked for first, as `undoPlannerRepair` does: no record is `not_found`
        // whatever revision was sent; a missing or stale revision is refused after that.
        let revision = revision.filter(|r| !r.is_empty());
        with_install_lock(&self.fs, self.lock_wait, || {
            recover_install(&self.fs)?;
            let mut manifest = read_manifest(&self.fs)?;
            let prior = prior_record(&manifest, key)?;
            let Some((prior, snap)) = prior.and_then(|p| p.undo_connect.clone().map(|s| (p, s)))
            else {
                return Err(CoreError::new(
                    Code::NotFound,
                    format!("No pacer repair is recorded for {agent}"),
                )
                .hint("Connect the agent first, then undo a repair from Diagnostics."));
            };
            if revision.is_none_or(|r| r != snap.revision) {
                return Err(stale());
            }
            if now - snap.at > UNDO_WINDOW_S {
                return Err(CoreError::new(
                    Code::NotFound,
                    "This repair is older than 7 days and can no longer be undone",
                )
                .hint("Reconnect the agent from Diagnostics to repair it again."));
            }
            let (mut out, mut pending) = (UndoOutcome::default(), Vec::<PendingFile>::new());
            for entry in &snap.files {
                let path = Path::new(&entry.path);
                self.fs.confine(path).map_err(|_| {
                    CoreError::new(
                        Code::CapabilityDenied,
                        format!("undo path outside allowed planner folders: {}", entry.path),
                    )
                })?;
                // A link or directory the person put there is theirs: not read, not followed.
                let image = match self.fs.read(path) {
                    Ok(i) => i,
                    Err(e)
                        if e.code == Code::CapabilityDenied
                            && e.message.starts_with("unsafe integration file") =>
                    {
                        out.kept.push(entry.path.clone());
                        continue;
                    }
                    Err(e) => return Err(e),
                };
                let text = image.as_ref().map(|i| i.text.as_str());
                let intact = match &entry.after_hash {
                    None => text.is_none(),
                    Some(h) => text.is_some_and(|t| sha256_hex(t.as_bytes()) == *h),
                };
                if !intact {
                    out.kept.push(entry.path.clone());
                    continue;
                }
                let before_mode = image.as_ref().map(|i| i.mode & 0o700);
                match &entry.before_hash {
                    None => {
                        if let Some(t) = text {
                            pending.push(PendingFile {
                                path: entry.path.clone(),
                                before: Some(t.to_string()),
                                after: None,
                                mode: None,
                                before_mode,
                            });
                        }
                        out.removed.push(entry.path.clone());
                    }
                    Some(hash) => {
                        let expect = Expect {
                            revision: &snap.revision,
                            before_hash: Some(hash),
                            size: entry.size,
                        };
                        let Some((copy, mode)) =
                            snapshots::read_copy(&self.fs, key, &entry.path, &expect)?
                        else {
                            return Err(CoreError::new(
                                Code::NotFound,
                                format!("undo snapshot copy missing for {}", entry.path),
                            )
                            .hint("Reconnect the agent from Diagnostics to repair it again."));
                        };
                        pending.push(PendingFile {
                            path: entry.path.clone(),
                            before: text.map(str::to_string),
                            after: Some(copy),
                            mode: Some(mode),
                            before_mode,
                        });
                        out.restored.push(entry.path.clone());
                    }
                }
            }
            let mut record = prior;
            // Only files that no longer exist leave the record; files restored in place stay
            // recorded so a later reconcile sees them as needing a refresh.
            record.files.retain(|f| !out.removed.contains(&f.path));
            record.integration = None;
            record.undo_connect = None;
            record.undone_at = Some(now);
            manifest.set(key, &record);
            commit_install(&self.fs, &pending, &manifest.render())?;
            snapshots::clear(&self.fs, key);
            Ok(out)
        })
    }

    /// The recorded undo commands as they may run: the stored vector supplies arguments, never
    /// the program or the environment (`src/install/recorded-cleanup.ts`).
    fn vet_undos(
        &self,
        planner: &dyn Planner,
        prior: &PlannerRecord,
    ) -> Result<Vec<VettedUndo>, CoreError> {
        let denied = |m: &str| CoreError::new(Code::CapabilityDenied, m);
        let mut undos: Vec<&Vec<String>> = Vec::new();
        for c in prior.commands.iter().rev() {
            if !undos.contains(&&c.undo) {
                undos.push(&c.undo);
            }
        }
        if undos.len() > MAX_UNDO_COMMANDS
            || serde_json::to_string(&undos).map_or(0, |t| t.len()) > MAX_UNDO_BYTES
        {
            return Err(CoreError::new(
                Code::TooLarge,
                "recorded cleanup command budget exceeded",
            ));
        }
        if undos.is_empty() {
            return Ok(vec![]);
        }
        let mut env: BTreeMap<String, String> = BTreeMap::new();
        env.insert("PATH".into(), self.search_path.clone());
        env.insert("HOME".into(), self.home.clone());
        for name in ["TMPDIR", "LANG", "LC_ALL"] {
            if let Ok(v) = std::env::var(name) {
                env.insert(name.into(), v);
            }
        }
        if let Some(extra) = prior.config_env.as_ref().filter(|m| !m.is_empty()) {
            let variable = planner.config_variable();
            let ok = extra.len() == 1
                && extra.iter().all(|(k, v)| {
                    Some(k.as_str()) == variable && prior.folder.as_deref() == Some(v.as_str())
                });
            if !ok {
                return Err(denied(
                    "recorded cleanup environment conflicts with account",
                ));
            }
            env.extend(extra.clone());
        }
        let pending = "recorded command undo is pending; restore the selected agent CLI and retry uninstall --all. Install record retained";
        let names = planner.command_binaries();
        let mut out = Vec::new();
        for argv in undos {
            let sane = !argv.is_empty()
                && argv.len() <= 32
                && argv
                    .iter()
                    .all(|a| crate::fsx::js_len(a) <= 4096 && !a.contains('\0'));
            let selected = sane
                .then(|| {
                    names.iter().find_map(|n| {
                        let found = which(n, &self.search_path)?;
                        (argv[0] == *n || argv[0] == found).then_some(found)
                    })
                })
                .flatten();
            let Some(program) = selected else {
                return Err(denied(pending));
            };
            let mut vetted = vec![program];
            vetted.extend(argv[1..].iter().cloned());
            out.push(VettedUndo {
                argv: vetted,
                env: env.clone(),
            });
        }
        Ok(out)
    }

    fn check_before_images(&self, files: &[PendingFile]) -> Result<(), CoreError> {
        for f in files {
            let image = self.fs.read(Path::new(&f.path))?;
            let same_text = image.as_ref().map(|i| i.text.as_str()) == f.before.as_deref();
            let same_mode = match (&image, f.before_mode) {
                (Some(i), Some(m)) => i.mode & 0o700 == m,
                _ => true,
            };
            if !same_text || !same_mode {
                return Err(CoreError::new(
                    Code::Conflict,
                    "installation before-image or mode changed",
                ));
            }
        }
        Ok(())
    }

    /// Remove pacer's entries from an agent's files using the record of the connect. Refuses,
    /// keeping the record, when a file cannot be reverted.
    pub fn disconnect(
        &self,
        planner: &dyn Planner,
        key: &str,
    ) -> Result<Option<UninstallReport>, CoreError> {
        with_install_lock(&self.fs, self.lock_wait, || {
            recover_install(&self.fs)?;
            let mut manifest = read_manifest(&self.fs)?;
            let Some(prior) = prior_record(&manifest, key)? else {
                return Ok(None);
            };
            if planner.files_only() && !prior.commands.is_empty() {
                return Err(CoreError::new(
                    Code::PluginUnavailable,
                    "recorded command undo is pending; planner plugin unavailable. Restore the planner plugin or retry pacer uninstall --all --yes; the install record was retained",
                ));
            }
            let provided = planner.prepare_uninstall(&UninstallInput {
                fs: &self.fs,
                runner: &*self.runner,
                key,
                prior: &prior,
                home: &self.home,
                search_path: &self.search_path,
            });
            // A provider's plugin has run the recorded undos itself.
            let commands = if provided.is_some() {
                vec![]
            } else {
                self.vet_undos(planner, &prior)?
            };
            let (files, report) = match provided {
                Some(prepared) => prepared?,
                None => prepare_uninstall(&self.fs, &prior)?,
            };
            if report.incomplete {
                return Err(CoreError::new(
                    Code::Conflict,
                    "recorded files could not be restored; install record, files and backups retained. Resolve the occupied destination or missing backup and retry uninstall",
                ));
            }
            #[cfg(test)]
            AFTER_PREPARE.with(|hook| {
                if let Some(f) = hook.borrow().as_ref() {
                    f();
                }
            });
            // Files are checked before any command runs, so a conflict leaves nothing half done.
            self.check_before_images(&files)?;
            let mut report = report;
            for c in &commands {
                if !planner.undo_command(&c.argv, &c.env, &*self.runner, &mut report.notes) {
                    return Err(CoreError::new(
                        Code::PluginUnavailable,
                        "recorded command undo failed; install record retained. Restore the agent CLI and retry uninstall",
                    ));
                }
            }
            manifest.planners.shift_remove(key);
            commit_install(&self.fs, &files, &manifest.render())?;
            snapshots::clear(&self.fs, key);
            Ok(Some(report))
        })
    }
}

#[cfg(test)]
thread_local! {
    /// A test seam: runs after a disconnect prepared its files and before anything else happens.
    pub(crate) static AFTER_PREPARE: std::cell::RefCell<Option<Box<dyn Fn()>>> =
        const { std::cell::RefCell::new(None) };
}

/// Generic file undo of one record: created files are removed when untouched, edited files go
/// back to their backup when pacer's edit is intact, anything else has pacer's pieces taken out.
pub fn prepare_uninstall(
    fs: &Fs,
    prior: &PlannerRecord,
) -> Result<(Vec<PendingFile>, UninstallReport), CoreError> {
    let mut report = UninstallReport::default();
    let mut files: Vec<PendingFile> = Vec::new();
    for file in prior.files.iter().rev() {
        let step = (|| -> Result<(), CoreError> {
            let image = fs.read(Path::new(&file.path))?;
            if file.action == "moved" {
                let backup = match &file.backup {
                    Some(b) => fs.read(Path::new(b))?,
                    None => None,
                };
                match (backup, &image) {
                    (Some(b), None) => {
                        files.push(PendingFile {
                            path: file.path.clone(),
                            before: None,
                            after: Some(b.text.clone()),
                            mode: Some(b.mode & 0o700),
                            before_mode: None,
                        });
                        files.push(PendingFile {
                            path: file.backup.clone().unwrap_or_default(),
                            before: Some(b.text),
                            after: None,
                            mode: None,
                            before_mode: Some(b.mode & 0o700),
                        });
                        report.restored.push(file.path.clone());
                    }
                    _ => {
                        report.incomplete = true;
                        report.notes.push(format!(
                            "cannot restore {}; backup kept at {}",
                            file.path,
                            file.backup.clone().unwrap_or_default()
                        ));
                    }
                }
                return Ok(());
            }
            let text = image.as_ref().map(|i| i.text.as_str());
            let intact = text.is_some_and(|t| Some(sha256_hex(t.as_bytes())) == file.after_hash);
            let before_mode = image.as_ref().map(|i| i.mode & 0o700);
            let revert = |files: &mut Vec<PendingFile>,
                          report: &mut UninstallReport|
             -> Result<(), CoreError> {
                if let (Some(t), false) = (text, file.undo.is_empty()) {
                    let after = apply_undo(t.to_string(), &file.undo, &mut report.notes)?;
                    files.push(PendingFile {
                        path: file.path.clone(),
                        before: Some(t.to_string()),
                        after: Some(after),
                        mode: None,
                        before_mode,
                    });
                    report.reverted.push(file.path.clone());
                } else {
                    report.notes.push(format!("left {} unchanged", file.path));
                }
                Ok(())
            };
            if file.action == "created"
                && intact
                && (file.exact != Some(false) || file.undo.is_empty())
            {
                files.push(PendingFile {
                    path: file.path.clone(),
                    before: text.map(str::to_string),
                    after: None,
                    mode: None,
                    before_mode,
                });
                report.removed.push(file.path.clone());
            } else if file.action == "edited"
                && intact
                && file.exact == Some(true)
                && file.backup.is_some()
            {
                let backup_path = file.backup.clone().unwrap_or_default();
                match fs.read(Path::new(&backup_path))? {
                    Some(b) => {
                        files.push(PendingFile {
                            path: file.path.clone(),
                            before: text.map(str::to_string),
                            after: Some(b.text.clone()),
                            mode: Some(b.mode & 0o700),
                            before_mode,
                        });
                        files.push(PendingFile {
                            path: backup_path,
                            before: Some(b.text),
                            after: None,
                            mode: None,
                            before_mode: Some(b.mode & 0o700),
                        });
                        report.restored.push(file.path.clone());
                    }
                    None => {
                        report.incomplete = true;
                        revert(&mut files, &mut report)?;
                        report.notes.push(format!("backup kept at {backup_path}"));
                    }
                }
            } else {
                revert(&mut files, &mut report)?;
                if let Some(b) = &file.backup {
                    report.notes.push(format!("backup kept at {b}"));
                }
            }
            Ok(())
        })();
        if let Err(e) = step {
            report.incomplete = true;
            report.notes.push(format!(
                "cannot revert {}: {}{}",
                file.path,
                e.message,
                file.backup
                    .as_ref()
                    .map_or(String::new(), |b| format!("; backup kept at {b}"))
            ));
        }
    }
    Ok((files, report))
}
