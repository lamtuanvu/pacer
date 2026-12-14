//! Descriptor-relative jail, no-follow capped reads and durable private writes.
use crate::{err, internal, invalid};
use pacer_foundation::api::{Code, CoreError};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::Read,
    os::unix::fs::MetadataExt,
    path::{Component, Path, PathBuf},
};
pub const BOARD_LIMIT: usize = 5 * 1024 * 1024;
pub const ASSET_LIMIT: usize = 64 * 1024 * 1024;
pub fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
pub fn mkdir(path: &Path) -> Result<(), CoreError> {
    crate::jail::root_with_create(path, Some(0o700)).map(|_| ())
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
    let parent = path
        .parent()
        .ok_or_else(|| invalid("missing parent folder"))?;
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| invalid("invalid file path"))?;
    read_file(crate::jail::read(&crate::jail::root(parent)?, name)?, limit)
}

pub(crate) fn read_file(file: File, limit: usize) -> Result<Vec<u8>, CoreError> {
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
    read_file(crate::jail::read(&crate::jail::root(root)?, rel)?, limit)
}
pub fn atomic(dest: &Path, bytes: &[u8]) -> Result<(), CoreError> {
    let parent = dest
        .parent()
        .ok_or_else(|| invalid("missing parent folder"))?;
    let name = dest
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| invalid("invalid file path"))?;
    crate::jail::write(
        &crate::jail::root_with_create(parent, Some(0o700))?,
        name,
        bytes,
        0o600,
        None,
        false,
    )
}

pub fn index(root: &Path) -> Result<serde_json::Value, CoreError> {
    crate::schema::parse(&read(root, "canvas.json", BOARD_LIMIT)?)
}
pub fn write_index(root: &Path, value: &serde_json::Value) -> Result<String, CoreError> {
    let mut bytes = serde_json::to_vec_pretty(value).map_err(internal)?;
    bytes.push(b'\n');
    crate::jail::write(
        &crate::jail::root_with_create(root, Some(0o700))?,
        "canvas.json",
        &bytes,
        0o600,
        None,
        false,
    )?;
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
    export_prepared(ctx, id, root, out, task, |_| {})
}
/// The callback marks the mkdir/recheck boundary for deterministic race regressions.
pub(crate) fn export_prepared(
    ctx: &pacer_foundation::Ctx,
    id: &str,
    root: &Path,
    out: &Path,
    task: Option<&str>,
    prepared: impl FnOnce(&Path),
) -> Result<serde_json::Value, CoreError> {
    use serde_json::json;
    let root = root.to_path_buf();
    crate::jail::root(&root)?;
    let out = ancestor(out)?;
    if out.starts_with(&root) {
        return Err(invalid("export target must be outside the project"));
    }
    if out.exists() && (!out.is_dir() || !crate::jail::list(&crate::jail::root(&out)?)?.is_empty())
    {
        return Err(err(Code::Conflict, "export target must be empty"));
    }
    let index = index(&root)?;
    if crate::jail::list(&crate::jail::root(&root)?)?
        .iter()
        .any(|(name, _)| name == "comments.json")
    {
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
        use nix::sys::stat::SFlag;
        let anchor = crate::jail::root(root)?;
        let dir = match crate::jail::directory(&anchor, Path::new(rel), None) {
            Ok(dir) => dir,
            Err(e) if e.code == Code::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        if !seen.insert(root.join(rel)) {
            return Err(invalid("asset directory cycle"));
        }
        for (name, kind) in crate::jail::list(&dir)? {
            let next = format!("{rel}/{}", name.to_string_lossy());
            if kind == SFlag::S_IFDIR {
                walk(root, &next, paths, seen)?;
            } else if kind == SFlag::S_IFREG {
                paths.entry(next).or_insert(ASSET_LIMIT);
            }
        }
        if paths.len() > 10_000 {
            return Err(err(Code::TooLarge, "export is limited to 10000 files"));
        }
        Ok(())
    }
    if resolve(&root, assets).is_ok() {
        walk(&root, assets, &mut paths, &mut Default::default())?;
    }
    if paths.len() > 10_000 {
        return Err(err(Code::TooLarge, "export is limited to 10000 files"));
    }
    // Validate before creating the output. Re-read when copying, keeping memory bounded.
    let source = crate::jail::root(&root)?;
    paths.retain(|rel, _| match crate::jail::read(&source, rel) {
        Err(e) => e.code != Code::NotFound,
        Ok(_) => true,
    });
    for (rel, limit) in &paths {
        read(&root, rel, *limit)?;
    }
    let target = crate::jail::root_with_create(&out, Some(0o755))?;
    prepared(&out);
    if out.canonicalize().map_err(internal)? != out || out.starts_with(&root) {
        return Err(err(Code::Conflict, "export target changed"));
    }
    crate::project::allowed(ctx, &out)?;
    if !crate::jail::list(&crate::jail::root(&out)?)?.is_empty() {
        return Err(err(Code::Conflict, "export target must be empty"));
    }
    fn create(
        out: &Path,
        target: &File,
        rel: &str,
        bytes: &[u8],
        mode: u32,
    ) -> Result<(), CoreError> {
        let opened = crate::jail::root(out)?;
        let expected = target.metadata().map_err(internal)?;
        let current = opened.metadata().map_err(internal)?;
        if (expected.dev(), expected.ino()) != (current.dev(), current.ino()) {
            return Err(err(Code::Conflict, "export target changed"));
        }
        crate::jail::write(target, rel, bytes, mode, Some(0o755), true)
    }

    for (rel, limit) in &paths {
        let bytes = read(&root, rel, *limit)?;
        create(&out, &target, rel, &bytes, 0o644)?;
    }
    // C3 owns comment export. Existing sent comments are projected from the shared tables.
    let db = crate::store::db(ctx)?;
    let comments = export_comments(ctx, &db, id, task, crate::project::person(ctx))?;
    let mut bytes = serde_json::to_vec_pretty(&comments).map_err(internal)?;
    bytes.push(b'\n');
    create(&out, &target, "comments.json", &bytes, 0o600)?;
    Ok(json!({"out":out,"files":paths.len()+1}))
}
fn export_comments(
    ctx: &pacer_foundation::Ctx,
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
            .prepare("SELECT * FROM canvas_threads WHERE project_id=? ORDER BY rowid")
            .map_err(internal)?;
        for raw in st.query_map([id], row).map_err(internal)? {
            let raw = raw.map_err(internal)?;
            let tid = raw["id"].as_str().unwrap_or_default();
            let anchor: Value = serde_json::from_str(raw["anchor"].as_str().unwrap_or_default())
                .map_err(internal)?;
            let mut visible =
                crate::project::visible(task, anchor["view"].as_str().unwrap_or_default());
            if !visible {
                let access = crate::comment_ops::Access {
                    view: String::new(),
                    task: task.map(str::to_owned),
                };
                visible =
                    crate::comment_ops::sent_to(ctx, &access, &json!({"sentTo":raw["sent_to"]}))?;
                if !visible && db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='canvas_attachments')",[],|r|r.get::<_,bool>(0)).map_err(internal)? {
                    visible=db.query_row("SELECT EXISTS(SELECT 1 FROM canvas_attachments WHERE project_id=? AND view=? AND task_id=?)",rusqlite::params![id,anchor["view"].as_str(),task],|r|r.get(0)).map_err(internal)?;
                }
            }
            if !visible {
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
