use crate::task::{
    StoreError, TaskFilter, TaskStore, archive_month, is_task_id, private_dir, retention_eligible,
    revision,
};
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use pacer_foundation::{
    Ctx,
    lock::{LockError, LockOptions, with_lock},
};
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

type Result<T> = std::result::Result<T, StoreError>;

#[derive(Debug, Default)]
pub struct PruneResult {
    pub dry_run: bool,
    pub tasks: Vec<PrunedTask>,
    pub bytes_saved: i64,
    pub working_set_bytes: u64,
}

#[derive(Debug)]
pub struct PrunedTask {
    pub id: String,
    pub archive_path: PathBuf,
    pub files: Vec<PathBuf>,
    pub bytes: u64,
    pub bytes_saved: i64,
}

/// Run artifacts retention moves. The task's own JSON copy (`<id>.json`) is not
/// one: imported JSON is never written, renamed or deleted (design §3.3, A5).
fn artifact_name(id: &str, name: &str) -> bool {
    name.starts_with(&format!("{id}."))
        && name != format!("{id}.json")
        && [".log", ".md", ".bundle", ".json"]
            .iter()
            .any(|ext| name.ends_with(ext))
}

fn artifacts(dir: &Path, id: &str, archived: bool) -> Result<Vec<String>> {
    let mut names = Vec::new();
    // A home created after the JSON import ends may have no `tasks/` at all.
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(names),
        Err(e) => return Err(e.into()),
    };
    for entry in entries {
        let name = entry?.file_name().to_string_lossy().into_owned();
        let base = if archived {
            name.strip_suffix(".gz").unwrap_or(&name)
        } else {
            &name
        };
        if artifact_name(id, base) {
            names.push(name);
        }
    }
    Ok(names)
}

#[cfg(unix)]
fn signature(path: &Path) -> Result<(u64, u64, i64, i64)> {
    use std::os::unix::fs::MetadataExt;
    let m = fs::symlink_metadata(path)?;
    if !m.is_file() {
        return Err(StoreError::Conflict);
    }
    Ok((
        m.ino(),
        m.size(),
        m.mtime() * 1_000_000_000 + m.mtime_nsec(),
        m.ctime() * 1_000_000_000 + m.ctime_nsec(),
    ))
}

#[cfg(not(unix))]
fn signature(path: &Path) -> Result<(u64, u64, i64, i64)> {
    let m = fs::symlink_metadata(path)?;
    if !m.is_file() {
        return Err(StoreError::Conflict);
    }
    Ok((0, m.len(), 0, 0))
}

/// Which `staged` artifact names `archive` still lacks, or None when the
/// archive holds anything else. Every name already there must have the content
/// of its source in `task_dir` (`.log.gz` compared decompressed). Two
/// leftovers are adopted:
/// - an archive that keeps the task's archived `<id>.json` (A5) and any subset
///   of the names: a fresh prune into it, or one that crashed part-way through
///   its per-file moves;
/// - an archive with exactly the names: a prune whose SQL commit failed after
///   the archive was in place.
fn archive_missing(
    archive: &Path,
    id: &str,
    task_dir: &Path,
    staged: &[std::ffi::OsString],
) -> Result<Option<Vec<std::ffi::OsString>>> {
    let json = std::ffi::OsString::from(format!("{id}.json"));
    let mut present = fs::read_dir(archive)?
        .map(|entry| entry.map(|e| e.file_name()))
        .collect::<std::io::Result<Vec<_>>>()?;
    let keeps_json = present.contains(&json);
    present.retain(|name| *name != json);
    if !present.iter().all(|name| staged.contains(name)) {
        return Ok(None);
    }
    let missing: Vec<_> = staged
        .iter()
        .filter(|name| !present.contains(name))
        .cloned()
        .collect();
    if !keeps_json && (present.is_empty() || !missing.is_empty()) {
        return Ok(None);
    }
    for name in &present {
        let text = name.to_string_lossy();
        let archived = archive.join(name);
        let (copy, source) = match text.strip_suffix(".gz") {
            Some(plain) => {
                let mut bytes = Vec::new();
                if GzDecoder::new(File::open(&archived)?)
                    .read_to_end(&mut bytes)
                    .is_err()
                {
                    return Ok(None);
                }
                (bytes, task_dir.join(plain))
            }
            None => (fs::read(&archived)?, task_dir.join(name)),
        };
        match fs::read(&source) {
            Ok(bytes) if bytes == copy => {}
            _ => return Ok(None),
        }
    }
    Ok(Some(missing))
}

