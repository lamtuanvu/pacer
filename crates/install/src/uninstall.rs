//! `pacer uninstall --all [--yes] [--binary] [--force] [--json]`: remove only what pacer
//! recorded. The agent integrations in `install-manifest.json`, the login service registration,
//! the PATH block in shell profiles, the desktop app's command link and `$PACER_HOME`. The
//! binary is deleted only with `--binary`. Every removal goes through the [`Guard`].
use crate::{
    atomic,
    guard::Guard,
    handback::{Outcome, find_registration},
    owner,
    roots::InstallRoots,
    service_manager::ServiceManager,
    work::{BlockingTask, WorkProbe},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

pub const USAGE: &str = "uninstall --all [--yes] [--binary] [--force] [--json]";
const PATH_BLOCK_OPEN: &str = "# >>> pacer >>>";
const PATH_BLOCK_CLOSE: &str = "# <<< pacer <<<";
const LEGACY_PLUGIN_RECORD: &str = "orca-plugin";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Args {
    pub yes: bool,
    pub binary: bool,
    pub force: bool,
    pub json: bool,
}

pub fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut out = Args::default();
    let mut all = false;
    for arg in args {
        match arg.as_str() {
            "--all" => all = true,
            "--yes" => out.yes = true,
            "--binary" => out.binary = true,
            "--force" => out.force = true,
            "--json" => out.json = true,
            _ => return Err(format!("usage: pacer {USAGE}")),
        }
    }
    if all {
        Ok(out)
    } else {
        Err(format!("usage: pacer {USAGE}"))
    }
}

/// Undo one recorded agent integration. S4.3's connect engine owns the full set of editors; the
/// default here restores or removes whole files it can prove are unchanged since the connect.
pub trait AgentCleanup {
    fn cleanup(&self, key: &str, record: &Value) -> Result<Vec<String>, String>;
}

pub struct RecordedFiles<'a> {
    pub roots: &'a InstallRoots,
    pub guard: &'a Guard,
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

enum FileAction {
    Remove(PathBuf),
    Restore { backup: PathBuf, path: PathBuf },
    Nothing(String),
}

impl RecordedFiles<'_> {
    fn plan_file(&self, file: &Value) -> Result<FileAction, String> {
        let path = PathBuf::from(file["path"].as_str().ok_or("a recorded file has no path")?);
        if !path.is_absolute() {
            return Err(format!("recorded path {} is not absolute", path.display()));
        }
        self.guard
            .check_path(&path, "restore a recorded file")
            .map_err(|e| e.to_string())?;
        let current = fs::read(&path).ok();
        let after = file["afterHash"].as_str();
        let unchanged = match (&current, after) {
            (Some(bytes), Some(hash)) => sha256_hex(bytes) == hash,
            _ => false,
        };
        let backup = file["backup"].as_str().map(PathBuf::from);
        match file["action"].as_str() {
            Some("created") => match current {
                None => Ok(FileAction::Nothing(format!(
                    "{} is already gone",
                    path.display()
                ))),
                Some(_) if unchanged || after.is_none() => Ok(FileAction::Remove(path)),
                Some(_) => Err(format!(
                    "{} changed since pacer created it; left in place",
                    path.display()
                )),
            },
            Some("moved") | Some("edited") => {
                let Some(backup) = backup.filter(|b| b.is_file()) else {
                    return Err(format!(
                        "the backup of {} is missing; restoring it needs the agent-connect engine",
                        path.display()
                    ));
                };
                let whole = file["action"] == "moved" || file["exact"] == true;
                if current.is_some() && !unchanged {
                    return Err(format!(
                        "{} changed since pacer edited it; left in place",
                        path.display()
                    ));
                }
                if file["action"] == "edited" && !whole {
                    return Err(format!(
                        "{} was edited in place; undoing it needs the agent-connect engine",
                        path.display()
                    ));
                }
                self.guard
                    .check_path(&backup, "restore a recorded file from")
                    .map_err(|e| e.to_string())?;
                Ok(FileAction::Restore { backup, path })
            }
            _ => Err(format!("{} has an unknown recorded action", path.display())),
        }
    }
}

