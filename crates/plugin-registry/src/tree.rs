//! `fs.tree`: directory trees the host grants to one call (S2.14).
//!
//! The call holds a descriptor of each granted root. Every path is opened one component at a
//! time from that descriptor with `O_NOFOLLOW`, so a link, or a parent swapped for one,
//! cannot lead outside. Hard links, special files, other volumes and version-control data
//! are refused. The plugin process itself is not sandboxed; this limits what the host does
//! for it.

use nix::{
    dir::{Dir, Type},
    errno::Errno,
    fcntl::{AtFlags, OFlag, openat, renameat},
    sys::stat::{FileStat, Mode, SFlag, fchmod, fstat, fstatat, mkdirat},
    unistd::{UnlinkatFlags, fsync, unlinkat},
};
use serde_json::{Value, json};
use std::{
    fs::File,
    io::Write,
    os::{
        fd::{AsFd, OwnedFd},
        unix::fs::FileExt,
    },
    path::{Path, PathBuf},
    time::Instant,
};
use unicode_normalization::UnicodeNormalization;

pub const MAX_TREES: usize = 8;
const LIST_MAX: u64 = 500;
const SCAN_MAX: usize = 20_000;
const LIST_MAX_BYTES: usize = 512 * 1024;
const READ_MAX: u64 = 256 * 1024;
const WRITE_MAX: usize = 512 * 1024;
const PATH_MAX_BYTES: usize = 1024;
const DEPTH_MAX: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TreeMode {
    Read,
    ReadWrite,
}

impl TreeMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::ReadWrite => "read-write",
        }
    }
}

/// One directory the host issues to a call. `path` is absolute and must be its real path.
#[derive(Clone, Debug)]
pub struct TreeGrant {
    pub name: String,
    pub path: PathBuf,
    pub mode: TreeMode,
}

/// A refusal: the wire code and a message that names only the rule.
#[derive(Debug)]
pub struct TreeError {
    pub code: &'static str,
    pub message: String,
}

fn err(code: &'static str, message: impl Into<String>) -> TreeError {
    TreeError {
        code,
        message: message.into(),
    }
}
fn denied<T>(message: impl Into<String>) -> Result<T, TreeError> {
    Err(err("capability_denied", message))
}
fn invalid<T>(message: impl Into<String>) -> Result<T, TreeError> {
    Err(err("invalid_input", message))
}

struct Tree {
    handle: String,
    grant: TreeGrant,
    fd: OwnedFd,
    dev: u64,
    ino: u64,
}

pub struct TreeBroker {
    trees: Vec<Tree>,
    deadline: Instant,
}

const VCS: &[&str] = &[".git", ".hg", ".svn", ".jj", ".sl", ".bzr"];

/// Whether a file system could take `name` for `.git` or another version-control folder:
/// case, ignored characters, trailing dots and spaces, Windows short names.
pub fn is_vcs_name(name: &str) -> bool {
    let folded: String = name
        .nfkc()
        .filter(|c| {
            !matches!(*c, '\u{200c}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{206a}'..='\u{206f}' | '\u{feff}')
        })
        .collect::<String>()
        .to_lowercase();
    let folded = folded.trim_end_matches(['.', ' ']);
    if VCS.contains(&folded) {
        return true;
    }
    folded
        .strip_prefix("git~")
        .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
}

/// The components of a path inside a tree; the empty path is the root itself.
fn parts(path: &str) -> Result<Vec<String>, TreeError> {
    if path.is_empty() {
        return Ok(vec![]);
    }
    if path.contains('\0') {
        return invalid("path is not valid text");
    }
    if path.len() > PATH_MAX_BYTES {
        return invalid(format!("path is over {PATH_MAX_BYTES} bytes"));
    }
    let parts: Vec<&str> = path.split('/').collect();
    if parts.len() > DEPTH_MAX {
        return invalid(format!("path is over {DEPTH_MAX} levels deep"));
    }
    for part in &parts {
        if matches!(*part, "" | "." | "..") || part.eq_ignore_ascii_case("..namedfork") {
            return denied("path must be relative and stay inside the granted directory");
        }
        if is_vcs_name(part) {
            return denied("version-control data is not available in a granted directory");
        }
    }
    Ok(parts.into_iter().map(str::to_owned).collect())
}

