//! Layout identity includes board bytes and the stat identity of shared files.
use crate::{err, files, invalid, store};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs, os::unix::fs::MetadataExt, path::Path};

fn walk(
    dir: &std::fs::File,
    rel: &str,
    digest: &mut Sha256,
    count: &mut usize,
) -> Result<(), CoreError> {
    let Ok(mut entries) = crate::jail::list(dir) else {
        return Ok(());
    };
    entries.sort_by_key(|(name, _)| name.to_string_lossy().encode_utf16().collect::<Vec<_>>());
    for (entry, kind) in entries {
        let Some(part) = entry.to_str() else {
            continue;
        };
        let name = format!("{rel}/{part}");
        if kind == nix::sys::stat::SFlag::S_IFDIR {
            if let Ok(child) = crate::jail::directory(dir, Path::new(part), None) {
                walk(&child, &name, digest, count)?;
            }
        } else if kind == nix::sys::stat::SFlag::S_IFREG {
            let Ok(file) = crate::jail::read(dir, part) else {
                continue;
            };
            let Ok(m) = file.metadata() else {
                continue;
            };
            if !m.is_file() {
                continue;
            }
            *count += 1;
            if *count > 10_000 {
                return Err(err(
                    Code::TooLarge,
                    "a board render is limited to projects with 10000 shared files",
                ));
            }
            let mt = i128::from(m.mtime()) * 1_000_000_000 + i128::from(m.mtime_nsec());
            let ct = i128::from(m.ctime()) * 1_000_000_000 + i128::from(m.ctime_nsec());
            digest.update(pacer_js_json::stringify(&json!([
                name,
                m.ino().to_string(),
                m.len().to_string(),
                mt.to_string(),
                ct.to_string()
            ])));
        }
    }
    Ok(())
}
pub fn content_key(
    ctx: &Ctx,
    id: &str,
    view: &str,
    root: &Path,
    file: &str,
    hash: &str,
) -> Result<String, CoreError> {
    let db = store::db(ctx)?;
    let index = files::index(root)
        .ok()
        .or_else(|| store::cached_index(&db, id, view))
        .unwrap_or(Value::Null);
    let asset = index["assets"].as_str().unwrap_or("system");
    let dirs = if asset == "system" {
        vec![asset]
    } else {
        vec![asset, "system"]
    };
    let mut digest = Sha256::new();
    let mut n = 0;
    for dir in dirs {
        let raw = dir.replace('\\', "/");
        let mut parts = vec![];
        for p in raw.split('/') {
            match p {
                "" | "." => {}
                ".." => {
                    if parts.pop().is_none() {
                        parts.push("..");
                    }
                }
                _ => parts.push(p),
            }
        }
        let rel = parts.join("/");
        let rel = rel.as_str();
        if rel.is_empty() || rel == "." {
            continue;
        }
        if let Ok(path) = files::resolve(root, rel)
            && let Ok(dir) = crate::jail::root(&path)
        {
            walk(&dir, rel, &mut digest, &mut n)?;
        }
    }
    Ok(files::hash(
        pacer_js_json::stringify(&json!([1, file, hash, format!("{:x}", digest.finalize())]))
            .as_bytes(),
    ))
}
pub fn identity(
    ctx: &Ctx,
    id: &str,
    view: &str,
    board: &str,
) -> Result<(String, Value, Value), CoreError> {
    let state = crate::scan::state(ctx, id)?;
    let b = state["boards"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|b| b["id"] == board && b["view"] == view)
        .ok_or_else(|| err(Code::NotFound, "unknown board"))?
        .clone();
    let root = state["views"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|v| v["view"] == view)
        .and_then(|v| v["root"].as_str())
        .ok_or_else(|| err(Code::NotFound, "unknown view"))?;
    let hash = b["hash"]
        .as_str()
        .ok_or_else(|| invalid("board is missing or too large, so it has no layout"))?;
    let key = content_key(
        ctx,
        id,
        view,
        Path::new(root),
        b["file"].as_str().unwrap_or_default(),
        hash,
    )?;
    Ok((key, b, state))
}
pub fn unavailable(reason: &str) -> CoreError {
    err(Code::Unavailable, reason)
        .hint(match reason {
            "timeout"=>"The open pacer page did not render the board in time. Bring it to the front, then try again.",
            "report_failed"=>"The open pacer page could not render the board.",
            _=>"Open this project's canvas in pacer, in a browser or the desktop app, then try again.",
        })
        .data(
            json!({"reason":reason})
                .as_object()
                .cloned()
                .unwrap_or_default(),
        )
}

