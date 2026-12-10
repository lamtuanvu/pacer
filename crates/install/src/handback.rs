//! `--release-ownership` (ADR 0021): hand the installation back to this CLI.
//!
//! The command link is restored from the newest `pacer.pre-app-<stamp>` backup by one atomic
//! rename, the login service is registered from the restored command, and `owner.json` is
//! written last, only once both steps succeeded. A failed registration puts the app's link back.
use crate::{
    atomic,
    guard::Guard,
    owner::{self, Owner},
    render::{self, ServiceDef},
    roots::InstallRoots,
    service_manager::ServiceManager,
    work::WorkProbe,
};
use std::{
    collections::{BTreeMap, HashMap},
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// What the command printed and how it ended.
#[derive(Debug, PartialEq, Eq)]
pub struct Outcome {
    pub code: i32,
    pub out: String,
    pub err: String,
}

impl Outcome {
    pub fn fail(code: i32, err: impl Into<String>) -> Self {
        Self {
            code,
            out: String::new(),
            err: err.into(),
        }
    }
}

/// Registers the login service so it runs `executable`. The full install transaction is S4.1's;
/// this is the step the handback needs.
pub trait Reregister {
    /// Every check that can refuse, run before anything is changed: the registration is
    /// readable, its label passes the guard and the manager answers a state query.
    fn prepare(&self, _executable: &Path) -> Result<(), String> {
        Ok(())
    }
    fn reregister(&self, executable: &Path) -> Result<Vec<String>, String>;
}

/// The default: rewrite the pacer-owned registration (or create one) and reload the job through
/// the service manager, restoring the old file and job when it does not come up.
pub struct ServiceReregister<'a> {
    pub roots: &'a InstallRoots,
    pub guard: &'a Guard,
    pub manager: &'a dyn ServiceManager,
    pub path_env: &'a str,
    pub wait: Duration,
}

/// The label of the real service on this platform.
pub fn default_label() -> &'static str {
    if cfg!(target_os = "macos") {
        crate::guard::REAL_SERVICE_LABEL
    } else {
        "pacer-serve"
    }
}

/// Where the registration for `label` lives.
pub fn registration_file(roots: &InstallRoots, label: &str) -> PathBuf {
    if cfg!(target_os = "macos") {
        roots.plist(label)
    } else {
        roots.unit(&format!("{label}.service"))
    }
}

/// The registration this installation already has: the one with the real label, else the one
/// pacer-marked file in the platform's directory. A file at the real path without the pacer
/// marker is an error: it is not ours and is never overwritten or removed.
pub fn find_registration(roots: &InstallRoots) -> Result<Option<(PathBuf, ServiceDef)>, String> {
    let (dir, extension) = if cfg!(target_os = "macos") {
        (&roots.launch_agents, "plist")
    } else {
        (&roots.systemd_user, "service")
    };
    let parse = |path: PathBuf| -> Result<Option<(PathBuf, ServiceDef)>, String> {
        let Ok(text) = fs::read_to_string(&path) else {
            return Ok(None);
        };
        let def = if cfg!(target_os = "macos") {
            render::parse_plist(&text)
        } else {
            render::parse_unit(&text)
        };
        def.map(|def| Some((path.clone(), def))).map_err(|e| {
            format!(
                "{} is not a pacer registration ({e}); left unchanged",
                path.display()
            )
        })
    };
    let real = registration_file(roots, default_label());
    if real.exists() {
        return parse(real);
    }
    let mut found = Vec::new();
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == extension)
                && fs::read_to_string(&path).is_ok_and(|t| t.contains(render::MARKER))
                && let Some(pair) = parse(path)?
            {
                found.push(pair);
            }
        }
    }
    match found.len() {
        0 | 1 => Ok(found.pop()),
        _ => Err("several pacer registrations exist; cannot tell which one to use".into()),
    }
}