fn file_flags() -> OFlag {
    OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK | OFlag::O_CLOEXEC
}
fn dir_flags() -> OFlag {
    OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC
}

fn kind_of(stat: &FileStat) -> SFlag {
    SFlag::from_bits_truncate(stat.st_mode) & SFlag::S_IFMT
}

fn same(a: &FileStat, dev: u64, ino: u64) -> bool {
    a.st_dev as u64 == dev && a.st_ino == ino
}

/// Map a failed open: a missing name is `not_found`, anything else (a link, the wrong type)
/// is a refusal.
fn refused(error: Errno) -> TreeError {
    if error == Errno::ENOENT {
        err(
            "not_found",
            "no such file or directory in the granted directory",
        )
    } else if matches!(
        error,
        Errno::ELOOP | Errno::ENOTDIR | Errno::EISDIR | Errno::EACCES | Errno::EPERM
    ) {
        err(
            "capability_denied",
            "path is a link, has the wrong type or cannot be opened",
        )
    } else {
        err(
            "plugin_unavailable",
            format!("file operation failed ({error})"),
        )
    }
}

fn assert_own_file(parent: &impl AsFd, name: &str, stat: &FileStat) -> Result<(), TreeError> {
    let named = fstatat(parent, name, AtFlags::AT_SYMLINK_NOFOLLOW).map_err(refused)?;
    if named.st_ino != stat.st_ino {
        return Err(err("conflict", "file changed while it was opened"));
    }
    if named.st_nlink != 1 || stat.st_nlink != 1 {
        return denied("hard-linked files are not available in a granted directory");
    }
    Ok(())
}

/// Open `name` in `parent` without following a link, and refuse what is not this tree's own
/// plain content.
fn open_entry(parent: &impl AsFd, name: &str, directory: bool) -> Result<OwnedFd, TreeError> {
    let flags = if directory { dir_flags() } else { file_flags() };
    let fd = openat(parent, name, flags, Mode::empty()).map_err(refused)?;
    let stat = fstat(&fd).map_err(refused)?;
    let want = if directory {
        SFlag::S_IFDIR
    } else {
        SFlag::S_IFREG
    };
    if kind_of(&stat) != want {
        return denied(if directory {
            "path component is not a directory"
        } else {
            "path is not a regular file"
        });
    }
    if !directory {
        assert_own_file(parent, name, &stat)?;
    }
    let parent_stat = fstat(parent).map_err(refused)?;
    if stat.st_dev != parent_stat.st_dev {
        return denied("path is on another volume");
    }
    // Whatever spelling the file system accepts, this is `.git` when it is the same object.
    if let Ok(git) = openat(parent, ".git", file_flags(), Mode::empty())
        && let Ok(g) = fstat(&git)
        && same(&g, stat.st_dev as u64, stat.st_ino)
    {
        return denied("version-control data is not available in a granted directory");
    }
    Ok(fd)
}

/// A fresh descriptor of the directory at `parts` below `root`.
fn open_directory(root: &impl AsFd, parts: &[String], create: bool) -> Result<OwnedFd, TreeError> {
    let mut current = openat(root, ".", dir_flags(), Mode::empty()).map_err(refused)?;
    for part in parts {
        let next = match open_entry(&current, part, true) {
            Ok(fd) => fd,
            Err(e) if create && e.code == "not_found" => {
                match mkdirat(&current, part.as_str(), Mode::from_bits_truncate(0o777)) {
                    Ok(()) | Err(Errno::EEXIST) => {}
                    Err(e) => return Err(refused(e)),
                }
                open_entry(&current, part, true)?
            }
            Err(e) => return Err(e),
        };
        current = next;
    }
    Ok(current)
}

fn real(path: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(path).ok()
}

