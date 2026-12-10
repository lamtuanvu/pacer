use std::{
    fs,
    io::{self, Write},
    path::Path,
};

pub(crate) fn private_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(not(unix))]
    fs::create_dir_all(path)?;
    Ok(())
}

pub(crate) fn append(path: &Path, bytes: &[u8]) -> io::Result<()> {
    append_private(path, bytes)
}

pub(crate) fn append_publication(path: &Path, bytes: &[u8]) -> io::Result<()> {
    append_private(path, bytes)
}

fn append_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path.parent().unwrap_or(Path::new("."));
    private_dir(parent)?;
    let mut options = fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(bytes)
}

pub(crate) fn atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    atomic_private(path, bytes, false)
}

pub(crate) fn atomic_publication(path: &Path, bytes: &[u8]) -> io::Result<()> {
    atomic_private(path, bytes, false)
}

/// An atomic replace that survives power loss: the new file is fsynced before
/// the rename and its directory after it, so the name never points at
/// unwritten bytes and the rename itself is on disk when this returns.
pub(crate) fn atomic_durable(path: &Path, bytes: &[u8]) -> io::Result<()> {
    atomic_private(path, bytes, true)?;
    fs::File::open(path.parent().unwrap_or(Path::new(".")))?.sync_all()
}

fn atomic_private(path: &Path, bytes: &[u8], durable: bool) -> io::Result<()> {
    let parent = path.parent().unwrap_or(Path::new("."));
    private_dir(parent)?;
    let tmp = path.with_file_name(format!(
        "{}.{}.{}.tmp",
        path.file_name().unwrap_or_default().to_string_lossy(),
        std::process::id(),
        rand::random::<u64>()
    ));
    let mut options = fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    let result = (|| {
        file.write_all(bytes)?;
        if durable {
            file.sync_all()?;
        }
        drop(file);
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

pub(crate) fn json_bytes(value: &serde_json::Value) -> io::Result<Vec<u8>> {
    serde_json::to_vec(value).map_err(io::Error::other)
}

pub(crate) fn js_number(value: f64) -> serde_json::Value {
    if value.is_finite()
        && value.fract() == 0.0
        && value >= i64::MIN as f64
        && value < i64::MAX as f64
    {
        serde_json::Value::from(value as i64)
    } else {
        serde_json::json!(value)
    }
}
