//! The only way this crate touches the disk: reads that refuse anything unsafe, and writes that
//! are atomic (temp file, fsync, rename, directory fsync), so a crash leaves the old file or the
//! complete new one. As `src/install/atomic.ts`, with two additions: every agent file must lie
//! under a trusted root, and the real-install guard sees every path.
use pacer_foundation::api::{Code, CoreError};
use pacer_install::guard::Guard;
use std::{
    fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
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

    /// Reject redirected directories anywhere above `path`.
    fn check_parents(&self, path: &Path) -> Result<(), CoreError> {
        for parent in path.ancestors().skip(1) {
            match fs::symlink_metadata(parent) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    if !PLATFORM_ALIASES.iter().any(|a| Path::new(a) == parent) {
                        return Err(denied(format!(
                            "unsafe integration directory: {}",
                            parent.display()
                        )));
                    }
                }
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(io(parent, e)),
            }
        }
        Ok(())
    }

    /// Only a missing file is `None`. A link, directory, special file or unreadable file is an
    /// error, never an empty file.
    pub fn read(&self, path: &Path) -> Result<Option<Image>, CoreError> {
        let path = self.confine(path)?;
        self.check_parents(&path)?;
        let meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(io(&path, e)),
        };
        if !meta.is_file() || meta.file_type().is_symlink() {
            return Err(denied(format!(
                "unsafe integration file: {}",
                path.display()
            )));
        }
        let bytes = fs::read(&path).map_err(|e| io(&path, e))?;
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

    pub fn read_text(&self, path: &Path) -> Result<Option<String>, CoreError> {
        Ok(self.read(path)?.map(|i| i.text))
    }

    /// Write `text`. `mode` defaults to the file's owner bits when it exists, else 0600.
    pub fn write(&self, path: &Path, text: &str, mode: Option<u32>) -> Result<(), CoreError> {
        let path = self.confine(path)?;
        self.guard
            .check_path(&path, "write an integration file")
            .map_err(|e| denied(e.to_string()))?;
        let existing = self.read(&path)?;
        let mode = mode.unwrap_or_else(|| existing.map_or(0o600, |i| i.mode & 0o700));
        let dir = path
            .parent()
            .ok_or_else(|| denied("integration path has no parent".into()))?;
        self.make_dirs(dir)?;
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let tmp = dir.join(format!(
            "{}.pacer-{}-{}.tmp",
            name.chars().take(64).collect::<String>(),
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let staged = (|| -> std::io::Result<()> {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(mode)
                .open(&tmp)?;
            file.write_all(text.as_bytes())?;
            file.set_permissions(fs::Permissions::from_mode(mode))?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp, &path)?;
            fs::File::open(dir)?.sync_all()
        })();
        if let Err(e) = staged {
            let _ = fs::remove_file(&tmp);
            return Err(io(&path, e));
        }
        Ok(())
    }

    fn make_dirs(&self, dir: &Path) -> Result<(), CoreError> {
        let mut missing = Vec::new();
        for d in dir.ancestors() {
            if fs::symlink_metadata(d).is_ok() {
                break;
            }
            missing.push(d.to_path_buf());
        }
        for d in missing.into_iter().rev() {
            self.guard
                .check_path(&d, "create an integration directory")
                .map_err(|e| denied(e.to_string()))?;
            match fs::DirBuilder::new().mode(0o700).create(&d) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(io(&d, e)),
            }
        }
        Ok(())
    }

    /// Remove a file; a missing one is fine.
    pub fn remove(&self, path: &Path) -> Result<(), CoreError> {
        let path = self.confine(path)?;
        self.guard
            .check_path(&path, "remove an integration file")
            .map_err(|e| denied(e.to_string()))?;
        self.check_parents(&path)?;
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(io(&path, e)),
            Ok(m) if m.is_dir() => {
                return Err(denied(format!(
                    "unsafe integration file: {}",
                    path.display()
                )));
            }
            Ok(_) => {}
        }
        fs::remove_file(&path).map_err(|e| io(&path, e))?;
        if let Some(dir) = path.parent() {
            let _ = fs::File::open(dir).and_then(|d| d.sync_all());
        }
        Ok(())
    }

    /// A directory under `$PACER_HOME`, created 0700.
    pub fn private_dir(&self, dir: &Path) -> Result<(), CoreError> {
        let dir = self.confine(dir)?;
        self.check_parents(&dir.join("x"))?;
        self.make_dirs(&dir)?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).map_err(|e| io(&dir, e))
    }

    pub fn guard(&self) -> &Guard {
        &self.guard
    }
}