fn identity_of(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).ok().map(|m| (m.dev(), m.ino()))
}

/// Whether `identity` is `path` or one of the directories above it.
fn at_or_above(identity: (u64, u64), path: &Path) -> bool {
    let Some(mut current) = real(path) else {
        return false;
    };
    loop {
        if identity_of(&current) == Some(identity) {
            return true;
        }
        match current.parent() {
            Some(parent) => current = parent.to_path_buf(),
            None => return false,
        }
    }
}

/// What is never granted, whoever asks: version-control data, the user's home, and pacer's
/// own state except one task's worktree.
fn assert_grantable(
    home: &Path,
    pacer_home: &Path,
    path: &Path,
    identity: (u64, u64),
) -> Result<(), TreeError> {
    if path
        .components()
        .any(|c| c.as_os_str().to_str().is_none_or(is_vcs_name))
    {
        return denied(format!(
            "cannot grant {}: it is version-control data",
            path.display()
        ));
    }
    for h in [home, pacer_home] {
        if at_or_above(identity, h) {
            return denied(format!(
                "cannot grant {}: it contains the home directory",
                path.display()
            ));
        }
    }
    let Some(pacer) = real(pacer_home) else {
        return Ok(());
    };
    let Some(pacer_identity) = identity_of(&pacer) else {
        return Ok(());
    };
    if !at_or_above(pacer_identity, path) {
        return Ok(());
    }
    let worktrees = pacer.join("worktrees");
    match path.strip_prefix(&worktrees) {
        Ok(rest) if rest.components().count() >= 2 => Ok(()),
        _ => denied(format!(
            "cannot grant {}: it is pacer's own data",
            path.display()
        )),
    }
}

fn mtime_ms(stat: &FileStat) -> f64 {
    stat.st_mtime as f64 * 1000.0 + stat.st_mtime_nsec as f64 / 1_000_000.0
}

impl TreeBroker {
    /// Pin every granted root now, before the plugin is asked anything.
    pub fn prepare(
        home: &Path,
        pacer_home: &Path,
        grants: &[TreeGrant],
        deadline: Instant,
    ) -> Result<Self, TreeError> {
        if grants.len() > MAX_TREES {
            return Err(err(
                "too_large",
                format!("a call gets at most {MAX_TREES} directory trees"),
            ));
        }
        let mut trees: Vec<Tree> = Vec::new();
        for (index, grant) in grants.iter().enumerate() {
            let name_ok = !grant.name.is_empty()
                && grant.name.len() <= 64
                && grant.name.as_bytes()[0].is_ascii_alphanumeric()
                && grant
                    .name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
            if !name_ok {
                return invalid("tree name is 1-64 lowercase letters, digits and hyphens");
            }
            if trees.iter().any(|t| t.grant.name == grant.name) {
                return invalid("tree names are unique within a call");
            }
            if !grant.path.is_absolute() || grant.path.as_os_str().len() > 4096 {
                return denied("a granted directory is an absolute path");
            }
            if real(&grant.path).as_deref() != Some(grant.path.as_path()) {
                return denied(format!(
                    "cannot grant {}: it is missing, a link or not a directory",
                    grant.path.display()
                ));
            }
            let fd = openat(
                nix::fcntl::AT_FDCWD,
                grant.path.as_path(),
                dir_flags(),
                Mode::empty(),
            )
            .map_err(|_| err("capability_denied", "granted directory is not available"))?;
            let stat = fstat(&fd).map_err(refused)?;
            let tree = Tree {
                handle: format!("tree-{index}"),
                grant: grant.clone(),
                fd,
                dev: stat.st_dev as u64,
                ino: stat.st_ino,
            };
            Self::current_tree(&tree)?;
            assert_grantable(home, pacer_home, &grant.path, (tree.dev, tree.ino))?;
            trees.push(tree);
        }
        Ok(Self { trees, deadline })
    }