impl AgentCleanup for RecordedFiles<'_> {
    fn cleanup(&self, key: &str, record: &Value) -> Result<Vec<String>, String> {
        if record["commands"].as_array().is_some_and(|c| !c.is_empty()) {
            return Err("recorded command undo is pending; it needs the agent-connect engine and the agent CLI. The install record is retained".into());
        }
        let files = record["files"].as_array().cloned().unwrap_or_default();
        // Decide every file before changing one: a conflict leaves everything as it was.
        let mut actions = Vec::new();
        let mut conflicts = Vec::new();
        for file in &files {
            match self.plan_file(file) {
                Ok(action) => actions.push(action),
                Err(why) => conflicts.push(why),
            }
        }
        if !conflicts.is_empty() {
            return Err(conflicts.join("\n"));
        }
        let mut details = Vec::new();
        for action in actions {
            match action {
                FileAction::Nothing(text) => details.push(text),
                FileAction::Remove(path) => {
                    atomic::remove_file(self.guard, &path).map_err(|e| e.to_string())?;
                    details.push(format!("removed {}", path.display()));
                }
                FileAction::Restore { backup, path } => {
                    self.guard
                        .check_path(&path, "restore a recorded file")
                        .map_err(|e| e.to_string())?;
                    fs::rename(&backup, &path).map_err(|e| e.to_string())?;
                    details.push(format!("restored {}", path.display()));
                }
            }
        }
        // Commit: the record goes, so a rerun does not undo it twice.
        let manifest_path = self.roots.pacer_home.join("install-manifest.json");
        if let Ok(text) = fs::read_to_string(&manifest_path)
            && let Ok(mut manifest) = serde_json::from_str::<Value>(&text)
            && let Some(planners) = manifest["planners"].as_object_mut()
        {
            planners.remove(key);
            let mut out = serde_json::to_string_pretty(&manifest).map_err(|e| e.to_string())?;
            out.push('\n');
            atomic::write_atomic(self.guard, &manifest_path, out.as_bytes(), 0o600)
                .map_err(|e| e.to_string())?;
        }
        Ok(details)
    }
}

#[derive(Clone, Debug)]
struct Step {
    kind: &'static str,
    target: String,
    paths: Vec<String>,
    action: String,
}

struct StepResult {
    kind: &'static str,
    target: String,
    ok: bool,
    details: Vec<String>,
}

pub struct Uninstall<'a> {
    pub roots: &'a InstallRoots,
    pub guard: &'a Guard,
    pub env: &'a HashMap<String, String>,
    pub current_exe: &'a Path,
    pub work: &'a dyn WorkProbe,
    pub agent: &'a dyn AgentCleanup,
    pub manager: &'a dyn ServiceManager,
    pub args: Args,
    pub tty: bool,
    pub confirm: &'a dyn Fn(&str) -> bool,
    pub print: &'a dyn Fn(&str),
}