/// Flushes a file or directory to stable storage.
fn sync_path(path: &Path) -> Result<()> {
    File::open(path)?.sync_all()?;
    Ok(())
}

fn exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn stage(parent: &Path, prefix: &str) -> Result<PathBuf> {
    for n in 0..64 {
        let candidate = parent.join(format!("{prefix}{}-{n}", std::process::id()));
        #[cfg(unix)]
        let created = {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().mode(0o700).create(&candidate)
        };
        #[cfg(not(unix))]
        let created = fs::create_dir(&candidate);
        match created {
            Ok(()) => {
                private_dir(&candidate)?;
                return Ok(candidate);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Err(StoreError::Collision)
}

fn copy_private(from: &Path, to: &Path) -> Result<u64> {
    let mut input = File::open(from)?;
    let mut output = create_private(to)?;
    let copied = io::copy(&mut input, &mut output)?;
    output.sync_all()?;
    Ok(copied)
}

fn create_private(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    Ok(options.open(path)?)
}

fn gzip(from: &Path, to: Option<&Path>) -> Result<u64> {
    let mut source = File::open(from)?;
    struct Counted {
        writer: Box<dyn Write>,
        bytes: u64,
    }
    impl Write for Counted {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let written = self.writer.write(bytes)?;
            self.bytes += written as u64;
            Ok(written)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.writer.flush()
        }
    }
    let writer: Box<dyn Write> = match to {
        Some(path) => Box::new(create_private(path)?),
        None => Box::new(io::sink()),
    };
    let mut encoder = GzEncoder::new(Counted { writer, bytes: 0 }, Compression::default());
    // Match createReadStream's 64 KiB chunks: zlib output can vary with the
    // size of each write even when the level and input bytes are identical.
    let mut chunk = [0u8; 64 * 1024];
    loop {
        let read = source.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        encoder.write_all(&chunk[..read])?;
    }
    let bytes = encoder.finish()?.bytes;
    if let Some(path) = to {
        sync_path(path)?;
    }
    Ok(bytes)
}

fn gunzip(from: &Path, to: &Path) -> Result<()> {
    let mut decoder = GzDecoder::new(File::open(from)?);
    let mut output = create_private(to)?;
    io::copy(&mut decoder, &mut output)?;
    output.sync_all()?;
    Ok(())
}

/// A task whose files are copied into a staging directory but not yet
/// committed. Dropping it removes the staging directory, so an abandoned or
/// failed commit never leaves a half-archived task: the task stays live.
struct StagedPrune {
    task: Value,
    names: Vec<String>,
    sigs: Vec<(String, (u64, u64, i64, i64))>,
    archive: PathBuf,
    dir: Option<PathBuf>,
    bytes: u64,
    archived_bytes: u64,
    days: i64,
}

impl Drop for StagedPrune {
    fn drop(&mut self) {
        if let Some(dir) = self.dir.take() {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

impl StagedPrune {
    fn entry(&self, home: &Path) -> Option<PrunedTask> {
        let id = self.task.get("id")?.as_str()?.to_owned();
        Some(PrunedTask {
            id,
            archive_path: self.archive.clone(),
            files: self
                .names
                .iter()
                .map(|n| home.join("tasks").join(n))
                .collect(),
            bytes: self.bytes,
            bytes_saved: self.bytes as i64 - self.archived_bytes as i64,
        })
    }
}

/// The stage step, outside the store writer: gzip/copy the run files into a
/// staging directory under the `task-<id>` lock. A task whose lock is busy is
/// in use and is skipped.
fn stage_prune(
    home: &Path,
    task: &Value,
    days: i64,
    dry_run: bool,
    now: f64,
) -> Result<Option<StagedPrune>> {
    let id = task
        .get("id")
        .and_then(Value::as_str)
        .ok_or(StoreError::InvalidRecord)?;
    let ctx = Ctx::with(home.into(), home.into(), Default::default(), now);
    let lock = LockOptions {
        timeout: Duration::ZERO,
        ..LockOptions::default()
    };
    match with_lock(&ctx, &format!("task-{id}"), lock, || -> Result<_> {
        let current = crate::owner::read_task(home, id)?;
        if !current
            .as_ref()
            .is_some_and(|c| revision(c) == revision(task) && retention_eligible(c, days, now))
        {
            return Ok(None);
        }
        let task_dir = home.join("tasks");
        let names = artifacts(&task_dir, id, false)?;
        let archive = archive_path(home, task)?;
        let mut staged = StagedPrune {
            task: task.clone(),
            names: Vec::new(),
            sigs: Vec::new(),
            archive,
            dir: None,
            bytes: 0,
            archived_bytes: 0,
            days,
        };
        if !dry_run {
            let parent = staged.archive.parent().ok_or(StoreError::InvalidRecord)?;
            private_dir(&home.join("archive"))?;
            private_dir(parent)?;
            staged.dir = Some(stage(parent, ".staging-")?);
        }
        for name in &names {
            let source = task_dir.join(name);
            let sig = signature(&source)?;
            staged.bytes += sig.1;
            staged.sigs.push((name.clone(), sig));
            if name.ends_with(".log") {
                let target = staged.dir.as_ref().map(|d| d.join(format!("{name}.gz")));
                staged.archived_bytes += gzip(&source, target.as_deref())?;
            } else {
                staged.archived_bytes += sig.1;
                if let Some(dir) = &staged.dir {
                    copy_private(&source, &dir.join(name))?;
                }
            }
        }
        staged.names = names;
        Ok(Some(staged))
    }) {
        Err(LockError::Timeout(_)) => Ok(None),
        Err(other) => Err(StoreError::Lock(other)),
        Ok(staged) => staged,
    }
}

/// Archives or restores one task at a time. `after_stage` runs between the
/// stage and the commit of each task (a seam for the interleaving tests).
type StageHook<'a> = &'a mut dyn FnMut(&str);

/// The daily archive. Stages each task outside the store writer, then commits
/// it in one short writer closure; `task-retention` is held throughout.
pub fn prune_at(home: &Path, days: i64, dry_run: bool, now: f64) -> Result<PruneResult> {
    prune_with(home, days, dry_run, now, &mut |_| {})
}

/// `prune_at` that leaves alone every task `held` names (a workflow review waits on it), checked
/// before staging and again before the commit.
pub fn prune_unless(
    home: &Path,
    days: i64,
    dry_run: bool,
    now: f64,
    held: &dyn Fn(&Value) -> bool,
) -> Result<PruneResult> {
    prune_held(home, days, dry_run, now, &mut |_| {}, held)
}

#[doc(hidden)]
pub fn prune_with(
    home: &Path,
    days: i64,
    dry_run: bool,
    now: f64,
    after_stage: StageHook<'_>,
) -> Result<PruneResult> {
    prune_held(home, days, dry_run, now, after_stage, &|_| false)
}

fn prune_held(
    home: &Path,
    days: i64,
    dry_run: bool,
    now: f64,
    after_stage: StageHook<'_>,
    held: &dyn Fn(&Value) -> bool,
) -> Result<PruneResult> {
    if !(0..=9_007_199_254_740_991).contains(&days) {
        return Err(StoreError::InvalidRecord);
    }
    let mut result = PruneResult {
        dry_run,
        ..Default::default()
    };
    if days == 0 {
        return Ok(result);
    }
    let ctx = Ctx::with(home.into(), home.into(), Default::default(), now);
    let lock = LockOptions {
        timeout: Duration::ZERO,
        stale: Duration::from_secs(86_400),
    };
    let started = std::time::SystemTime::now();
    with_lock(&ctx, "task-retention", lock, || {
        if !dry_run {
            sweep_leftovers(home, started);
        }
        let mut before: Option<String> = None;
        loop {
            let cursor = before.clone();
            let page = crate::owner::write(home, move |store| {
                store.list(&TaskFilter {
                    states: Some(&[
                        "done",
                        "partial",
                        "failed",
                        "limit",
                        "stopped",
                        "needs_input",
                    ]),
                    settled_before: Some(now - days as f64 * 86_400.0),
                    before: cursor.as_deref(),
                    limit: Some(25),
                    ..Default::default()
                })
            })?;
            if page.is_empty() {
                break;
            }
            for task in page {
                let id = task
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or(StoreError::InvalidRecord)?
                    .to_owned();
                before = Some(id.clone());
                if !retention_eligible(&task, days, now) || held(&task) {
                    continue;
                }
                let Some(mut staged) = stage_prune(home, &task, days, dry_run, now)? else {
                    continue;
                };
                after_stage(&id);
                // The second check judges the task as it is now, not as it was listed.
                let read_id = id.clone();
                let Some(fresh) = crate::owner::write(home, move |store| store.read(&read_id))?
                else {
                    continue;
                };
                if held(&fresh) {
                    continue;
                }
                if !dry_run {
                    let committed = crate::owner::write(home, move |store| {
                        let done = store.commit_prune(&mut staged, now)?;
                        Ok(done.then_some(staged))
                    })?;
                    let Some(done) = committed else { continue };
                    staged = done;
                }
                if let Some(entry) = staged.entry(home) {
                    result.bytes_saved += entry.bytes_saved;
                    result.working_set_bytes += entry.bytes;
                    result.tasks.push(entry);
                }
            }
        }
        Ok(result)
    })
    .map_err(retention_lock_error)?
}

/// Removes the `.staging-*` and `.restore-*` directories an earlier run left behind. Called under
/// `task-retention`, which every stage and restore also holds, so none of them is in use; one
/// modified after `started` is left alone. Best effort, and nothing else is touched.
fn sweep_leftovers(home: &Path, started: std::time::SystemTime) {
    let sweep = |dir: &Path, prefix: &str| {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            let stale = path
                .symlink_metadata()
                .ok()
                .filter(|m| m.is_dir())
                .and_then(|m| m.modified().ok())
                .is_some_and(|at| at <= started);
            if stale && entry.file_name().to_string_lossy().starts_with(prefix) {
                let _ = fs::remove_dir_all(path);
            }
        }
    };
    sweep(&home.join("tasks"), ".restore-");
    for month in fs::read_dir(home.join("archive"))
        .into_iter()
        .flatten()
        .flatten()
    {
        if month.path().symlink_metadata().is_ok_and(|m| m.is_dir()) {
            sweep(&month.path(), ".staging-");
        }
    }
}

fn archive_path(home: &Path, task: &Value) -> Result<PathBuf> {
    let id = task
        .get("id")
        .and_then(Value::as_str)
        .ok_or(StoreError::InvalidRecord)?;
    let created = task
        .get("createdAt")
        .and_then(Value::as_f64)
        .ok_or(StoreError::InvalidRecord)?;
    Ok(home.join("archive").join(archive_month(created)?).join(id))
}

/// The files of a task being restored, gunzipped into a staging directory.
struct StagedRestore {
    task: Value,
    names: Vec<String>,
    sigs: Vec<(String, (u64, u64, i64, i64))>,
    files: Vec<String>,
    archive: PathBuf,
    dir: PathBuf,
}

impl Drop for StagedRestore {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// Restores an archived task: stage outside the writer, commit inside it.
pub fn restore_at(home: &Path, id: &str, now: f64) -> Result<Value> {
    if !is_task_id(id) {
        return Err(StoreError::UnknownTask(id.into()));
    }
    let ctx = Ctx::with(home.into(), home.into(), Default::default(), now);
    let lock = LockOptions {
        timeout: Duration::ZERO,
        stale: Duration::from_secs(86_400),
    };
    with_lock(&ctx, "task-retention", lock, || -> Result<Value> {
        let task =
            crate::owner::read_task(home, id)?.ok_or_else(|| StoreError::UnknownTask(id.into()))?;
        if !crate::task::truthy(task.get("archived")) {
            return Ok(task);
        }
        let archive = archive_path(home, &task)?;
        let names = artifacts(&archive, id, true)?;
        let task_dir = home.join("tasks");
        private_dir(&task_dir)?;
        let mut staged = StagedRestore {
            task,
            names,
            sigs: Vec::new(),
            files: Vec::new(),
            archive,
            dir: stage(&task_dir, ".restore-")?,
        };
        for name in &staged.names {
            let from = staged.archive.join(name);
            staged.sigs.push((name.clone(), signature(&from)?));
            let target_name = name.strip_suffix(".gz").unwrap_or(name);
            let target = staged.dir.join(target_name);
            if name.ends_with(".log.gz") {
                gunzip(&from, &target)?;
            } else {
                copy_private(&from, &target)?;
            }
            staged.files.push(target_name.to_owned());
        }
        let id = id.to_owned();
        crate::owner::write(home, move |store| store.commit_restore(&id, &staged, now))
    })
    .map_err(retention_lock_error)?
}

impl TaskStore {
    /// Convenience for callers that are not inside the writer: the full
    /// stage-and-commit archive, the commit running through the owner.
    pub fn prune(&mut self, days: i64, dry_run: bool, now: f64) -> Result<PruneResult> {
        prune_at(self.home(), days, dry_run, now)
    }

    /// See [`TaskStore::prune`].
    pub fn restore(&mut self, id: &str, now: f64) -> Result<Value> {
        restore_at(self.home(), id, now)
    }

    /// The commit step, inside the writer: recheck the task under its lock,
    /// move the staged copy into place, mark the task archived and unlink the
    /// sources. `false` means the task changed since staging; nothing moved
    /// and the staging directory is discarded with `staged`.
    fn commit_prune(&mut self, staged: &mut StagedPrune, now: f64) -> Result<bool> {
        let id = staged
            .task
            .get("id")
            .and_then(Value::as_str)
            .ok_or(StoreError::InvalidRecord)?
            .to_owned();
        let task_dir = self.home().join("tasks");
        let ctx = Ctx::with(
            self.home().into(),
            self.home().into(),
            Default::default(),
            now,
        );
        with_lock(
            &ctx,
            &format!("task-{id}"),
            LockOptions::default(),
            || -> Result<bool> {
                let Some(current) = self.read(&id)? else {
                    return Ok(false);
                };
                if revision(&current) != revision(&staged.task)
                    || !retention_eligible(&current, staged.days, now)
                {
                    return Ok(false);
                }
                for (name, expected) in &staged.sigs {
                    if signature(&task_dir.join(name))? != *expected {
                        return Err(StoreError::Conflict);
                    }
                }
                let archive = staged.archive.clone();
                let dir = staged.dir.clone().ok_or(StoreError::InvalidRecord)?;
                if exists(&archive)? {
                    let moved = fs::read_dir(&dir)?
                        .map(|entry| entry.map(|e| e.file_name()))
                        .collect::<std::io::Result<Vec<_>>>()?;
                    // Anything but the archived JSON and earlier copies of
                    // these very files is a conflict.
                    let Some(missing) = archive_missing(&archive, &id, &task_dir, &moved)? else {
                        return Err(StoreError::Conflict);
                    };
                    for name in &missing {
                        fs::rename(dir.join(name), archive.join(name))?;
                    }
                } else {
                    fs::rename(&dir, &archive)?;
                    staged.dir = None;
                }
                // The archive must survive a power loss before any source is
                // unlinked.
                sync_path(&archive)?;
                sync_path(archive.parent().ok_or(StoreError::InvalidRecord)?)?;
                let path = archive.to_string_lossy().into_owned();
                self.update_locked(
                    &id,
                    revision(&staged.task).ok_or(StoreError::InvalidRecord)?,
                    now,
                    |t| {
                        t["archived"] = json!(true);
                        t["archivePath"] = json!(path);
                    },
                )?;
                for name in &staged.names {
                    fs::remove_file(task_dir.join(name))?;
                }
                Ok(true)
            },
        )?
    }

    /// The commit step of a restore, inside the writer.
    fn commit_restore(&mut self, id: &str, staged: &StagedRestore, now: f64) -> Result<Value> {
        let task_dir = self.home().join("tasks");
        let ctx = Ctx::with(
            self.home().into(),
            self.home().into(),
            Default::default(),
            now,
        );
        with_lock(
            &ctx,
            &format!("task-{id}"),
            LockOptions::default(),
            || -> Result<Value> {
                if self.read(id)?.and_then(|v| revision(&v)) != revision(&staged.task) {
                    return Err(StoreError::Conflict);
                }
                for (name, expected) in &staged.sigs {
                    if signature(&staged.archive.join(name))? != *expected {
                        return Err(StoreError::Conflict);
                    }
                }
                // A file already in place with the same bytes was put there by
                // a restore whose SQL commit failed: keep it and retry the
                // commit. Different bytes are a conflict.
                let mut placed = Vec::new();
                for name in &staged.files {
                    let target = task_dir.join(name);
                    if exists(&target)? {
                        if fs::read(&target)? != fs::read(staged.dir.join(name))? {
                            return Err(StoreError::Conflict);
                        }
                        placed.push(name);
                    }
                }
                for name in staged.files.iter().filter(|name| !placed.contains(name)) {
                    fs::rename(staged.dir.join(name), task_dir.join(name))?;
                }
                // The restored files must survive a power loss before the
                // archive copies are unlinked.
                sync_path(&task_dir)?;
                let restored = self.update_locked(
                    id,
                    revision(&staged.task).ok_or(StoreError::InvalidRecord)?,
                    now,
                    |t| {
                        if let Some(obj) = t.as_object_mut() {
                            obj.remove("archived");
                            obj.remove("archivePath");
                        }
                    },
                )?;
                for name in &staged.names {
                    fs::remove_file(staged.archive.join(name))?;
                }
                if fs::read_dir(&staged.archive)?.next().is_none() {
                    fs::remove_dir(&staged.archive)?;
                }
                Ok(restored)
            },
        )?
    }
}

fn retention_lock_error(error: LockError) -> StoreError {
    match error {
        // Match the TypeScript CoreError message/hint contract for an active retention lock.
        LockError::Timeout(_) => StoreError::Admission("task retention is already running".into()),
        other => StoreError::Lock(other),
    }
}
