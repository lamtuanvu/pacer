//! The only way this crate touches the disk: reads that refuse anything unsafe, and writes that
//! are atomic (temp file, fsync, rename, directory fsync), so a crash leaves the old file or the
//! complete new one. As `src/install/atomic.ts`, with two additions: every agent file must lie
//! under a trusted root, and the real-install guard sees every path.
use nix::{
    errno::Errno,
    fcntl::{AtFlags, OFlag, open, openat, renameat},
    sys::stat::{Mode, SFlag, fstatat, mkdirat},
    unistd::{UnlinkatFlags, unlinkat},
};
use pacer_foundation::api::{Code, CoreError};
use pacer_install::guard::Guard;
use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

/// A file as read: its text and permission bits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    pub text: String,
    pub mode: u32,
}

pub struct Fs {
    guard: Guard,
    #[cfg(test)]
    before_commit: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
    pacer_home: PathBuf,
    roots: Vec<PathBuf>,
    /// Exact files outside every root that a connect may read and edit: the one script a status
    /// line names (`plannerSelectedSources`).
    files: std::sync::Mutex<Vec<PathBuf>>,
}

/// Platform aliases of the root volume are real paths, not redirections.
const PLATFORM_ALIASES: [&str; 3] = ["/var", "/tmp", "/etc"];

fn denied(message: String) -> CoreError {
    CoreError::new(Code::CapabilityDenied, message)
}

fn io(path: &Path, error: std::io::Error) -> CoreError {
    CoreError::new(Code::Internal, format!("{}: {error}", path.display()))
}

/// Lexically normalize an absolute path; `..` is refused outright.
fn lexical(path: &Path) -> Result<PathBuf, CoreError> {
    if !path.is_absolute() {
        return Err(denied(format!(
            "integration path is not absolute: {}",
            path.display()
        )));
    }
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                return Err(denied(format!(
                    "integration path contains `..`: {}",
                    path.display()
                )));
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    Ok(out)
}

