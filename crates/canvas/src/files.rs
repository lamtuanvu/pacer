//! Realpath jail, no-follow capped reads and durable private writes.
use crate::{err, internal, invalid};
use pacer_foundation::api::{Code, CoreError};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Component, Path, PathBuf},
};
pub const BOARD_LIMIT: usize = 5 * 1024 * 1024;
pub const ASSET_LIMIT: usize = 64 * 1024 * 1024;
pub fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
pub fn mkdir(path: &Path) -> Result<(), CoreError> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(internal)
}
pub fn ancestor(path: &Path) -> Result<PathBuf, CoreError> {
    match path.canonicalize() {
        Ok(real) => Ok(real),
        Err(_) if fs::symlink_metadata(path).is_ok() => Err(invalid("path cannot be resolved")),
        Err(_) => {
            let parent = path
                .parent()
                .ok_or_else(|| invalid("path cannot be resolved"))?;
            let name = path
                .file_name()
                .ok_or_else(|| invalid("path cannot be resolved"))?;
            Ok(ancestor(parent)?.join(name))
        }
    }
}
pub fn resolve(root: &Path, rel: &str) -> Result<PathBuf, CoreError> {
    if rel.is_empty()
        || rel.contains('\0')
        || rel.starts_with('\\')
        || rel.as_bytes().get(1) == Some(&b':')
        || rel.split(['/', '\\']).any(|s| s == "..")
        || Path::new(rel).components().any(|c| {
            matches!(
                c,
                Component::RootDir | Component::ParentDir | Component::Prefix(_)
            )
        })
    {
        return Err(invalid("path is outside the project folder"));
    }
    let root = root
        .canonicalize()
        .map_err(|_| err(Code::NotFound, "project folder not found"))?;
    let real = ancestor(&root.join(rel))?;
    if !real.starts_with(&root) {
        return Err(invalid("path is outside the project folder"));
    }
    Ok(real)
}
pub fn read_path(path: &Path, limit: usize) -> Result<Vec<u8>, CoreError> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                err(Code::NotFound, "file not found")
            } else {
                invalid("file must be a regular file inside the project")
            }
        })?;
    let meta = file.metadata().map_err(internal)?;
    if !meta.is_file() || meta.nlink() > 1 {
        return Err(invalid("file must be regular and have only one hard link"));
    }
    if meta.len() > limit as u64 {
        return Err(err(Code::TooLarge, "file exceeds byte limit"));
    }
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(internal)?;
    if bytes.len() > limit {
        return Err(err(Code::TooLarge, "file exceeds byte limit"));
    }
    Ok(bytes)
}
pub fn read(root: &Path, rel: &str, limit: usize) -> Result<Vec<u8>, CoreError> {
    read_path(&resolve(root, rel)?, limit)
}
pub fn atomic(dest: &Path, bytes: &[u8]) -> Result<(), CoreError> {
    let parent = dest
        .parent()
        .ok_or_else(|| invalid("missing parent folder"))?;
    mkdir(parent)?;
    let tmp = parent.join(format!(".canvas-{:016x}.tmp", rand::random::<u64>()));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(internal)?;
        file.write_all(bytes).map_err(internal)?;
        file.sync_all().map_err(internal)?;
        drop(file);
        fs::rename(&tmp, dest).map_err(internal)?;
        File::open(parent)
            .and_then(|f| f.sync_all())
            .map_err(internal)
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}
pub fn index(root: &Path) -> Result<serde_json::Value, CoreError> {
    crate::schema::parse(&read(root, "canvas.json", BOARD_LIMIT)?)
}
pub fn write_index(root: &Path, value: &serde_json::Value) -> Result<String, CoreError> {
    let mut bytes = serde_json::to_vec_pretty(value).map_err(internal)?;
    bytes.push(b'\n');
    atomic(&root.join("canvas.json"), &bytes)?;
    Ok(hash(&bytes))
}