    fn current_tree(tree: &Tree) -> Result<(), TreeError> {
        let ok = real(&tree.grant.path).as_deref() == Some(tree.grant.path.as_path())
            && std::fs::symlink_metadata(&tree.grant.path).is_ok_and(|m| {
                use std::os::unix::fs::MetadataExt;
                m.dev() == tree.dev && m.ino() == tree.ino
            })
            && fstat(&tree.fd).is_ok_and(|s| same(&s, tree.dev, tree.ino));
        if ok {
            Ok(())
        } else {
            denied("granted directory changed since the call started")
        }
    }

    fn active(&self) -> Result<(), TreeError> {
        if Instant::now() >= self.deadline {
            return Err(err("plugin_timeout", "the call's deadline passed"));
        }
        Ok(())
    }

    /// Answer one `capability.fs.tree.*` request.
    pub fn answer(&self, method: &str, params: &Value) -> Result<Value, TreeError> {
        self.active()?;
        if method == "capability.fs.tree.roots" {
            let trees: Vec<Value> = self
                .trees
                .iter()
                .map(|t| {
                    json!({"tree": t.handle, "name": t.grant.name,
                        "path": t.grant.path.to_string_lossy(), "mode": t.grant.mode.as_str()})
                })
                .collect();
            return Ok(json!({"trees": trees}));
        }
        let handle = params["tree"].as_str().unwrap_or("");
        let Some(tree) = self.trees.iter().find(|t| t.handle == handle) else {
            return denied("that directory was not granted to this call");
        };
        let parts = parts(params["path"].as_str().unwrap_or(""))?;
        if method != "capability.fs.tree.list" && parts.is_empty() {
            return invalid("path names the granted directory itself");
        }
        Self::current_tree(tree)?;
        match method {
            "capability.fs.tree.list" => {
                let limit = params["limit"]
                    .as_u64()
                    .unwrap_or(LIST_MAX)
                    .clamp(1, LIST_MAX);
                self.list(tree, &parts, params["after"].as_str(), limit as usize)
            }
            "capability.fs.tree.read" => {
                let offset = params["offset"].as_u64().unwrap_or(0);
                let length = params["length"].as_u64().unwrap_or(READ_MAX).min(READ_MAX);
                self.read(tree, &parts, offset, length)
            }
            "capability.fs.tree.write" => {
                if tree.grant.mode != TreeMode::ReadWrite {
                    return denied("that directory was granted read-only");
                }
                let text = params["base64"].as_str().unwrap_or("");
                self.write(tree, &parts, &decode(text)?)
            }
            _ => Err(err("unknown_op", "unknown tree method")),
        }
    }

    fn list(
        &self,
        tree: &Tree,
        parts: &[String],
        after: Option<&str>,
        limit: usize,
    ) -> Result<Value, TreeError> {
        let directory = open_directory(&tree.fd, parts, false)?;
        let mut dir = Dir::from_fd(
            directory
                .try_clone()
                .map_err(|e| err("plugin_unavailable", e.to_string()))?,
        )
        .map_err(refused)?;
        let mut found: Vec<(Vec<u8>, String, Option<Type>)> = Vec::new();
        let (mut scanned, mut skipped) = (0usize, 0u64);
        for entry in dir.iter() {
            let entry = entry.map_err(refused)?;
            let bytes = entry.file_name().to_bytes().to_vec();
            if bytes == b"." || bytes == b".." {
                continue;
            }
            scanned += 1;
            if scanned > SCAN_MAX {
                return Err(err(
                    "too_large",
                    format!("directory has over {SCAN_MAX} entries"),
                ));
            }
            let Ok(name) = String::from_utf8(bytes.clone()) else {
                skipped += 1;
                continue;
            };
            if is_vcs_name(&name) || after.is_some_and(|a| bytes.as_slice() <= a.as_bytes()) {
                continue;
            }
            found.push((bytes, name, entry.file_type()));
        }
        found.sort_by(|a, b| a.0.cmp(&b.0));
        let mut entries: Vec<Value> = Vec::new();
        let (mut size, mut next) = (0usize, None);
        for (_, name, kind) in found {
            let kind = match kind {
                Some(Type::File) => "file",
                Some(Type::Directory) => "directory",
                Some(Type::Symlink) => "symlink",
                Some(_) => "other",
                None => match openat(&directory, name.as_str(), file_flags(), Mode::empty())
                    .ok()
                    .and_then(|fd| fstat(&fd).ok())
                {
                    Some(s) if kind_of(&s) == SFlag::S_IFREG => "file",
                    Some(s) if kind_of(&s) == SFlag::S_IFDIR => "directory",
                    _ => "other",
                },
            };
            let entry = json!({"name": name, "kind": kind});
            size += entry.to_string().len() + 1;
            if entries.len() == limit || size > LIST_MAX_BYTES {
                next = entries
                    .last()
                    .and_then(|e| e["name"].as_str())
                    .map(str::to_owned);
                break;
            }
            entries.push(entry);
        }
        self.active()?;
        let mut out = json!({"entries": entries, "skipped": skipped});
        if let Some(next) = next {
            out["next"] = json!(next);
        }
        Ok(out)
    }