impl Reregister for ServiceReregister<'_> {
    fn prepare(&self, _executable: &Path) -> Result<(), String> {
        let label = match find_registration(self.roots)? {
            Some((_, def)) => def.label,
            None => default_label().to_owned(),
        };
        self.guard
            .check_label(&label, "register the service")
            .map_err(|e| e.to_string())?;
        self.manager.state(&label).map_err(|e| e.to_string())?;
        Ok(())
    }

    fn reregister(&self, executable: &Path) -> Result<Vec<String>, String> {
        let exe = executable.to_string_lossy().into_owned();
        let (file, label, mut def) = match find_registration(self.roots)? {
            Some((file, def)) => (file, def.label.clone(), def),
            None => {
                let label = default_label();
                let env = BTreeMap::from([
                    (
                        "HOME".into(),
                        self.roots.home.to_string_lossy().into_owned(),
                    ),
                    (
                        "PACER_HOME".into(),
                        self.roots.pacer_home.to_string_lossy().into_owned(),
                    ),
                    ("PATH".into(), self.path_env.to_owned()),
                ]);
                let log = self.roots.logs_dir().join("serve.log");
                let def = ServiceDef {
                    label: label.into(),
                    argv: vec![exe.clone(), "serve".into()],
                    env,
                    log: log.to_string_lossy().into_owned(),
                };
                (registration_file(self.roots, label), label.to_owned(), def)
            }
        };
        self.guard
            .check_label(&label, "register the service")
            .map_err(|e| e.to_string())?;
        if let Some(first) = def.argv.first_mut() {
            *first = exe.clone();
        }
        let text = if !cfg!(target_os = "macos") {
            render::render_unit(&def)
        } else {
            render::render_plist(&def)
        }
        .map_err(|e| e.to_string())?;
        let previous = fs::read_to_string(&file).ok();
        let was_loaded = self
            .manager
            .state(&label)
            .map_err(|e| e.to_string())?
            .loaded;
        atomic::ensure_dir(self.guard, &self.roots.logs_dir(), 0o700).map_err(|e| e.to_string())?;
        atomic::ensure_dir(self.guard, file.parent().unwrap_or(Path::new("/")), 0o755)
            .map_err(|e| e.to_string())?;
        atomic::write_atomic(self.guard, &file, text.as_bytes(), 0o644)
            .map_err(|e| e.to_string())?;
        let rollback = |why: String| -> String {
            let _ = self.manager.bootout(&label);
            let restored = match &previous {
                Some(old) => atomic::write_atomic(self.guard, &file, old.as_bytes(), 0o644),
                None => atomic::remove_file(self.guard, &file),
            };
            if let Err(error) = restored {
                return format!("{why}; restoring the old registration also failed: {error}");
            }
            if was_loaded
                && previous.is_some()
                && let Err(error) = self.manager.bootstrap(&label, &file)
            {
                return format!("{why}; restarting the old job also failed: {error}");
            }
            why
        };
        if was_loaded {
            let _ = self.manager.bootout(&label);
        }
        if let Err(error) = self.manager.bootstrap(&label, &file) {
            return Err(rollback(format!("registering the service failed: {error}")));
        }
        let deadline = Instant::now() + self.wait;
        loop {
            if self
                .manager
                .state(&label)
                .is_ok_and(|s| s.loaded && s.running)
            {
                break;
            }
            if Instant::now() >= deadline {
                return Err(rollback(format!(
                    "the service did not start; see {}",
                    def.log
                )));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(vec![format!("registered {} naming {exe}", file.display())])
    }
}

/// `pacer.pre-app` or `pacer.pre-app-<YYYYMMDDTHHMMSSZ>` in `bin_dir`, newest by the stamp in
/// the name (never by mtime). The bare name is the oldest.
pub fn newest_pre_app_backup(bin_dir: &Path) -> Option<PathBuf> {
    let mut best: Option<(String, PathBuf)> = None;
    for entry in fs::read_dir(bin_dir).ok()?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let key = if name == "pacer.pre-app" {
            String::new()
        } else {
            let Some(stamp) = name.strip_prefix("pacer.pre-app-") else {
                continue;
            };
            let b = stamp.as_bytes();
            let shaped = b.len() == 16
                && b[8] == b'T'
                && b[15] == b'Z'
                && b[..8].iter().chain(&b[9..15]).all(u8::is_ascii_digit);
            if !shaped {
                continue;
            }
            stamp.to_owned()
        };
        if fs::symlink_metadata(entry.path()).is_ok_and(|m| m.is_dir()) {
            continue;
        }
        if best.as_ref().is_none_or(|(k, _)| key > *k) {
            best = Some((key, entry.path()));
        }
    }
    best.map(|(_, path)| path)
}

