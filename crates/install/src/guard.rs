//! The real-install guard: a port of `scripts/lib/real-install-guard.ts`.
//!
//! The maintainer's own pacer lives at fixed paths (AGENTS.md, ADR 0021). Development, tests and
//! live validation must never write, copy, link, register or launch anything there. Every
//! mutating call in this crate takes a [`Guard`], so the refusal cannot be forgotten.
//!
//! The protected set is derived from the account's home directory (the passwd entry), never
//! from `$HOME`: a test that points `HOME` at a temp directory gets its own roots, and a path
//! that reaches the real account's install from there (directly, through a symlink, through
//! `..`, or in a different case on macOS) is refused. Paths are also compared by the identity
//! (device and inode) of their deepest existing ancestor, which covers the macOS data-volume
//! firmlink, Unicode-normalization differences and hard links.
//!
//! The guard fails closed: a sandbox that denies reading the account's home makes it refuse
//! every call.
//!
//! Recorded limits: the check and the later write resolve the path separately (a parent swapped
//! for a symlink in between is not caught; the threat model is accidental damage). Under `sudo`
//! or as root the passwd home is `/var/root`, so the invoking user's install is not protected
//! (only `/Applications/pacer.app` is); S4.1 must not run development code as root.
use std::{
    collections::{HashMap, VecDeque},
    ffi::OsString,
    fmt, fs, io,
    path::{Component, Path, PathBuf},
};

/// The real service's launchd label. A fixture or test label must never equal it.
pub const REAL_SERVICE_LABEL: &str = "com.pacer.serve";
/// The real service's systemd user unit.
pub const REAL_SYSTEMD_UNIT: &str = "pacer-serve.service";
/// Set to `1` only when the maintainer asks for a change to their install.
pub const ALLOW_ENV: &str = "PACER_ALLOW_REAL_INSTALL";

const MAX_SYMLINKS: usize = 40;
const RULE: &str = "never touch the user's real pacer install (AGENTS.md, ADR 0021)";
const FIX: &str = "use a temporary PACER_HOME and HOME, the fixture bundle \
dev.pacer.desktop.fixture in a temp app dir, and a unique service label; set \
PACER_ALLOW_REAL_INSTALL=1 only if you really mean to modify the user's install";

/// The paths of one account's real install.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RealInstall {
    pub app: PathBuf,
    pub cli: PathBuf,
    pub core: PathBuf,
    pub pacer_home: PathBuf,
    pub service_plist: PathBuf,
    pub systemd_unit: PathBuf,
}

impl RealInstall {
    /// The install of an account whose home directory is `home`.
    pub fn at(home: &Path) -> Self {
        Self {
            app: PathBuf::from("/Applications/pacer.app"),
            cli: home.join(".local/bin/pacer"),
            core: home.join(".local/bin/pacer-core"),
            pacer_home: home.join(".pacer"),
            service_plist: home.join("Library/LaunchAgents/com.pacer.serve.plist"),
            systemd_unit: home.join(".config/systemd/user").join(REAL_SYSTEMD_UNIT),
        }
    }

    /// The install of the account this process runs as, from the passwd entry.
    pub fn of_account() -> Result<Self, GuardError> {
        Ok(Self::at(&account_home()?))
    }

    fn paths(&self) -> [&Path; 6] {
        [
            &self.app,
            &self.cli,
            &self.core,
            &self.pacer_home,
            &self.service_plist,
            &self.systemd_unit,
        ]
    }
}

/// The home directory in the passwd entry of the account this process runs as. `$HOME` can be
/// pointed anywhere by a test, so it is not consulted.
pub fn account_home() -> Result<PathBuf, GuardError> {
    let user = nix::unistd::User::from_uid(nix::unistd::Uid::current())
        .map_err(|error| GuardError::setup(format!("cannot look up the account: {error}")))?
        .ok_or_else(|| GuardError::setup("the account has no passwd entry".into()))?;
    Ok(user.dir)
}

/// A refused call. Display names the rule, the path, the protected path it hit and the fix.
#[derive(Debug, PartialEq, Eq)]
pub struct GuardError {
    message: String,
}

