//! Who updates this installation when it is not `pacer update`: the desktop owner (ADR 0021),
//! or the install method (npm, Homebrew, a desktop-bundled executable). `update.check` reports
//! it as `managedBy`; `update.apply` (S4.7) refuses with the same message.
use crate::check::update_channel_is_nightly;
use pacer_foundation::Ctx;
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
};

pub const MANAGED_BY_DESKTOP_MESSAGE: &str = "pacer is managed by the pacer app; update or change the service from the app (Settings), or run with --release-ownership to hand it back to this CLI";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manager {
    /// `desktop`, `homebrew` or `npm`.
    pub by: &'static str,
    pub message: String,
}

/// The executable that answers for this process: `PACER_BIN` when set, else the running binary.
fn exec_path(ctx: &Ctx) -> Option<PathBuf> {
    ctx.env
        .get("PACER_BIN")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::current_exe().ok())
}

fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// A valid `owner.json` record (schema 1, absolute executable, finite `at`), else `None`.
fn desktop_owner_executable(ctx: &Ctx) -> Option<PathBuf> {
    let text = fs::read_to_string(ctx.pacer_home.join("owner.json")).ok()?;
    let doc: Value = serde_json::from_str(&text).ok()?;
    let exe = doc["executable"]
        .as_str()
        .filter(|e| Path::new(e).is_absolute())?;
    (doc["schema"] == 1 && doc["owner"] == "desktop" && doc["at"].is_number())
        .then(|| PathBuf::from(exe))
}

fn bundled(path: &Path) -> bool {
    let text = path.to_string_lossy().to_lowercase();
    text.find(".app/contents/").is_some_and(|at| {
        let rest = &text[at + ".app/contents/".len()..];
        ["resources/", "macos/"]
            .iter()
            .any(|dir| rest.strip_prefix(dir).is_some_and(|tail| !tail.is_empty()))
    })
}

/// The install-method manager of `exec` (`installManager`): npm by env, Homebrew by Cellar or
/// prefix, or the desktop app's own bundled CLI.
pub fn install_manager(ctx: &Ctx, exec: &Path, nightly: bool) -> Option<Manager> {
    if ctx.env.get("PACER_INSTALL_METHOD").map(String::as_str) == Some("npm") {
        let tag = if nightly { "nightly" } else { "latest" };
        return Some(Manager {
            by: "npm",
            message: format!(
                "pacer was installed with npm; update with: npm install -g @lamtuanvu/pacer@{tag}"
            ),
        });
    }
    let real = fs::canonicalize(exec).ok();
    if let Some(real) = &real {
        let text = real.to_string_lossy();
        let under_prefix = ["HOMEBREW_PREFIX", "HOMEBREW_CELLAR"]
            .iter()
            .filter_map(|k| ctx.env.get(*k).filter(|v| !v.is_empty()))
            .any(|p| {
                let p = canonical(Path::new(p));
                let p = p.to_string_lossy();
                text.starts_with(&format!("{}/", p.trim_end_matches('/')))
            });
        if text.contains("/Cellar/pacer/") || under_prefix {
            return Some(Manager {
                by: "homebrew",
                message: "pacer was installed with Homebrew; update with: brew upgrade pacer"
                    .into(),
            });
        }
    }
    if bundled(exec) || real.as_deref().is_some_and(bundled) {
        return Some(Manager {
            by: "desktop",
            message: "this executable belongs to the desktop app; use Settings \u{2192} Updates in the desktop to update the complete app".into(),
        });
    }
    None
}

/// `updateManager`: a recorded desktop owner (unless this process is that owner's own
/// executable), else the install method of `PACER_BIN` or of the running executable, whichever
/// is managed.
pub fn update_manager(ctx: &Ctx) -> Option<Manager> {
    let running = std::env::current_exe().ok();
    if let Some(recorded) = desktop_owner_executable(ctx) {
        let recorded = canonical(&recorded);
        let is_owner = exec_path(ctx)
            .as_deref()
            .is_some_and(|e| canonical(e) == recorded)
            || running
                .as_deref()
                .is_some_and(|e| canonical(e).parent() == recorded.parent());
        if !is_owner {
            return Some(Manager {
                by: "desktop",
                message: MANAGED_BY_DESKTOP_MESSAGE.into(),
            });
        }
    }
    let nightly = update_channel_is_nightly(ctx);
    let bin = ctx
        .env
        .get("PACER_BIN")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from);
    [bin, running]
        .into_iter()
        .flatten()
        .find_map(|exec| install_manager(ctx, &exec, nightly))
}