/// True when `path` is a symlink into some `*.app/Contents/` bundle: the desktop's link.
pub fn is_desktop_link(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.file_type().is_symlink() {
        return false;
    }
    owner::is_inside_app_bundle(path)
        || fs::read_link(path).is_ok_and(|t| t.to_string_lossy().contains(".app/Contents/"))
}

enum Plan {
    Refuse(String),
    Go {
        executable: PathBuf,
        restore: Option<(PathBuf, PathBuf)>,
        note: String,
    },
}

fn plan(roots: &InstallRoots) -> Plan {
    let link = roots.cli.clone();
    let backup = newest_pre_app_backup(&roots.bin_dir);
    if let Some(backup) = backup {
        if is_desktop_link(&link) {
            let note = format!("restored the terminal command from {}", backup.display());
            return Plan::Go {
                executable: link.clone(),
                restore: Some((link, backup)),
                note,
            };
        }
        if fs::symlink_metadata(&link).is_err() {
            return Plan::Refuse(format!(
                "~/.local/bin/pacer is missing; restore it from {} or reinstall the CLI first",
                backup.display()
            ));
        }
        return Plan::Go {
            note: format!(
                "found a backup at {}, but ~/.local/bin/pacer is not the app's link; left it in place",
                backup.display()
            ),
            executable: link,
            restore: None,
        };
    }
    let outside = [link]
        .into_iter()
        .find(|p| p.exists() && !owner::is_inside_app_bundle(p));
    match outside {
        Some(executable) => Plan::Go {
            executable,
            restore: None,
            note: "no pacer.pre-app backup found; left the terminal command as is".into(),
        },
        None => Plan::Refuse("no pacer.pre-app backup exists, and the only pacer command found is inside the app bundle; there is nothing outside it to hand back to. Install a standalone CLI (install.sh, npm or Homebrew) first.".into()),
    }
}

pub struct Handback<'a> {
    pub roots: &'a InstallRoots,
    pub guard: &'a Guard,
    pub env: &'a HashMap<String, String>,
    pub work: &'a dyn WorkProbe,
    pub service: &'a dyn Reregister,
    pub desktop_identifier: &'a str,
    pub now: u64,
    pub force: bool,
}