impl GuardError {
    fn setup(message: String) -> Self {
        Self {
            message: format!("refusing to continue ({RULE}): {message}"),
        }
    }

    fn hit(purpose: &str, subject: &str, protected: &str) -> Self {
        Self {
            message: format!(
                "refusing to {purpose}: {subject} is the real pacer install path {protected}; \
                 rule: {RULE}; fix: {FIX}"
            ),
        }
    }
}

impl fmt::Display for GuardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for GuardError {}

impl From<GuardError> for io::Error {
    fn from(error: GuardError) -> Self {
        io::Error::new(io::ErrorKind::PermissionDenied, error)
    }
}

/// Refuses calls that would land on the real install unless explicitly allowed.
#[derive(Clone, Debug)]
pub struct Guard {
    real: Option<RealInstall>,
    allow: bool,
}

impl Guard {
    /// A guard for `real`. `allow` is the `PACER_ALLOW_REAL_INSTALL=1` switch.
    pub fn new(real: RealInstall, allow: bool) -> Self {
        Self {
            real: Some(real),
            allow,
        }
    }

    /// The guard for this process: the account's real install, and the allow switch from `env`.
    /// Fails closed when the account's home cannot be determined.
    pub fn from_env(env: &HashMap<String, String>) -> Result<Self, GuardError> {
        Ok(Self::new(
            RealInstall::of_account()?,
            env.get(ALLOW_ENV).is_some_and(|v| v == "1"),
        ))
    }

    /// No protection at all. Only the user-facing verbs (`pacer service install`, `pacer update`,
    /// the desktop's consented takeover) act on the real install by design; development and
    /// test code never calls this. This guard does not refuse a development binary (under
    /// `target/` or a git worktree) acting as the owner: that check belongs to S4.1, which must
    /// make it before using this constructor (spec section 5.3, S4.1 scenario 5).
    pub fn user_verb_unguarded() -> Self {
        Self {
            real: None,
            allow: true,
        }
    }

    /// Refuse `path` when it is, or resolves into, a real install path. `purpose` completes
    /// "refusing to ...".
    pub fn check_path(&self, path: &Path, purpose: &str) -> Result<(), GuardError> {
        self.check(path, purpose, false)
    }

    /// As [`check_path`](Self::check_path), and also refuse a path that contains a real install
    /// path (a recursive removal or move of `~` or `~/.local` would reach it).
    pub fn check_tree(&self, path: &Path, purpose: &str) -> Result<(), GuardError> {
        self.check(path, purpose, true)
    }

    fn check(&self, path: &Path, purpose: &str, ancestors: bool) -> Result<(), GuardError> {
        let Some(real) = self.protected() else {
            return Ok(());
        };
        let subject = path.display().to_string();
        let refuse = |what: &str| GuardError::hit(purpose, &subject, what);
        let target =
            canonicalize(path).map_err(|error| refuse(&format!("(unresolvable, {error})")))?;
        let target_prefixes = existing_prefixes(&target);
        let target_id = target_prefixes
            .first()
            .filter(|(prefix, _)| *prefix == target)
            .map(|(_, id)| *id);
        for protected in real.paths() {
            let shown = protected.display().to_string();
            // A protected path that cannot be resolved cannot be compared: fail closed.
            let resolved = canonicalize(protected)
                .map_err(|error| refuse(&format!("{shown} (unresolvable, {error})")))?;
            // The literal and the resolved form, then the identity of the deepest existing
            // ancestor, which also catches the macOS data-volume firmlink and a Unicode
            // normalization difference that a path comparison misses, and a hard link.
            let mut hit = [protected, resolved.as_path()].iter().any(|real| {
                under_or_equal(&target, real) || (ancestors && under_or_equal(real, &target))
            });
            let protected_prefixes = existing_prefixes(&resolved);
            if let Some((deepest, id)) = protected_prefixes.first() {
                let suffix = resolved.strip_prefix(deepest).unwrap_or(Path::new(""));
                hit |= target_prefixes.iter().any(|(prefix, prefix_id)| {
                    prefix_id == id
                        && target
                            .strip_prefix(prefix)
                            .is_ok_and(|rest| under_or_equal(rest, suffix))
                });
            }
            if ancestors && let Some(id) = target_id {
                hit |= protected_prefixes
                    .iter()
                    .any(|(_, prefix_id)| *prefix_id == id);
            }
            if hit {
                return Err(refuse(&shown));
            }
        }
        Ok(())
    }