    fn read(
        &self,
        tree: &Tree,
        parts: &[String],
        offset: u64,
        length: u64,
    ) -> Result<Value, TreeError> {
        let (name, parents) = parts
            .split_last()
            .ok_or_else(|| err("invalid_input", "path"))?;
        let directory = open_directory(&tree.fd, parents, false)?;
        let file = File::from(open_entry(&directory, name, false)?);
        let before = fstat(&file).map_err(refused)?;
        let size = before.st_size.max(0) as u64;
        let want = length.min(size.saturating_sub(offset)) as usize;
        let mut bytes = vec![0u8; want];
        let mut count = 0usize;
        while count < want {
            self.active()?;
            let n = file
                .read_at(&mut bytes[count..], offset + count as u64)
                .map_err(|e| err("plugin_unavailable", e.to_string()))?;
            if n == 0 {
                return Err(err("conflict", "file changed during the read"));
            }
            count += n;
        }
        let after = fstat(&file).map_err(refused)?;
        if after.st_size != before.st_size || mtime_ms(&after) != mtime_ms(&before) {
            return Err(err("conflict", "file changed during the read"));
        }
        assert_own_file(&directory, name, &after)?;
        use base64::{Engine, engine::general_purpose::STANDARD};
        Ok(json!({"base64": STANDARD.encode(&bytes), "size": size, "mtimeMs": mtime_ms(&before)}))
    }

    fn write(&self, tree: &Tree, parts: &[String], bytes: &[u8]) -> Result<Value, TreeError> {
        let (name, parents) = parts
            .split_last()
            .ok_or_else(|| err("invalid_input", "path"))?;
        let directory = open_directory(&tree.fd, parents, true)?;
        let mut mode = 0o644u32;
        match open_entry(&directory, name, false) {
            Ok(existing) => {
                mode = fstat(&existing).map_err(refused)?.st_mode as u32 & 0o777;
            }
            Err(e) if e.code == "not_found" => {}
            Err(e) => return Err(e),
        }
        let staged = format!(".pacer-write-{}.tmp", uuid::Uuid::new_v4());
        let fd = openat(
            &directory,
            staged.as_str(),
            OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
            Mode::from_bits_truncate(0o600),
        )
        .map_err(refused)?;
        let mut published = false;
        let result = (|| {
            fchmod(&fd, Mode::from_bits_truncate(mode as _)).map_err(refused)?;
            let mut file = File::from(
                fd.try_clone()
                    .map_err(|e| err("plugin_unavailable", e.to_string()))?,
            );
            file.write_all(bytes)
                .map_err(|e| err("plugin_unavailable", e.to_string()))?;
            fsync(&fd).map_err(refused)?;
            Self::current_tree(tree)?;
            let again = open_directory(&tree.fd, parents, false)?;
            let (a, b) = (
                fstat(&again).map_err(refused)?,
                fstat(&directory).map_err(refused)?,
            );
            if a.st_ino != b.st_ino || a.st_dev != b.st_dev {
                return Err(err("conflict", "directory changed during the write"));
            }
            self.active()?;
            renameat(&directory, staged.as_str(), &directory, name.as_str()).map_err(refused)?;
            published = true;
            Ok(json!({"bytes": bytes.len()}))
        })();
        if !published {
            let _ = unlinkat(&directory, staged.as_str(), UnlinkatFlags::NoRemoveDir);
        }
        result
    }
}