fn plural(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

impl Handback<'_> {
    pub fn run(&self) -> Outcome {
        match self.release() {
            Ok(out) => Outcome {
                code: 0,
                out,
                err: String::new(),
            },
            Err((code, err)) => Outcome::fail(code, err),
        }
    }

    fn release(&self) -> Result<String, (i32, String)> {
        let failed = |e: String| (1, format!("pacer: --release-ownership failed: {e}"));
        let running = self.work.active_tasks().map_err(failed)?;
        if !running.is_empty() && !self.force {
            return Err((
                2,
                format!(
                    "pacer: {} and 0 sessions are running. Rerun with --force to release ownership anyway.",
                    plural(running.len(), "task")
                ),
            ));
        }
        let previous = owner::read_owner(self.roots);
        let (executable, restore, note) = match plan(self.roots) {
            Plan::Refuse(reason) => return Err((2, format!("pacer: {reason}"))),
            Plan::Go {
                executable,
                restore,
                note,
            } => (executable, restore, note),
        };
        self.service
            .prepare(&executable)
            .map_err(|e| failed(format!("{e}; nothing was changed")))?;
        let mut notes = vec![note];
        // The command is restored before registering, so the restarted service runs it. A
        // failed registration puts the app's link back; the owner record is written last.
        let app_link = match &restore {
            Some((link, _)) => Some(fs::read_link(link).map_err(|e| failed(e.to_string()))?),
            None => None,
        };
        if let Some((link, backup)) = &restore {
            self.guard
                .check_path(link, "replace the pacer command")
                .and_then(|()| {
                    self.guard
                        .check_path(backup, "restore the pacer command from")
                })
                .map_err(|e| failed(e.to_string()))?;
            fs::rename(backup, link).map_err(|e| failed(e.to_string()))?;
        }
        match self.service.reregister(&executable) {
            Ok(more) => {
                notes.push("re-registered the login service from this CLI".into());
                notes.extend(more);
            }
            Err(error) => {
                if let (Some((link, backup)), Some(target)) = (&restore, &app_link) {
                    let undone = fs::rename(link, backup)
                        .and_then(|()| atomic::symlink_atomic(self.guard, target, link));
                    if let Err(rollback) = undone {
                        return Err((
                            1,
                            format!(
                                "pacer: --release-ownership failed: {error}; restoring the app's command also failed ({rollback}): ~/.local/bin/pacer may need the backup {} renamed back",
                                backup.display()
                            ),
                        ));
                    }
                }
                return Err((
                    1,
                    format!(
                        "pacer: --release-ownership failed: {error}; the terminal command is unchanged, but the service may be unloaded until you reopen the pacer app"
                    ),
                ));
            }
        }
        owner::write_owner(
            self.guard,
            self.roots,
            Owner::Cli,
            &executable.to_string_lossy(),
            self.now,
        )
        .map_err(|e| failed(e.to_string()))?;
        notes.push(format!(
            "ownership released to this CLI ({})",
            executable.display()
        ));
        if previous.is_some_and(|p| p.owner == Owner::Desktop) {
            self.record_keep_mine(&executable, &mut notes);
        }
        Ok(notes.join("\n"))
    }

    /// Best effort: mirror the desktop's own "Keep mine" files so a running app stays attached
    /// instead of re-offering its own CLI. Never fails the handback.
    fn record_keep_mine(&self, executable: &Path, notes: &mut Vec<String>) {
        let dir = owner::desktop_config_dir(self.roots, self.env, self.desktop_identifier);
        let write = |name: &str, text: String| {
            atomic::ensure_dir(self.guard, &dir, 0o700).and_then(|()| {
                atomic::write_atomic(self.guard, &dir.join(name), text.as_bytes(), 0o600)
            })
        };
        let consent = format!(
            "{{\"at\":\"{}\",\"path\":false,\"keep\":true}}",
            iso8601(self.now)
        );
        if write("consent.json", consent).is_err() {
            return;
        }
        let Some(version) = probe_version(executable) else {
            return;
        };
        let choice = serde_json::json!({"path": executable.to_string_lossy(), "version": version});
        if write("cli-choice.json", choice.to_string()).is_ok() {
            notes.push("recorded Keep-mine so a running desktop app stays attached instead of re-offering its own CLI".into());
        }
    }
}

/// `<executable> --version`, trimmed; `None` on a failure or after 5 seconds.
fn probe_version(executable: &Path) -> Option<String> {
    let mut child = Command::new(executable)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) | Err(_) => return None,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    let mut text = String::new();
    io::Read::read_to_string(&mut child.stdout.take()?, &mut text).ok()?;
    let text = text.trim().to_owned();
    (!text.is_empty()).then_some(text)
}

/// `YYYY-MM-DDTHH:MM:SS.000Z` for unix seconds (proleptic Gregorian, UTC).
pub fn iso8601(secs: u64) -> String {
    let (days, rest) = ((secs / 86_400) as i64, secs % 86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.000Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

#[cfg(test)]
mod tests;