    /// Refuse (unless allowed) as if the account's own `~/.pacer` were the target. For a
    /// service that names no data home: the manager gives it the account's real `HOME`.
    pub(crate) fn check_account_data_home(&self, purpose: &str) -> Result<(), GuardError> {
        match self.protected() {
            Some(real) => self.check_path(&real.pacer_home, purpose),
            None => Ok(()),
        }
    }

    /// Refuse the real service label (launchd) or unit name (systemd). The label is trimmed,
    /// case-folded and stripped of any `<domain>/<uid>/` prefix before the comparison, and a
    /// label that contains `/` or whitespace is refused outright.
    pub fn check_label(&self, label: &str, purpose: &str) -> Result<(), GuardError> {
        if self.protected().is_none() {
            return Ok(());
        }
        let name = label.trim().rsplit('/').next().unwrap_or("").to_lowercase();
        let real = matches!(
            name.as_str(),
            "com.pacer.serve" | "pacer-serve" | "pacer-serve.service"
        );
        if real || label.contains('/') || label.chars().any(char::is_whitespace) {
            return Err(GuardError::hit(purpose, label, "the real service label"));
        }
        Ok(())
    }

    fn protected(&self) -> Option<&RealInstall> {
        if self.allow { None } else { self.real.as_ref() }
    }
}

/// The existing ancestors of `path` (the path itself first, then its parents), each with its
/// (device, inode). The first entry is the deepest one that exists.
fn existing_prefixes(path: &Path) -> Vec<(PathBuf, (u64, u64))> {
    use std::os::unix::fs::MetadataExt;
    let found: Vec<_> = path
        .ancestors()
        .filter_map(|prefix| {
            let meta = fs::symlink_metadata(prefix).ok()?;
            Some((prefix.to_path_buf(), (meta.dev(), meta.ino())))
        })
        .collect();
    found
}

/// Resolve `path` like `realpath`, component by component with `lstat` and `readlink`, so a
/// symlink is followed even when its target does not exist (a dangling link), and `..` is
/// applied after the symlinks before it (POSIX), not lexically on the input. Components that do
/// not exist are kept as written. Any other filesystem error, or more than 40 links, is an error.
fn canonicalize(path: &Path) -> io::Result<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut queue: VecDeque<OsString> = names(&absolute);
    let mut current = PathBuf::from("/");
    let mut links = 0;
    let mut dead = false;
    while let Some(name) = queue.pop_front() {
        if name == "." {
            continue;
        }
        if name == ".." {
            current.pop();
            continue;
        }
        let next = current.join(&name);
        if dead {
            current = next;
            continue;
        }
        match fs::symlink_metadata(&next) {
            Ok(meta) if meta.file_type().is_symlink() => {
                links += 1;
                if links > MAX_SYMLINKS {
                    return Err(io::Error::other("too many levels of symbolic links"));
                }
                let target = fs::read_link(&next)?;
                for (index, part) in names(&target).into_iter().enumerate() {
                    queue.insert(index, part);
                }
                if target.is_absolute() {
                    current = PathBuf::from("/");
                }
            }
            Ok(_) => current = next,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                dead = true;
                current = next;
            }
            Err(error) => return Err(error),
        }
    }
    Ok(current)
}

fn names(path: &Path) -> VecDeque<OsString> {
    path.components()
        .filter_map(|component| match component {
            Component::Normal(name) => Some(name.to_owned()),
            Component::ParentDir => Some(OsString::from("..")),
            _ => None,
        })
        .collect()
}

/// Case-insensitive on macOS, where the default filesystem folds case: the walk keeps each
/// component as written, so `/Applications/Pacer.app` must equal the real path.
fn under_or_equal(target: &Path, real: &Path) -> bool {
    if cfg!(target_os = "macos") {
        let fold = |path: &Path| PathBuf::from(path.to_string_lossy().to_lowercase());
        fold(target).starts_with(fold(real))
    } else {
        target.starts_with(real)
    }
}

#[cfg(test)]
mod tests;