use pacer_machine_ops::client_control::with_broker;
use serde::Deserialize;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, LazyLock, Mutex, Weak},
    time::Duration,
};
pub const MAX_BYTES: usize = 2 * 1024 * 1024;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Element {
    selector: String,
    tag: String,
    rect: Rect,
    text: String,
    color: String,
    background: String,
    font_family: String,
    font_size: f64,
    font_weight: f64,
    line_height: f64,
    radius: [f64; 4],
    padding: [f64; 4],
    gap: Option<f64>,
    overflow_x: bool,
    overflow_y: bool,
    clipped: bool,
    role: Option<String>,
    name: Option<String>,
    focusable: bool,
    href: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Upload {
    v: u8,
    truncated: bool,
    elements: Vec<Element>,
}
fn bounded(s: &str, n: usize) -> bool {
    s.encode_utf16().count() <= n
}
pub fn validate_upload(body: &[u8]) -> Result<Value, CoreError> {
    if body.len() > MAX_BYTES {
        return Err(err(Code::TooLarge, "Report exceeds 2 MiB"));
    }
    let raw: Value = serde_json::from_slice(body).map_err(|_| invalid("Report is not JSON"))?;
    // serde's Option permits an absent field; Zod's nullable fields are required.
    for e in raw["elements"].as_array().into_iter().flatten() {
        for key in ["gap", "role", "name", "href"] {
            if e.get(key).is_none() {
                return Err(invalid("Report does not match its schema"));
            }
        }
    }
    let mut typed = raw.clone();
    if typed["v"].as_f64() == Some(1.0) {
        typed["v"] = json!(1);
    }
    let u: Upload =
        serde_json::from_value(typed).map_err(|_| invalid("Report does not match its schema"))?;
    if u.v != 1 || u.elements.len() > 5000 {
        return Err(invalid("Report does not match its schema"));
    }
    for e in &u.elements {
        let _ = (
            e.overflow_x,
            e.overflow_y,
            e.clipped,
            e.focusable,
            u.truncated,
        );
        if !bounded(&e.selector, 512)
            || !bounded(&e.tag, 64)
            || !bounded(&e.text, 200)
            || [&e.color, &e.background, &e.font_family]
                .iter()
                .any(|s| !bounded(s, 200))
            || e.role.as_deref().is_some_and(|s| !bounded(s, 64))
            || e.name.as_deref().is_some_and(|s| !bounded(s, 200))
            || e.href.as_deref().is_some_and(|s| !bounded(s, 512))
            || [
                e.rect.x,
                e.rect.y,
                e.rect.w,
                e.rect.h,
                e.font_size,
                e.font_weight,
                e.line_height,
            ]
            .into_iter()
            .chain(e.radius)
            .chain(e.padding)
            .chain(e.gap)
            .any(|n| !n.is_finite())
        {
            return Err(invalid("Report does not match its schema"));
        }
    }
    Ok(raw)
}
struct Job {
    project: String,
    view: String,
    key: String,
    path: PathBuf,
    meta: Value,
    uploading: bool,
    report: Option<Value>,
    error: Option<CoreError>,
}
type Jobs = HashMap<(PathBuf, String), Arc<Mutex<Job>>>;
static PENDING: LazyLock<Mutex<Jobs>> = LazyLock::new(Mutex::default);
type Flights = HashMap<PathBuf, Weak<tokio::sync::Mutex<()>>>;
static FLIGHTS: LazyLock<Mutex<Flights>> = LazyLock::new(Mutex::default);
struct PendingGuard {
    ctx: Ctx,
    id: String,
}
impl Drop for PendingGuard {
    fn drop(&mut self) {
        PENDING
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&(self.ctx.pacer_home.clone(), self.id.clone()));
        let _ = with_broker(&self.ctx.pacer_home, self.ctx.at_now().now, |b| {
            b.forget_report(&self.id);
            Ok(())
        });
    }
}
pub struct UploadLease {
    ctx: Ctx,
    id: String,
    job: Arc<Mutex<Job>>,
}
impl Drop for UploadLease {
    fn drop(&mut self) {
        self.job.lock().unwrap_or_else(|e| e.into_inner()).uploading = false;
    }
}
pub fn begin_upload(ctx: &Ctx, id: &str, worker: &str) -> Result<UploadLease, CoreError> {
    with_broker(&ctx.pacer_home, ctx.at_now().now, |b| {
        b.authorize_report(id, worker)
    })?;
    let job = PENDING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&(ctx.pacer_home.clone(), id.into()))
        .cloned()
        .ok_or_else(|| err(Code::NotFound, "Report request expired or does not exist"))?;
    {
        let mut j = job.lock().unwrap_or_else(|e| e.into_inner());
        if j.uploading || j.report.is_some() {
            return Err(err(Code::Conflict, "Report is already being uploaded"));
        }
        j.uploading = true;
    }
    Ok(UploadLease {
        ctx: ctx.clone(),
        id: id.into(),
        job,
    })
}
impl UploadLease {
    pub fn accept(&self, body: &[u8]) -> Result<(), CoreError> {
        let upload = validate_upload(body)?;
        let (id, view, board, key) = {
            let j = self.job.lock().unwrap_or_else(|e| e.into_inner());
            (
                j.project.clone(),
                j.view.clone(),
                j.meta["board"].as_str().unwrap_or_default().to_owned(),
                j.key.clone(),
            )
        };
        let (now, _, state) = identity(&self.ctx, &id, &view, &board)?;
        let mut jobs = PENDING.lock().unwrap_or_else(|e| e.into_inner());
        if !jobs
            .get(&(self.ctx.pacer_home.clone(), self.id.clone()))
            .is_some_and(|j| Arc::ptr_eq(j, &self.job))
        {
            return Err(err(
                Code::NotFound,
                "Report request expired or does not exist",
            ));
        }
        let mut j = self.job.lock().unwrap_or_else(|e| e.into_inner());
        if now != key {
            let error = err(Code::Conflict, "the board changed while it was rendered")
                .hint("Ask for the report again.");
            j.error = Some(error.clone());
            return Err(error);
        }
        let mut report = j.meta.clone();
        report["truncated"] = upload["truncated"].clone();
        report["elements"] = upload["elements"].clone();
        let token = state["project"]["token"].as_str().unwrap_or_default();
        let bytes = serde_json::to_vec(&report).map_err(crate::internal)?;
        let clean = if token.is_empty() {
            bytes
        } else {
            String::from_utf8(bytes)
                .map_err(crate::internal)?
                .replace(token, "[token]")
                .into_bytes()
        };
        let report = serde_json::from_slice(&clean).map_err(crate::internal)?;
        files::atomic(&j.path, &clean)?;
        prune(&self.ctx, &j.path);
        j.report = Some(report);
        jobs.shrink_to_fit();
        Ok(())
    }
}
fn report_path(
    ctx: &Ctx,
    id: &str,
    board: &str,
    key: &str,
    w: i64,
    h: i64,
    theme: &str,
) -> Result<PathBuf, CoreError> {
    for component in [id, board, key, theme] {
        if component.is_empty()
            || (component == ".." || component == ".")
            || !component
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_- .".contains(&b))
            || component.contains(' ')
        {
            return Err(invalid("invalid report path"));
        }
    }
    Ok(ctx
        .pacer_home
        .join("canvas/reports")
        .join(id)
        .join(board)
        .join(format!("{key}-{w}x{h}-{theme}.json")))
}
fn stored(path: &Path, meta: &Value) -> Option<Value> {
    let bytes = files::read_path(path, MAX_BYTES + 4096).ok()?;
    let mut raw: Value = serde_json::from_slice(&bytes).ok()?;
    let upload = json!({"v":raw["v"],"truncated":raw["truncated"],"elements":raw["elements"]});
    validate_upload(&serde_json::to_vec(&upload).ok()?).ok()?;
    let report = raw.clone();
    raw.as_object_mut()?.remove("truncated");
    raw.as_object_mut()?.remove("elements");
    (raw == *meta).then_some(report)
}
pub fn connected_pages(ctx: &Ctx, id: &str) -> usize {
    with_broker(&ctx.pacer_home, ctx.at_now().now, |b| {
        Ok(b.report_pages(id).len())
    })
    .unwrap_or(0)
}
pub async fn request(
    ctx: &Ctx,
    id: &str,
    view: &str,
    board: &str,
    viewport: Value,
    theme: &str,
    timeout: Duration,
) -> Result<(PathBuf, Value), CoreError> {
    let (key, b, _) = identity(ctx, id, view, board)?;
    let w = viewport["w"]
        .as_i64()
        .ok_or_else(|| invalid("invalid viewport"))?;
    let h = viewport["h"]
        .as_i64()
        .ok_or_else(|| invalid("invalid viewport"))?;
    let path = report_path(ctx, id, board, &key, w, h, theme)?;
    let meta = json!({"v":1,"board":board,"hash":b["hash"],"viewport":viewport,"theme":theme});
    let flight = {
        let mut fs = FLIGHTS.lock().unwrap_or_else(|e| e.into_inner());
        fs.retain(|_, v| v.strong_count() > 0);
        if let Some(f) = fs.get(&path).and_then(Weak::upgrade) {
            f
        } else {
            let f = Arc::new(tokio::sync::Mutex::new(()));
            fs.insert(path.clone(), Arc::downgrade(&f));
            f
        }
    };
    let _turn = flight.lock().await;
    if let Some(report) = stored(&path, &meta) {
        return Ok((path, report));
    }
    let (rid, pages) = with_broker(&ctx.pacer_home, ctx.at_now().now, |broker| {
        let pages = broker.report_pages(id);
        if pages.is_empty() {
            return Err(unavailable("no_renderer"));
        }
        let rid=broker.request_report(json!({"type":"canvas.report","project":id,"view":view,"board":board,"hash":b["hash"],"viewport":viewport,"theme":theme}),timeout.as_millis() as i64)?;
        Ok((rid, pages))
    })?;
    let job = Arc::new(Mutex::new(Job {
        project: id.into(),
        view: view.into(),
        key,
        path: path.clone(),
        meta,
        uploading: false,
        report: None,
        error: None,
    }));
    PENDING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert((ctx.pacer_home.clone(), rid.clone()), job.clone());
    let _pending = PendingGuard {
        ctx: ctx.clone(),
        id: rid.clone(),
    };
    let event = json!({"type":"entity","data":{"kind":"control","id":format!("canvas.report:{rid}"),"value":{"action":"canvas.report","recipients":pages}}});
    let published = pacer_store::publish::publish(ctx, &[event]);
    if !published.errors.is_empty() {
        return Err(crate::internal(published.errors.join("; ")));
    }
    let start = tokio::time::Instant::now();
    let mut quiet = start;
    let mut quiet_ms = (ctx.at_now().now * 1000.0) as i64;
    loop {
        let status = with_broker(&ctx.pacer_home, ctx.at_now().now, |broker| {
            if !broker.unclaimed_report(&rid) {
                quiet = tokio::time::Instant::now();
                quiet_ms = (ctx.at_now().now * 1000.0) as i64;
            } else if quiet.elapsed() >= Duration::from_secs(5) {
                broker.drop_silent_reports(id, quiet_ms);
                return Err(unavailable("no_renderer"));
            }
            broker.result(&rid)
        })?;
        {
            let j = job.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(error) = &j.error {
                return Err(error.clone());
            }
            if matches!(status["status"].as_str(), Some("complete" | "failed"))
                || start.elapsed() >= timeout
            {
                if let Some(report) = &j.report {
                    return Ok((path, report.clone()));
                }
                return Err(unavailable(if start.elapsed() >= timeout {
                    "timeout"
                } else {
                    "report_failed"
                }));
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}
fn prune(ctx: &Ctx, keep: &Path) {
    fn entries(dir: &Path, out: &mut Vec<(PathBuf, std::time::SystemTime, u64)>) {
        if let Ok(list) = fs::read_dir(dir) {
            for e in list.flatten() {
                let p = e.path();
                if let Ok(m) = fs::symlink_metadata(&p) {
                    if m.is_dir() {
                        entries(&p, out);
                    } else if m.is_file() {
                        out.push((p, m.modified().unwrap_or(std::time::UNIX_EPOCH), m.len()));
                    }
                }
            }
        }
    }
    let mut all = vec![];
    entries(&ctx.pacer_home.join("canvas/reports"), &mut all);
    all.sort_by_key(|f| std::cmp::Reverse(f.1));
    let mut siblings = 0;
    let mut bytes = all.iter().map(|f| f.2).sum::<u64>();
    for (p, _, size) in &all {
        if p.parent() == keep.parent() {
            siblings += 1;
            if siblings > 24 && p != keep && fs::remove_file(p).is_ok() {
                bytes = bytes.saturating_sub(*size);
            }
        }
    }
    for (p, _, size) in all.into_iter().rev() {
        if bytes <= 256 * 1024 * 1024 {
            break;
        }
        if p != keep && fs::remove_file(p).is_ok() {
            bytes = bytes.saturating_sub(size);
        }
    }
}

/// Closing a project or removing its base board invalidates its cached reports.
pub fn forget(ctx: &Ctx, id: &str, board: Option<&str>) {
    let component = |s: &str| {
        !s.is_empty()
            && s != "."
            && s != ".."
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    };
    if !component(id) || board.is_some_and(|b| !component(b)) {
        return;
    }
    let mut dir = ctx.pacer_home.join("canvas/reports").join(id);
    if let Some(board) = board {
        dir = dir.join(board);
    }
    if crate::jail::root(&dir).is_ok() {
        let _ = fs::remove_dir_all(dir);
    }
}
