//! Account folder resolution, ported from `src/orca/accounts.ts` (`orcaAccountHome`) and
//! `src/exec/account-folder.ts` (`defaultAccountFolder`, `recordedDefaultFolder`).

use pacer_foundation::Ctx;
use serde_json::Value;
use std::path::{Component, Path, PathBuf};

/// The Orca-managed user data directory (`orcaUserDataDir`); the darwin
/// default is the Electron userData layout.
fn orca_user_data_dir(ctx: &Ctx) -> PathBuf {
    if let Some(dir) = ctx.env.get("PACER_ORCA_USER_DATA") {
        return PathBuf::from(dir);
    }
    #[cfg(target_os = "macos")]
    {
        ctx.home
            .join("Library")
            .join("Application Support")
            .join("orca")
    }
    #[cfg(not(target_os = "macos"))]
    {
        ctx.env
            .get("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| ctx.home.join("AppData").join("Roaming"))
            .join("orca")
    }
}

/// `safeId` (orca/accounts.ts:27): account ids cannot escape the layout.
fn safe_id(id: &str) -> bool {
    let mut chars = id.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphanumeric() => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// `orcaAccountHome`: an existing Orca-managed home for an account, or `None`
/// when the account has no usable folder there.
pub fn orca_account_home(ctx: &Ctx, kind: &str, id: &str) -> Option<PathBuf> {
    if !safe_id(id) {
        return None;
    }
    let root = ctx
        .env
        .get("ORCA_USER_DATA_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|| orca_user_data_dir(ctx));
    let sub = if kind == "claude" {
        "claude-profiles"
    } else {
        "codex-accounts"
    };
    let path = root.join(sub).join(id).join("home");
    if path.is_dir() { Some(path) } else { None }
}

/// The folder the login profile recorded for `kind` (`read` in account-folder.ts): an absolute path.
fn recorded(ctx: &Ctx, kind: &str) -> Option<String> {
    let bytes = std::fs::read(
        ctx.pacer_home
            .join("state")
            .join("default-account-folders.json"),
    )
    .ok()?;
    let data: Value = serde_json::from_slice(&bytes).ok()?;
    data.get(kind)
        .and_then(Value::as_str)
        .filter(|v| v.starts_with('/'))
        .map(str::to_owned)
}

/// `recordedDefaultFolder`: the folder the login profile names for the default account, or `None`
/// when the agent's own default applies.
pub fn recorded_default_folder(ctx: &Ctx, kind: &str) -> Option<PathBuf> {
    recorded(ctx, kind).map(PathBuf::from)
}

/// `defaultAccountFolder` (account-folder.ts:38-40): the folder the login
/// profile set for `kind`, else the home default.
pub fn default_account_folder(ctx: &Ctx, kind: &str) -> PathBuf {
    recorded_default_folder(ctx, kind).unwrap_or_else(|| {
        ctx.home
            .join(if kind == "codex" { ".codex" } else { ".claude" })
    })
}

/// `path.resolve` for one path: absolute against the current directory, with `.` and `..` folded
/// lexically and no trailing separator.
pub fn resolve(path: impl AsRef<Path>) -> PathBuf {
    let path = path.as_ref();
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    };
    let mut out = PathBuf::new();
    for c in abs.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            _ => out.push(c),
        }
    }
    out
}

/// `resolve(path.replace(/^~(?=\/|$)/, home))`.
pub fn expand(ctx: &Ctx, path: &str) -> PathBuf {
    if path == "~" {
        return resolve(&ctx.home);
    }
    match path.strip_prefix("~/") {
        Some(rest) => resolve(format!("{}/{rest}", ctx.home.to_string_lossy())),
        None => resolve(path),
    }
}