fn decode(text: &str) -> Result<Vec<u8>, TreeError> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let bytes = STANDARD
        .decode(text)
        .ok()
        .filter(|b| STANDARD.encode(b) == text)
        .ok_or_else(|| err("invalid_input", "base64 is not canonical"))?;
    if bytes.len() > WRITE_MAX {
        return Err(err(
            "too_large",
            format!("a write is at most {WRITE_MAX} bytes"),
        ));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::time::Duration;

    struct Fixture {
        _dir: tempfile::TempDir,
        home: PathBuf,
        work: PathBuf,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let home = base.join("home");
        let work = base.join("work");
        std::fs::create_dir_all(home.join(".pacer")).unwrap();
        std::fs::create_dir_all(work.join("src")).unwrap();
        std::fs::write(work.join("src/a.txt"), "hello").unwrap();
        std::fs::create_dir_all(work.join(".git")).unwrap();
        std::fs::write(work.join(".git/config"), "secret").unwrap();
        Fixture {
            _dir: dir,
            home,
            work,
        }
    }

    fn broker(f: &Fixture, mode: TreeMode) -> TreeBroker {
        TreeBroker::prepare(
            &f.home,
            &f.home.join(".pacer"),
            &[TreeGrant {
                name: "worktree".into(),
                path: f.work.clone(),
                mode,
            }],
            Instant::now() + Duration::from_secs(30),
        )
        .unwrap()
    }

    fn call(b: &TreeBroker, method: &str, params: Value) -> Result<Value, String> {
        b.answer(&format!("capability.fs.tree.{method}"), &params)
            .map_err(|e| format!("{}: {}", e.code, e.message))
    }

    #[test]
    fn list_and_read_stay_inside_the_tree() {
        let f = fixture();
        let b = broker(&f, TreeMode::Read);
        let listed = call(&b, "list", json!({"tree": "tree-0"})).unwrap();
        let names: Vec<&str> = listed["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["src"], ".git is never listed");
        let read = call(&b, "read", json!({"tree": "tree-0", "path": "src/a.txt"})).unwrap();
        assert_eq!(read["size"], 5);
        for bad in [
            "../x",
            "src/../../x",
            "/etc/passwd",
            ".git/config",
            "src//a.txt",
            ".GIT/config",
        ] {
            let e = call(&b, "read", json!({"tree": "tree-0", "path": bad})).unwrap_err();
            assert!(e.starts_with("capability_denied"), "{bad}: {e}");
        }
    }

    #[test]
    fn links_are_refused() {
        let f = fixture();
        std::fs::write(f.home.join("secret"), "s").unwrap();
        std::os::unix::fs::symlink(f.home.join("secret"), f.work.join("src/link")).unwrap();
        std::fs::hard_link(f.home.join("secret"), f.work.join("src/hard")).unwrap();
        let b = broker(&f, TreeMode::Read);
        for p in ["src/link", "src/hard"] {
            let e = call(&b, "read", json!({"tree": "tree-0", "path": p})).unwrap_err();
            assert!(e.starts_with("capability_denied"), "{p}: {e}");
        }
        let listed = call(&b, "list", json!({"tree": "tree-0", "path": "src"})).unwrap();
        let link = listed["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["name"] == "link")
            .unwrap();
        assert_eq!(link["kind"], "symlink");
    }

    #[test]
    fn writes_need_a_read_write_grant_and_are_atomic() {
        let f = fixture();
        let ro = broker(&f, TreeMode::Read);
        let e = call(
            &ro,
            "write",
            json!({"tree": "tree-0", "path": "n.txt", "base64": "aGk="}),
        )
        .unwrap_err();
        assert!(e.contains("read-only"), "{e}");
        let rw = broker(&f, TreeMode::ReadWrite);
        call(
            &rw,
            "write",
            json!({"tree": "tree-0", "path": "deep/er/n.txt", "base64": "aGk="}),
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(f.work.join("deep/er/n.txt")).unwrap(),
            "hi"
        );
        let e = call(
            &rw,
            "write",
            json!({"tree": "tree-0", "path": ".git/x", "base64": "aGk="}),
        )
        .unwrap_err();
        assert!(e.starts_with("capability_denied"), "{e}");
        let e = call(
            &rw,
            "write",
            json!({"tree": "tree-0", "path": "n.txt", "base64": "aGk"}),
        )
        .unwrap_err();
        assert!(e.starts_with("invalid_input"), "{e}");
    }

    #[test]
    fn a_swapped_root_stops_the_call() {
        let f = fixture();
        let b = broker(&f, TreeMode::Read);
        let moved = f.work.with_file_name("moved");
        std::fs::rename(&f.work, &moved).unwrap();
        std::fs::create_dir(&f.work).unwrap();
        let e = call(&b, "list", json!({"tree": "tree-0"})).unwrap_err();
        assert!(e.contains("changed since the call started"), "{e}");
    }

    #[test]
    fn the_home_and_pacer_data_are_never_granted() {
        let f = fixture();
        for path in [
            f.home.clone(),
            f.home.join(".pacer"),
            f.home.parent().unwrap().to_path_buf(),
            f.work.join(".git"),
        ] {
            let r = TreeBroker::prepare(
                &f.home,
                &f.home.join(".pacer"),
                &[TreeGrant {
                    name: "t".into(),
                    path: path.clone(),
                    mode: TreeMode::Read,
                }],
                Instant::now() + Duration::from_secs(5),
            );
            assert!(r.is_err(), "{}", path.display());
        }
        let wt = f.home.join(".pacer/worktrees/repo/task");
        std::fs::create_dir_all(&wt).unwrap();
        assert!(
            TreeBroker::prepare(
                &f.home,
                &f.home.join(".pacer"),
                &[TreeGrant {
                    name: "t".into(),
                    path: wt,
                    mode: TreeMode::ReadWrite
                }],
                Instant::now() + Duration::from_secs(5)
            )
            .is_ok()
        );
    }

    #[test]
    fn a_link_to_the_root_is_not_a_grant() {
        let f = fixture();
        let link = f.work.with_file_name("alias");
        std::os::unix::fs::symlink(&f.work, &link).unwrap();
        let r = TreeBroker::prepare(
            &f.home,
            &f.home.join(".pacer"),
            &[TreeGrant {
                name: "t".into(),
                path: link,
                mode: TreeMode::Read,
            }],
            Instant::now() + Duration::from_secs(5),
        );
        assert!(r.is_err());
    }

    #[test]
    fn pages_continue_after_the_last_name() {
        let f = fixture();
        for n in ["b", "c", "d"] {
            std::fs::write(f.work.join(n), n).unwrap();
        }
        let b = broker(&f, TreeMode::Read);
        let first = call(&b, "list", json!({"tree": "tree-0", "limit": 2})).unwrap();
        assert_eq!(first["next"], "c");
        let second = call(
            &b,
            "list",
            json!({"tree": "tree-0", "limit": 2, "after": "c"}),
        )
        .unwrap();
        assert_eq!(second["entries"][0]["name"], "d");
    }

    #[test]
    fn vcs_spellings_are_caught() {
        for n in [
            ".git",
            ".GIT",
            ".git.",
            ".git ",
            "git~1",
            ".g\u{200d}it",
            ".hg",
        ] {
            assert!(is_vcs_name(n), "{n:?}");
        }
        assert!(!is_vcs_name(".github") && !is_vcs_name("gitignore"));
    }
}