fn canonical(path: &Path) -> PathBuf {
    // Resolve the existing ancestors too, so a missing leaf under a symlink is checked.
    let mut missing = Vec::new();
    let mut cursor = path;
    loop {
        if let Ok(real) = fs::canonicalize(cursor) {
            return missing.iter().rev().fold(real, |acc, name| acc.join(name));
        }
        match (cursor.parent(), cursor.file_name()) {
            (Some(parent), Some(name)) => {
                missing.push(name.to_owned());
                cursor = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

/// The PATH block removed from a profile, or `None` when there is none or it cannot be edited.
fn path_block_edit(path: &Path) -> Option<(String, u32)> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.permissions().mode() & 0o222 == 0 {
        return None;
    }
    let text = fs::read_to_string(path).ok()?;
    let mut out = String::new();
    let mut removed = false;
    let mut skipping = false;
    for line in text.split_inclusive('\n') {
        let bare = line.trim_end_matches(['\n', '\r']);
        if skipping {
            if bare == PATH_BLOCK_CLOSE {
                skipping = false;
            }
            continue;
        }
        if bare == PATH_BLOCK_OPEN {
            skipping = true;
            removed = true;
            continue;
        }
        out.push_str(line);
    }
    // An unterminated block is not ours to cut.
    (removed && !skipping).then_some((out, meta.permissions().mode() & 0o7777))
}

fn app_link(roots: &InstallRoots) -> Option<PathBuf> {
    let meta = fs::symlink_metadata(&roots.cli).ok()?;
    if !meta.file_type().is_symlink() {
        return None;
    }
    let target = fs::read_link(&roots.cli)
        .ok()?
        .to_string_lossy()
        .into_owned();
    let tail = |dir: &str| target.ends_with(&format!(".app/Contents/{dir}/pacer"));
    (tail("MacOS") || tail("Resources")).then(|| roots.cli.clone())
}

impl Uninstall<'_> {
    fn safe_home(&self) -> Result<PathBuf, String> {
        let home = canonical(&self.roots.pacer_home);
        let account = canonical(&self.roots.home);
        if home == Path::new("/") || home == account || account.starts_with(&home) {
            return Err(format!(
                "refusing to remove unsafe PACER_HOME {} (resolves to {})",
                self.roots.pacer_home.display(),
                home.display()
            ));
        }
        Ok(home)
    }

    fn binary_path(&self) -> (PathBuf, bool) {
        let path = self
            .env
            .get("PACER_BIN")
            .filter(|v| Path::new(v).is_absolute())
            .map_or_else(|| self.current_exe.to_path_buf(), PathBuf::from);
        let deletable = !owner::is_inside_app_bundle(&path);
        (path, deletable)
    }

    pub fn run(&self) -> Outcome {
        let mut plan: Vec<Step> = Vec::new();
        let mut results: Vec<StepResult> = Vec::new();
        let mut blocked: Vec<BlockingTask> = Vec::new();
        let mut warning: Option<String> = None;
        let mut printed = false;
        let finish = |code: i32,
                      err: String,
                      plan: &[Step],
                      results: &[StepResult],
                      blocked: &[BlockingTask],
                      warning: &Option<String>,
                      printed: bool| {
            let out = if self.args.json {
                let mut value = json!({
                    "plan": plan.iter().map(|s| json!({"kind": s.kind, "target": s.target, "paths": s.paths, "action": s.action})).collect::<Vec<_>>(),
                    "results": results.iter().map(|r| json!({"kind": r.kind, "target": r.target, "status": if r.ok {"ok"} else {"failed"}, "details": r.details})).collect::<Vec<_>>(),
                });
                if !blocked.is_empty() {
                    value["blocked_by_tasks"] = blocked
                        .iter()
                        .map(|t| json!({"id": t.id, "state": t.state, "goal": t.goal}))
                        .collect();
                }
                if let Some(w) = warning {
                    value["warning"] = json!(w);
                }
                serde_json::to_string_pretty(&value).unwrap_or_default()
            } else {
                let mut lines = Vec::new();
                if !printed {
                    lines.push(render_plan(plan, warning));
                }
                for r in results {
                    let mut line = format!(
                        "{}: {} {}",
                        if r.ok { "ok" } else { "failed" },
                        r.kind,
                        r.target
                    );
                    if !r.details.is_empty() {
                        line.push_str(&format!("\n  {}", r.details.join("\n  ")));
                    }
                    lines.push(line);
                }
                lines.retain(|l| !l.is_empty());
                lines.join("\n")
            };
            Outcome { code, out, err }
        };
        macro_rules! done {
            ($code:expr, $err:expr) => {
                return finish($code, $err, &plan, &results, &blocked, &warning, printed)
            };
        }
        if self.env.get("PACER_ROLE").is_some_and(|r| r == "executor") {
            return Outcome::fail(
                2,
                "pacer uninstall: upgrades are not allowed from a delegated task",
            );
        }
        if let Some(refusal) =
            owner::owner_refusal(self.roots, "uninstall", self.env, self.current_exe)
        {
            return Outcome::fail(2, refusal);
        }
        let home = match self.safe_home() {
            Ok(home) => home,
            Err(e) => done!(1, format!("pacer: {e}")),
        };
        let manifest = match fs::read_to_string(self.roots.pacer_home.join("install-manifest.json"))
        {
            Ok(text) => match serde_json::from_str::<Value>(&text) {
                Ok(value) => value,
                Err(e) => done!(1, format!("pacer: cannot read install-manifest.json: {e}")),
            },
            Err(_) => json!({"version": 1, "planners": {}}),
        };
        let planners = manifest["planners"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        for (key, record) in &planners {
            if key == "service" || key == LEGACY_PLUGIN_RECORD {
                continue;
            }
            let mut paths: Vec<String> = Vec::new();
            for path in record["folder"].as_str().into_iter().chain(
                record["files"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|f| f["path"].as_str()),
            ) {
                if !paths.iter().any(|p| p == path) {
                    paths.push(path.to_owned());
                }
            }
            plan.push(Step {
                kind: "agent",
                target: key.clone(),
                paths,
                action: "undo recorded integration (restore backups)".into(),
            });
        }
        let registration = match find_registration(self.roots) {
            Ok(found) => found,
            Err(why) => {
                // Not ours: plan the step so the refusal is reported, and keep the file.
                plan.push(Step {
                    kind: "service",
                    target: why.clone(),
                    paths: Vec::new(),
                    action: "uninstall login service".into(),
                });
                None
            }
        };
        if let Some((file, _)) = &registration {
            plan.push(Step {
                kind: "service",
                target: file.to_string_lossy().into_owned(),
                paths: vec![file.to_string_lossy().into_owned()],
                action: "uninstall login service".into(),
            });
        } else if planners.contains_key("service") && !plan.iter().any(|s| s.kind == "service") {
            plan.push(Step {
                kind: "service",
                target: "(recorded service, no registration file)".into(),
                paths: Vec::new(),
                action: "uninstall login service".into(),
            });
        }
        if planners.contains_key(LEGACY_PLUGIN_RECORD) {
            plan.push(Step {
                kind: "plugin",
                target: LEGACY_PLUGIN_RECORD.into(),
                paths: Vec::new(),
                action:
                    "drop the Orca plugin record; remove pacer in Orca Settings if it is listed"
                        .into(),
            });
        }
        for rc in [".zshrc", ".bashrc"] {
            let path = self.roots.home.join(rc);
            if path_block_edit(&path).is_some() {
                plan.push(Step {
                    kind: "path-block",
                    target: path.to_string_lossy().into_owned(),
                    paths: vec![path.to_string_lossy().into_owned()],
                    action: format!("Remove the pacer PATH line from ~/{rc}"),
                });
            }
        }
        if let Some(link) = app_link(self.roots) {
            plan.push(Step {
                kind: "app-link",
                target: link.to_string_lossy().into_owned(),
                paths: vec![link.to_string_lossy().into_owned()],
                action: "Remove the ~/.local/bin/pacer link to the pacer app".into(),
            });
        }
        plan.push(Step {
            kind: "home",
            target: self.roots.pacer_home.to_string_lossy().into_owned(),
            paths: Vec::new(),
            action: "remove PACER_HOME and all its contents".into(),
        });
        let (binary, deletable) = self.binary_path();
        plan.push(Step {
            kind: "binary",
            target: binary.to_string_lossy().into_owned(),
            paths: Vec::new(),
            action: if self.args.binary {
                "delete binary".into()
            } else {
                "left in place (use --binary to delete)".into()
            },
        });
        let active = match self.work.active_tasks() {
            Ok(tasks) => tasks,
            Err(e) => done!(1, format!("pacer: {e}")),
        };
        if !active.is_empty() {
            let listing = active
                .iter()
                .map(|t| format!("  {} ({}): {}", t.id, t.state, t.goal))
                .collect::<Vec<_>>()
                .join("\n");
            if !self.args.force {
                blocked = active;
                done!(
                    2,
                    format!(
                        "pacer: refusing to uninstall while delegated tasks are running or queued:\n{listing}\nStop them first (pacer stop <id>), wait for them, or rerun with --force."
                    )
                );
            }
            warning = Some(format!(
                "forcing uninstall with running or queued delegated tasks:\n{listing}"
            ));
        }
        if self.tty && !self.args.json {
            (self.print)(&render_plan(&plan, &warning));
            printed = true;
        }
        if self.args.binary && !deletable {
            done!(
                1,
                "pacer: refusing to delete the app bundle's own CLI; remove the app instead".into()
            );
        }
        let binary_inside_home = {
            let b = canonical(&binary);
            b == home || b.starts_with(&home)
        };
        if !self.args.binary && binary_inside_home {
            done!(
                1,
                "pacer: binary is inside PACER_HOME; rerun with --binary to approve its removal"
                    .into()
            );
        }
        if !self.args.yes {
            if !self.tty {
                done!(
                    2,
                    "pacer: non-TTY uninstall requires confirmation; rerun with --yes".into()
                );
            }
            if self.args.json {
                (self.print)(&render_plan(&plan, &warning));
            }
            if !(self.confirm)("Remove all of this? [y/N] ") {
                done!(0, "pacer: uninstall cancelled".into());
            }
        }
        let pending_cleanup = |results: &[StepResult]| {
            results
                .iter()
                .any(|r| matches!(r.kind, "agent" | "plugin" | "service") && !r.ok)
        };
        for step in plan.clone() {
            if step.kind == "binary" && !self.args.binary {
                continue;
            }
            let outcome: Result<Vec<String>, String> = match step.kind {
                "agent" => planners
                    .get(&step.target)
                    .ok_or_else(|| "integration is no longer recorded in the install manifest".to_owned())
                    .and_then(|record| self.agent.cleanup(&step.target, record)),
                "service" => self.remove_service(registration.as_ref().map(|(f, d)| (f.as_path(), d.label.as_str()))),
                "plugin" => Ok(vec!["the Orca panel is retired in this version; remove pacer in Orca Settings if it is listed".into()]),
                "path-block" => self.remove_path_block(Path::new(&step.target)),
                "app-link" => match app_link(self.roots) {
                    Some(link) if link.to_string_lossy() == step.target => {
                        atomic::remove_file(self.guard, &link)
                            .map(|()| Vec::new())
                            .map_err(|e| e.to_string())
                    }
                    _ => Ok(Vec::new()),
                },
                "home" => {
                    if pending_cleanup(&results) {
                        Err("kept: recorded agent, plugin or service cleanup failed; recovery state and backups are retained here. Resolve the reported failure and rerun".into())
                    } else {
                        self.safe_home().and_then(|home| {
                            self.guard
                                .check_tree(&home, "remove the pacer data home")
                                .map_err(|e| e.to_string())?;
                            fs::remove_dir_all(&self.roots.pacer_home)
                                .map(|()| Vec::new())
                                .map_err(|e| e.to_string())
                        })
                    }
                }
                _ => {
                    if pending_cleanup(&results) {
                        Err("kept: recorded cleanup is pending; retain the pacer binary to resolve the failure and retry".into())
                    } else if !binary.exists()
                        && results.iter().any(|r| r.kind == "app-link" && r.target == step.target && r.ok)
                    {
                        Ok(vec!["removed with the app link".into()])
                    } else if binary_inside_home
                        && !binary.exists()
                        && results.iter().any(|r| r.kind == "home" && r.ok)
                    {
                        Ok(vec!["removed with PACER_HOME (--binary)".into()])
                    } else {
                        atomic::remove_file(self.guard, &binary)
                            .map(|()| Vec::new())
                            .map_err(|e| e.to_string())
                    }
                }
            };
            let (ok, details) = match outcome {
                Ok(details) => (true, details),
                Err(why) => (false, vec![why]),
            };
            results.push(StepResult {
                kind: step.kind,
                target: step.target,
                ok,
                details,
            });
        }
        let code = i32::from(results.iter().any(|r| !r.ok));
        finish(
            code,
            String::new(),
            &plan,
            &results,
            &blocked,
            &warning,
            printed,
        )
    }

    fn remove_service(&self, found: Option<(&Path, &str)>) -> Result<Vec<String>, String> {
        let Some((file, label)) = found else {
            // No registration, or one that is not pacer's: nothing to remove, or refuse.
            return match find_registration(self.roots) {
                Err(why) => Err(why),
                Ok(_) => Ok(vec!["no registration file".into()]),
            };
        };
        self.guard
            .check_label(label, "remove the service")
            .map_err(|e| e.to_string())?;
        if self.manager.state(label).map_err(|e| e.to_string())?.loaded {
            self.manager.bootout(label).map_err(|e| e.to_string())?;
        }
        atomic::remove_file(self.guard, file).map_err(|e| e.to_string())?;
        Ok(vec![format!("removed {}", file.display())])
    }

    fn remove_path_block(&self, path: &Path) -> Result<Vec<String>, String> {
        // Recheck after confirmation; never follow a profile replaced by a symlink.
        let Some((text, mode)) = path_block_edit(path) else {
            return Ok(Vec::new());
        };
        atomic::write_atomic(self.guard, path, text.as_bytes(), mode).map_err(|e| e.to_string())?;
        Ok(Vec::new())
    }
}

fn render_plan(plan: &[Step], warning: &Option<String>) -> String {
    let mut lines = vec!["Uninstall plan:".to_owned()];
    for step in plan {
        let mut line = format!("  {} {}: {}", step.kind, step.target, step.action);
        if !step.paths.is_empty() {
            line.push_str(&format!("\n    {}", step.paths.join("\n    ")));
        }
        lines.push(line);
    }
    if let Some(w) = warning {
        lines.push(format!("warning: {w}"));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests;
