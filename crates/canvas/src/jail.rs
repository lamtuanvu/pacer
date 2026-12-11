//! Descriptor-relative canvas access. Every component is opened without following links.
use crate::{err, internal, invalid};
use nix::{
    dir::Dir,
    errno::Errno,
    fcntl::{AtFlags, OFlag, open, openat, renameat},
    sys::stat::{Mode, SFlag, fstatat, mkdirat},
    unistd::{UnlinkatFlags, unlinkat},
};
use pacer_foundation::api::{Code, CoreError};
use std::{
    ffi::OsString,
    fs::File,
    io::Write,
    path::{Component, Path},
};
fn flags() -> OFlag {
    OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK | OFlag::O_CLOEXEC
}
fn failure(e: Errno) -> CoreError {
    if e == Errno::ENOENT {
        err(Code::NotFound, "file or folder not found")
    } else {
        invalid("file must be a regular file inside the project")
    }
}
fn parts(path: &Path) -> Result<Vec<OsString>, CoreError> {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(Ok(s.to_owned())),
            Component::CurDir => None,
            _ => Some(Err(invalid("path is outside the project folder"))),
        })
        .collect()
}
pub(crate) fn root(path: &Path) -> Result<File, CoreError> {
    root_with_create(path, None)
}
pub(crate) fn root_with_create(path: &Path, create: Option<u32>) -> Result<File, CoreError> {
    // The OS temp directory on macOS uses the system /var alias. Resolve only that
    // fixed platform alias; never canonicalize a caller-controlled component.
    #[cfg(target_os = "macos")]
    let path_buf = if let Ok(tail) = path.strip_prefix("/var") {
        Path::new("/private/var").join(tail)
    } else {
        path.to_path_buf()
    };
    #[cfg(target_os = "macos")]
    let path = path_buf.as_path();
    let mut dir =
        File::from(open("/", flags() | OFlag::O_DIRECTORY, Mode::empty()).map_err(failure)?);
    for part in parts(
        path.strip_prefix("/")
            .map_err(|_| invalid("root must be absolute"))?,
    )? {
        if let Some(mode) = create {
            match mkdirat(&dir, part.as_os_str(), Mode::from_bits_truncate(mode as _)) {
                Ok(()) | Err(Errno::EEXIST) => (),
                Err(e) => return Err(failure(e)),
            }
        }
        dir = File::from(
            openat(
                &dir,
                part.as_os_str(),
                flags() | OFlag::O_DIRECTORY,
                Mode::empty(),
            )
            .map_err(failure)?,
        );
    }
    Ok(dir)
}
pub(crate) fn directory(root: &File, rel: &Path, create: Option<u32>) -> Result<File, CoreError> {
    let mut dir = root.try_clone().map_err(internal)?;
    for part in parts(rel)? {
        if let Some(mode) = create {
            match mkdirat(&dir, part.as_os_str(), Mode::from_bits_truncate(mode as _)) {
                Ok(()) | Err(Errno::EEXIST) => (),
                Err(e) => return Err(failure(e)),
            }
        }
        let opened = openat(
            &dir,
            part.as_os_str(),
            flags() | OFlag::O_DIRECTORY,
            Mode::empty(),
        );
        dir = File::from(opened.map_err(|e| {
            // ENOTDIR from an ordinary file means the board's folder is gone.
            // A symlink component is always an invalid path, never "missing".
            if e == Errno::ENOTDIR
                && fstatat(&dir, part.as_os_str(), AtFlags::AT_SYMLINK_NOFOLLOW).is_ok_and(|st| {
                    (SFlag::from_bits_truncate(st.st_mode) & SFlag::S_IFMT) != SFlag::S_IFLNK
                })
            {
                err(Code::NotFound, "folder not found")
            } else {
                failure(e)
            }
        })?);
    }
    Ok(dir)
}
pub(crate) fn parent(
    root: &File,
    rel: &str,
    create: Option<u32>,
) -> Result<(File, OsString), CoreError> {
    if rel.is_empty()
        || rel.contains('\\')
        || rel.contains('\0')
        || rel.as_bytes().get(1) == Some(&b':')
    {
        return Err(invalid("invalid project path"));
    }
    let components = parts(Path::new(rel))?;
    let name = components
        .last()
        .ok_or_else(|| invalid("invalid project path"))?
        .clone();
    let parent: std::path::PathBuf = components[..components.len() - 1].iter().collect();
    Ok((directory(root, &parent, create)?, name))
}
pub(crate) fn read(root: &File, rel: &str) -> Result<File, CoreError> {
    let (dir, name) = parent(root, rel, None)?;
    openat(&dir, name.as_os_str(), flags(), Mode::empty())
        .map(File::from)
        .map_err(failure)
}
pub(crate) fn list(dir: &File) -> Result<Vec<(OsString, SFlag)>, CoreError> {
    let mut entries =
        Dir::openat(dir, ".", flags() | OFlag::O_DIRECTORY, Mode::empty()).map_err(failure)?;
    let mut out = Vec::new();
    for entry in entries.iter() {
        let entry = entry.map_err(failure)?;
        if entry.file_name().to_bytes() == b"." || entry.file_name().to_bytes() == b".." {
            continue;
        }
        use std::os::unix::ffi::OsStrExt;
        let name = std::ffi::OsStr::from_bytes(entry.file_name().to_bytes()).to_owned();
        let st = fstatat(dir, name.as_os_str(), AtFlags::AT_SYMLINK_NOFOLLOW).map_err(failure)?;
        out.push((name, SFlag::from_bits_truncate(st.st_mode) & SFlag::S_IFMT));
    }
    Ok(out)
}
pub(crate) fn write(
    root: &File,
    rel: &str,
    bytes: &[u8],
    mode: u32,
    create: Option<u32>,
    exclusive: bool,
) -> Result<(), CoreError> {
    let (dir, name) = parent(root, rel, create)?;
    if exclusive {
        let mut file = File::from(
            openat(
                &dir,
                name.as_os_str(),
                OFlag::O_WRONLY
                    | OFlag::O_CREAT
                    | OFlag::O_EXCL
                    | OFlag::O_NOFOLLOW
                    | OFlag::O_CLOEXEC,
                Mode::from_bits_truncate(mode as _),
            )
            .map_err(failure)?,
        );
        file.write_all(bytes).map_err(internal)?;
        return file.sync_all().map_err(internal);
    }
    let tmp = format!(".canvas-{:016x}.tmp", rand::random::<u64>());
    let result = (|| {
        let mut file = File::from(
            openat(
                &dir,
                tmp.as_str(),
                OFlag::O_WRONLY
                    | OFlag::O_CREAT
                    | OFlag::O_EXCL
                    | OFlag::O_NOFOLLOW
                    | OFlag::O_CLOEXEC,
                Mode::from_bits_truncate(0o600),
            )
            .map_err(failure)?,
        );
        file.write_all(bytes).map_err(internal)?;
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(mode))
            .map_err(internal)?;
        file.sync_all().map_err(internal)?;
        renameat(&dir, tmp.as_str(), &dir, name.as_os_str()).map_err(failure)?;
        dir.sync_all().map_err(internal)
    })();
    if result.is_err() {
        let _ = unlinkat(&dir, tmp.as_str(), UnlinkatFlags::NoRemoveDir);
    }
    result
}

/// Restore checks the existing destination without following it and retains its mode.
pub(crate) fn restore(root: &File, rel: &str, bytes: &[u8]) -> Result<(), CoreError> {
    let (dir, name) = parent(root, rel, None).map_err(|e| {
        if e.code == Code::NotFound {
            err(Code::NotFound, "the board's folder no longer exists")
        } else {
            e
        }
    })?;
    let mode = match fstatat(&dir, name.as_os_str(), AtFlags::AT_SYMLINK_NOFOLLOW) {
        Ok(st) if (SFlag::from_bits_truncate(st.st_mode) & SFlag::S_IFMT) == SFlag::S_IFREG => {
            // mode_t is u16 on macOS and u32 on Linux.
            #[allow(clippy::useless_conversion)]
            let mode = u32::from(st.st_mode) & 0o777;
            mode
        }
        Ok(_) => {
            return Err(invalid(
                "board file must be a regular file inside the project",
            ));
        }
        Err(Errno::ENOENT) => 0o644,
        Err(e) => return Err(failure(e)),
    };
    // Use the already-held parent, including across a parent-name swap.
    write(
        &dir,
        name.to_str()
            .ok_or_else(|| invalid("invalid project path"))?,
        bytes,
        mode,
        None,
        false,
    )
}