impl Fs {
    pub fn new(guard: Guard, pacer_home: PathBuf, roots: Vec<PathBuf>) -> Self {
        Self {
            guard,
            #[cfg(test)]
            before_commit: std::sync::Mutex::new(None),
            pacer_home,
            roots,
            files: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// Admit one exact file beside the roots. The path is still checked like any other (no `..`,
    /// no linked directory above it, a regular file).
    pub fn allow_file(&self, path: &Path) {
        if let Ok(path) = lexical(path)
            && let Ok(mut files) = self.files.lock()
            && !files.contains(&path)
        {
            files.push(path);
        }
    }

    pub fn pacer_home(&self) -> &Path {
        &self.pacer_home
    }

    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    /// Whether `path` is allowed at all: inside `$PACER_HOME` or under a trusted agent root.
    pub fn confine(&self, path: &Path) -> Result<PathBuf, CoreError> {
        let path = lexical(path)?;
        if path.starts_with(&self.pacer_home)
            || self.roots.iter().any(|r| path.starts_with(r))
            || self.files.lock().is_ok_and(|f| f.contains(&path))
        {
            return Ok(path);
        }
        Err(denied(format!(
            "integration path is outside the agent's configuration folders: {}",
            path.display()
        )))
    }

    /// Open every directory from the volume root without following a descendant link.
    /// Only the OS's fixed volume aliases may resolve before the descriptor walk.
    fn directory(&self, dir: &Path, create: bool) -> Result<Option<fs::File>, CoreError> {
        let mut physical = dir.to_path_buf();
        for alias in PLATFORM_ALIASES {
            if let Ok(tail) = dir.strip_prefix(alias) {
                physical = fs::canonicalize(alias).map_err(|e| io(dir, e))?.join(tail);
                break;
            }
        }
        let flags = OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
        let mut fd = fs::File::from(
            open(Path::new("/"), flags, Mode::empty()).map_err(|e| io(dir, e.into()))?,
        );
        let mut prefix = PathBuf::from("/");
        for part in physical.components() {
            let Component::Normal(name) = part else {
                continue;
            };
            prefix.push(name);
            let child = match openat(&fd, name, flags, Mode::empty()) {
                Ok(child) => child,
                Err(Errno::ENOENT) if create => {
                    self.guard
                        .check_path(&prefix, "create an integration directory")
                        .map_err(|e| denied(e.to_string()))?;
                    match mkdirat(&fd, name, Mode::S_IRWXU) {
                        Ok(()) => fd.sync_all().map_err(|e| io(dir, e))?,
                        Err(Errno::EEXIST) => {}
                        Err(e) => return Err(io(dir, e.into())),
                    }
                    openat(&fd, name, flags, Mode::empty()).map_err(|_| {
                        denied(format!("unsafe integration directory: {}", dir.display()))
                    })?
                }
                Err(Errno::ENOENT) => return Ok(None),
                Err(_) => {
                    return Err(denied(format!(
                        "unsafe integration directory: {}",
                        dir.display()
                    )));
                }
            };
            fd = fs::File::from(child);
        }
        Ok(Some(fd))
    }

    fn parent(&self, path: &Path, create: bool) -> Result<Option<fs::File>, CoreError> {
        self.directory(
            path.parent()
                .ok_or_else(|| denied("integration path has no parent".into()))?,
            create,
        )
    }

    /// Refuse a detached/replaced parent before committing. Even a subsequent swap cannot
    /// redirect renameat/unlinkat: both still address the pinned directory, never the link.
    fn verify_parent(&self, path: &Path, pinned: &fs::File) -> Result<(), CoreError> {
        let current = self
            .parent(path, false)?
            .ok_or_else(|| denied("integration directory changed".into()))?;
        let a = pinned.metadata().map_err(|e| io(path, e))?;
        let b = current.metadata().map_err(|e| io(path, e))?;
        if (a.dev(), a.ino()) != (b.dev(), b.ino()) {
            return Err(denied("integration directory changed".into()));
        }
        Ok(())
    }

    fn read_at(&self, path: &Path, parent: &fs::File) -> Result<Option<Image>, CoreError> {
        let name = path
            .file_name()
            .ok_or_else(|| denied("integration path has no filename".into()))?;
        let mut file = match openat(
            parent,
            name,
            OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK | OFlag::O_CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => fs::File::from(fd),
            Err(Errno::ENOENT) => return Ok(None),
            Err(_) => {
                return Err(denied(format!(
                    "unsafe integration file: {}",
                    path.display()
                )));
            }
        };
        let meta = file.metadata().map_err(|e| io(path, e))?;
        if !meta.is_file() {
            return Err(denied(format!(
                "unsafe integration file: {}",
                path.display()
            )));
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).map_err(|e| io(path, e))?;
        let text = String::from_utf8(bytes).map_err(|_| {
            denied(format!(
                "integration file is not UTF-8 text: {}",
                path.display()
            ))
        })?;
        Ok(Some(Image {
            text,
            mode: meta.mode() & 0o7777,
        }))
    }

    /// Only a missing file is `None`. Read the before-image through the pinned parent too.
    pub fn read(&self, path: &Path) -> Result<Option<Image>, CoreError> {
        let path = self.confine(path)?;
        let Some(parent) = self.parent(&path, false)? else {
            return Ok(None);
        };
        let image = self.read_at(&path, &parent)?;
        self.verify_parent(&path, &parent)?;
        Ok(image)
    }

    pub fn read_text(&self, path: &Path) -> Result<Option<String>, CoreError> {
        Ok(self.read(path)?.map(|i| i.text))
    }

    /// Write `text`. `mode` defaults to the file's owner bits when it exists, else 0600.
    pub fn write(&self, path: &Path, text: &str, mode: Option<u32>) -> Result<(), CoreError> {
        let path = self.confine(path)?;
        self.guard
            .check_path(&path, "write an integration file")
            .map_err(|e| denied(e.to_string()))?;
        let parent = self
            .parent(&path, true)?
            .ok_or_else(|| denied("integration directory missing".into()))?;
        let existing = self.read_at(&path, &parent)?;
        let mode = mode.unwrap_or_else(|| existing.map_or(0o600, |i| i.mode & 0o700));
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let name = path
            .file_name()
            .ok_or_else(|| denied("integration path has no filename".into()))?;
        let tmp = format!(
            "{}.pacer-{}-{}.tmp",
            name.to_string_lossy().chars().take(64).collect::<String>(),
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        self.commit_hook();
        let mut file = fs::File::from(
            openat(
                &parent,
                tmp.as_str(),
                OFlag::O_WRONLY
                    | OFlag::O_CREAT
                    | OFlag::O_EXCL
                    | OFlag::O_NOFOLLOW
                    | OFlag::O_CLOEXEC,
                Mode::from_bits_truncate(mode as _),
            )
            .map_err(|e| io(&path, e.into()))?,
        );
        let staged = (|| -> Result<(), CoreError> {
            file.write_all(text.as_bytes()).map_err(|e| io(&path, e))?;
            file.set_permissions(fs::Permissions::from_mode(mode))
                .map_err(|e| io(&path, e))?;
            file.sync_all().map_err(|e| io(&path, e))?;
            self.verify_parent(&path, &parent)?;
            renameat(&parent, tmp.as_str(), &parent, name).map_err(|e| io(&path, e.into()))?;
            parent.sync_all().map_err(|e| io(&path, e))
        })();
        if staged.is_err() {
            let _ = unlinkat(&parent, tmp.as_str(), UnlinkatFlags::NoRemoveDir);
            let _ = parent.sync_all();
        }
        staged
    }

    fn commit_hook(&self) {
        #[cfg(test)]
        if let Some(hook) = self
            .before_commit
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            hook();
        }
    }

    /// Remove through the same pinned parent used to inspect the file.
    pub fn remove(&self, path: &Path) -> Result<(), CoreError> {
        let path = self.confine(path)?;
        self.guard
            .check_path(&path, "remove an integration file")
            .map_err(|e| denied(e.to_string()))?;
        let Some(parent) = self.parent(&path, false)? else {
            return Ok(());
        };
        let name = path.file_name().unwrap_or_default();
        match fstatat(&parent, name, AtFlags::AT_SYMLINK_NOFOLLOW) {
            Ok(meta)
                if SFlag::from_bits_truncate(meta.st_mode) & SFlag::S_IFMT == SFlag::S_IFDIR =>
            {
                return Err(denied(format!(
                    "unsafe integration file: {}",
                    path.display()
                )));
            }
            Ok(_) => {}
            Err(Errno::ENOENT) => return Ok(()),
            Err(e) => return Err(io(&path, e.into())),
        }
        self.commit_hook();
        self.verify_parent(&path, &parent)?;
        match unlinkat(&parent, name, UnlinkatFlags::NoRemoveDir) {
            Ok(()) => parent.sync_all().map_err(|e| io(&path, e)),
            Err(Errno::ENOENT) => Ok(()),
            Err(e) => Err(io(&path, e.into())),
        }
    }

    /// A directory under `$PACER_HOME`, created 0700 without following existing links.
    pub fn private_dir(&self, dir: &Path) -> Result<(), CoreError> {
        let dir = self.confine(dir)?;
        self.guard
            .check_path(&dir, "create an integration directory")
            .map_err(|e| denied(e.to_string()))?;
        let fd = self
            .directory(&dir, true)?
            .ok_or_else(|| denied("integration directory missing".into()))?;
        fd.set_permissions(fs::Permissions::from_mode(0o700))
            .map_err(|e| io(&dir, e))
    }

    pub fn guard(&self) -> &Guard {
        &self.guard
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn parent_swap_between_check_and_write_refuses_and_cleans_pinned_temp() {
        swapped_parent(false);
    }

    #[test]
    fn parent_swap_before_unlink_refuses_removal() {
        swapped_parent(true);
    }

    fn swapped_parent(remove: bool) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("agent");
        let outside = tmp.path().join("outside");
        let moved = tmp.path().join("original");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&outside).unwrap();
        fs::write(root.join("settings.json"), "original\n").unwrap();
        fs::write(outside.join("settings.json"), "outside\n").unwrap();
        let fs = Fs::new(
            Guard::from_env(&Default::default()).unwrap(),
            tmp.path().join("pacer"),
            vec![root.clone()],
        );
        let (r, o, m) = (root.clone(), outside.clone(), moved.clone());
        *fs.before_commit.lock().unwrap() = Some(Box::new(move || {
            std::fs::rename(&r, &m).unwrap();
            symlink(&o, &r).unwrap();
        }));
        let result = if remove {
            fs.remove(&root.join("settings.json"))
        } else {
            fs.write(&root.join("settings.json"), "replacement", None)
        };
        assert_eq!(result.unwrap_err().code, Code::CapabilityDenied);
        assert_eq!(
            std::fs::read_to_string(outside.join("settings.json")).unwrap(),
            "outside\n"
        );
        assert_eq!(
            std::fs::read_to_string(moved.join("settings.json")).unwrap(),
            "original\n"
        );
        assert_eq!(
            std::fs::read_dir(&moved).unwrap().count(),
            1,
            "no leaked staging file"
        );
        assert_eq!(
            std::fs::read_dir(&outside).unwrap().count(),
            1,
            "no outside staging file"
        );
    }

    #[test]
    fn directory_creation_refuses_existing_symlinked_parents() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside");
        let root = tmp.path().join("agent");
        fs::create_dir(&outside).unwrap();
        fs::create_dir(&root).unwrap();
        symlink(&outside, root.join("linked")).unwrap();
        let fs = Fs::new(
            Guard::from_env(&Default::default()).unwrap(),
            tmp.path().join("pacer"),
            vec![root.clone()],
        );
        assert!(
            fs.write(&root.join("linked/new/settings.json"), "text", None)
                .is_err()
        );
        assert!(fs.private_dir(&root.join("linked/private")).is_err());
        assert_eq!(std::fs::read_dir(outside).unwrap().count(), 0);
    }
}