/// Export preflights all sources through the jail.
pub fn export(
    ctx: &pacer_foundation::Ctx,
    id: &str,
    root: &Path,
    out: &Path,
    task: Option<&str>,
) -> Result<serde_json::Value, CoreError> {
    use serde_json::json;
    let root = root.canonicalize().map_err(internal)?;
    let out = ancestor(out)?;
    if out.starts_with(&root) {
        return Err(invalid("export target must be outside the project"));
    }
    if out.exists() && (!out.is_dir() || fs::read_dir(&out).map_err(internal)?.next().is_some()) {
        return Err(err(Code::Conflict, "export target must be empty"));
    }
    let index = index(&root)?;
    if fs::symlink_metadata(root.join("comments.json")).is_ok() {
        return Err(err(
            Code::Conflict,
            "project already contains comments.json",
        ));
    }
    let mut paths = std::collections::BTreeMap::new();
    paths.insert("canvas.json".to_owned(), BOARD_LIMIT);
    for board in index["boards"].as_array().into_iter().flatten() {
        paths.insert(
            board["file"].as_str().unwrap_or_default().to_owned(),
            BOARD_LIMIT,
        );
    }
    let assets = index["assets"].as_str().unwrap_or("system");
    fn walk(
        root: &Path,
        rel: &str,
        paths: &mut std::collections::BTreeMap<String, usize>,
        seen: &mut std::collections::HashSet<PathBuf>,
    ) -> Result<(), CoreError> {
        let path = resolve(root, rel)?;
        if !path.exists() {
            return Ok(());
        }
        if path.is_dir() {
            if !seen.insert(path.clone()) {
                return Err(invalid("asset directory cycle"));
            }
            for entry in fs::read_dir(path).map_err(internal)? {
                let entry = entry.map_err(internal)?;
                let next = format!("{rel}/{}", entry.file_name().to_string_lossy());
                if entry.file_type().map_err(internal)?.is_symlink() {
                    continue;
                }
                walk(root, &next, paths, seen)?;
            }
        } else if path.is_file() {
            paths.entry(rel.to_owned()).or_insert(ASSET_LIMIT);
        }
        if paths.len() > 10_000 {
            return Err(err(Code::TooLarge, "export exceeds 10000 files"));
        }
        Ok(())
    }
    if resolve(&root, assets).is_ok() {
        walk(&root, assets, &mut paths, &mut Default::default())?;
    }
    // Validate before creating the output. Re-read when copying, keeping memory bounded.
    paths.retain(|rel, _| fs::symlink_metadata(root.join(rel)).is_ok());
    for (rel, limit) in &paths {
        read(&root, rel, *limit)?;
    }
    DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(&out)
        .map_err(internal)?;
    if out.canonicalize().map_err(internal)? != out || out.starts_with(&root) {
        return Err(err(Code::Conflict, "export target changed"));
    }
    crate::project::allowed(ctx, &out)?;
    if fs::read_dir(&out).map_err(internal)?.next().is_some() {
        return Err(err(Code::Conflict, "export target must be empty"));
    }
    fn create(out: &Path, rel: &str, bytes: &[u8], mode: u32) -> Result<(), CoreError> {
        if out.canonicalize().map_err(internal)? != out {
            return Err(err(Code::Conflict, "export target changed"));
        }
        let dest = out.join(rel);
        let parent = dest
            .parent()
            .ok_or_else(|| invalid("invalid export path"))?;
        let mut dir = out.to_path_buf();
        for part in parent.strip_prefix(out).map_err(internal)?.components() {
            dir.push(part);
            if !dir.exists() {
                DirBuilder::new()
                    .mode(0o755)
                    .create(&dir)
                    .map_err(internal)?;
            }
            if dir.canonicalize().map_err(internal)? != dir {
                return Err(err(Code::Conflict, "export directory changed"));
            }
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(libc::O_NOFOLLOW)
            .mode(mode)
            .open(dest)
            .map_err(internal)?;
        file.write_all(bytes).map_err(internal)?;
        file.sync_all().map_err(internal)
    }
    for (rel, limit) in &paths {
        let bytes = read(&root, rel, *limit)?;
        create(&out, rel, &bytes, 0o644)?;
    }
    // C3 owns comment export. Existing sent comments are projected from the shared tables.
    let db = crate::store::db(ctx)?;
    let comments = export_comments(&db, id, task, crate::project::person(ctx))?;
    let mut bytes = serde_json::to_vec_pretty(&comments).map_err(internal)?;
    bytes.push(b'\n');
    create(&out, "comments.json", &bytes, 0o600)?;
    Ok(json!({"out":out,"files":paths.len()+1}))
}
fn export_comments(
    db: &rusqlite::Connection,
    id: &str,
    task: Option<&str>,
    person: bool,
) -> Result<serde_json::Value, CoreError> {
    use serde_json::{Value, json};
    fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
        let mut value = json!({});
        for i in 0..r.as_ref().column_count() {
            use rusqlite::types::ValueRef;
            let v = match r.get_ref(i)? {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(n) => json!(n),
                ValueRef::Real(n) => json!(n),
                ValueRef::Text(t) => json!(String::from_utf8_lossy(t)),
                ValueRef::Blob(_) => Value::Null,
            };
            value[r.as_ref().column_name(i)?] = v;
        }
        Ok(value)
    }
    let exists = db
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='canvas_threads'",
            [],
            |_| Ok(()),
        )
        .is_ok();
    let mut threads = Vec::new();
    if exists {
        let mut st = db
            .prepare("SELECT * FROM canvas_threads WHERE project_id=? ORDER BY created_at,id")
            .map_err(internal)?;
        for raw in st.query_map([id], row).map_err(internal)? {
            let raw = raw.map_err(internal)?;
            let tid = raw["id"].as_str().unwrap_or_default();
            let anchor: Value = serde_json::from_str(raw["anchor"].as_str().unwrap_or_default())
                .map_err(internal)?;
            if !crate::project::visible(task, anchor["view"].as_str().unwrap_or_default()) {
                continue;
            }
            let mut st = db
                .prepare("SELECT * FROM canvas_comments WHERE thread_id=? ORDER BY seq")
                .map_err(internal)?;
            let mut comments = Vec::new();
            let mut removed = false;
            for c in st.query_map([tid], row).map_err(internal)? {
                let c = c.map_err(internal)?;
                if c["author"] == "human" && c["sent"] != 1 && !person {
                    removed = true;
                    continue;
                }
                let mut comment = json!({"id":c["id"],"threadId":tid,"author":c["author"],"text":c["text"],"at":c["at"]});
                if !c["revision"].is_null() {
                    comment["revision"] = c["revision"].clone();
                }
                if c["author"] == "human" && c["delivered"] != 1 {
                    comment[if c["sent"] == 1 {
                        "undelivered"
                    } else {
                        "unsent"
                    }] = true.into();
                }
                comments.push(comment);
            }
            if removed && !comments.iter().any(|c| c["author"] == "human") {
                continue;
            }
            let mut thread = json!({"id":tid,"projectId":id,"anchor":anchor,"state":raw["state"],"delivery":raw["delivery"],"rev":raw["rev"],"createdAt":raw["created_at"],"updatedAt":raw["updated_at"],"comments":comments});
            for (from, to) in [
                ("addressed_by", "addressedBy"),
                ("addressed_revision", "addressedRevision"),
                ("sent_to", "sentTo"),
            ] {
                if !raw[from].is_null() {
                    thread[to] = raw[from].clone();
                }
            }
            threads.push(thread);
        }
    }
    Ok(json!({"version":1,"project":id,"threads":threads}))
}
