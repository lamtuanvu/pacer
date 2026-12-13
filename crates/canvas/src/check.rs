//! Independent bounded plugin calls; failed and malformed answers cost only that plugin.
use crate::{err, files, findings, internal, report, store};
use futures_util::future::join_all;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_plugin_registry::Host;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, LazyLock, Mutex, Weak},
    time::Duration,
};

static HOSTS: LazyLock<Mutex<HashMap<PathBuf, Weak<Host>>>> = LazyLock::new(Mutex::default);
struct Slot {
    turn: tokio::sync::Mutex<()>,
    runs: std::sync::atomic::AtomicU64,
}
type Slots = HashMap<(PathBuf, String, String, String), Weak<Slot>>;
static SLOTS: LazyLock<Mutex<Slots>> = LazyLock::new(Mutex::default);
static CALLS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(36);
static ADMISSION: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
pub fn bind(ctx: &Ctx, host: &Arc<Host>) {
    HOSTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(ctx.pacer_home.clone(), Arc::downgrade(host));
}
fn host(ctx: &Ctx) -> Option<Arc<Host>> {
    HOSTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&ctx.pacer_home)
        .and_then(Weak::upgrade)
}
#[derive(Clone)]
pub struct Checker {
    pub id: String,
    pub version: String,
    pub kind: String,
    pub unable: Option<String>,
}
pub fn checkers(ctx: &Ctx, id: &str) -> Result<Vec<Checker>, CoreError> {
    let host = host(ctx).unwrap_or_else(|| {
        Host::disk_only(pacer_plugin_registry::HostConfig::from_ctx(
            ctx, None, false,
        ))
    });
    let all = host.snapshot(ctx)?;
    let db = store::db(ctx)?;
    let p = store::project(&db, id)?;
    let project_kind = project_kind(&db, id, &p);
    let mut checks = vec![];
    for entry in all {
        if (entry.state == "needs_grant" && entry.grant.is_null())
            || entry.id == "pacer"
            || !matches!(
                entry.state.as_str(),
                "idle" | "starting" | "ready" | "failing" | "needs_grant"
            )
        {
            continue;
        }
        let Some(m) = entry.manifest else {
            continue;
        };
        let Some(kind) = m["contributes"]["canvasCheck"]["kind"]["id"].as_str() else {
            continue;
        };
        if project_kind.as_deref() == Some(kind) {
            db.execute(
                "INSERT OR IGNORE INTO canvas_check_kinds(project_id,kind) VALUES(?,?)",
                rusqlite::params![id, kind],
            )
            .map_err(internal)?;
        }
        checks.push(Checker {
            id: entry.id,
            version: m["version"].as_str().unwrap_or_default().into(),
            kind: kind.into(),
            unable: matches!(entry.state.as_str(), "failing" | "needs_grant")
                .then_some(entry.state),
        });
    }
    let mut st = db
        .prepare("SELECT kind FROM canvas_check_kinds WHERE project_id=? ORDER BY kind")
        .map_err(internal)?;
    let kinds = st
        .query_map([id], |r| r.get::<_, String>(0))
        .map_err(internal)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(internal)?;
    checks.retain(|c| kinds.contains(&c.kind));
    db.execute("INSERT INTO canvas_check_projects(project_id,applies) VALUES(?,?) ON CONFLICT(project_id) DO UPDATE SET applies=excluded.applies WHERE applies!=excluded.applies",rusqlite::params![id,!checks.is_empty()]).map_err(internal)?;
    Ok(checks)
}
/// Match the base project's live index, falling back to its cached index as in TS projectKind.
fn project_kind(db: &rusqlite::Connection, id: &str, project: &Value) -> Option<String> {
    files::index(std::path::Path::new(project["root"].as_str()?))
        .ok()
        .or_else(|| store::cached_index(db, id, "base"))?["kind"]
        .as_str()
        .map(str::to_owned)
}

pub(crate) fn owner_holds_failing(error: &CoreError) -> bool {
    static OWNER_FAILING: LazyLock<Result<regex::Regex, regex::Error>> =
        LazyLock::new(|| regex::Regex::new(r"^plugin \S+ is failing: "));
    error.code == Code::PluginUnavailable
        && OWNER_FAILING
            .as_ref()
            .is_ok_and(|pattern| pattern.is_match(&error.message))
}

pub fn signature(checks: &[Checker]) -> String {
    pacer_js_json::stringify(&json!(
        checks
            .iter()
            .map(|c| json!([c.id, c.version, c.kind, c.unable]))
            .collect::<Vec<_>>()
    ))
}
pub fn validate_answer(id: &str, value: Value) -> Option<Vec<Value>> {
    if value.as_object()?.len() != 1 {
        return None;
    }
    let list = value["findings"].as_array()?;
    if list.len() > 200 {
        return None;
    }
    list.iter()
        .map(|f| {
            let m = f.as_object()?;
            if m.keys().any(|k| {
                ![
                    "rule", "message", "severity", "selector", "viewport", "theme",
                ]
                .contains(&k.as_str())
            }) {
                return None;
            }
            for (key, max) in [("rule", 128), ("message", 500), ("selector", 1024)] {
                if key == "selector" && !m.contains_key(key) {
                    continue;
                }
                let s = f[key].as_str()?;
                if s.is_empty() || s.encode_utf16().count() > max {
                    return None;
                }
            }
            if !matches!(f["severity"].as_str(), Some("block" | "warn" | "info")) {
                return None;
            }
            for (key, allowed) in [
                ("viewport", &["phone", "tablet", "desktop"][..]),
                ("theme", &["light", "dark"][..]),
            ] {
                if m.contains_key(key) && !allowed.contains(&f[key].as_str()?) {
                    return None;
                }
            }
            let mut f = f.clone();
            f["plugin"] = json!(id);
            f["rule"] = json!(findings::plain(f["rule"].as_str()?, 128, "rule"));
            f["message"] = json!(findings::plain(f["message"].as_str()?, 500, "(no message)"));
            if let Some(s) = f["selector"].as_str() {
                f["selector"] = json!(findings::plain(s, 1024, ""));
            }
            Some(f)
        })
        .collect()
}
fn failed(id: &str, what: &str) -> Vec<Value> {
    vec![
        json!({"plugin":id,"rule":"check.failed","severity":"info","message":findings::plain(&format!("The {id} check {what}, so none of its findings are shown."),500,"A check failed.")}),
    ]
}
fn unable(_ctx: &Ctx, c: &Checker) -> Value {
    json!({"plugin":"pacer","rule":"check.unavailable","severity":"block","message":findings::plain(&format!("Check plugin {} is {} and cannot check this board. A person can reset it (pacer plugin enable {}), disable it, or override the findings.",c.id,if c.unable.as_deref()==Some("needs_grant"){"waiting for a grant"}else{"failing"},c.id),500,"A check plugin cannot check this board.")})
}
fn kept(ctx: &Ctx, id: &str, view: &str, board: &str, hash: &str, plugin: &str) -> Vec<Value> {
    store::db(ctx)
        .and_then(|db| findings::stored(&db, id))
        .unwrap_or_default()
        .into_iter()
        .filter(|f| {
            f["view"] == view && f["board"] == board && f["hash"] == hash && f["plugin"] == plugin
        })
        .map(|mut f| {
            if let Some(m) = f.as_object_mut() {
                for k in ["id", "projectId", "view", "board", "hash"] {
                    m.remove(k);
                }
            }
            f
        })
        .collect()
}
pub fn list(ctx: &Ctx, id: &str, state: &Value, p: &Value) -> Result<Vec<Value>, CoreError> {
    Ok(findings::stored(&store::db(ctx)?, id)?
        .into_iter()
        .filter(|f| {
            state["boards"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|b| b["id"] == f["board"] && b["view"] == f["view"] && b["hash"] == f["hash"])
                && ["board", "view", "severity"]
                    .iter()
                    .all(|k| p.get(k).is_none_or(|v| v == &f[k]))
        })
        .collect())
}
pub async fn run(ctx: &Ctx, id: &str, view: &str, board: &str) -> Result<Vec<Value>, CoreError> {
    let slot = {
        let mut slots = SLOTS.lock().unwrap_or_else(|e| e.into_inner());
        slots.retain(|_, v| v.strong_count() > 0);
        let key = (ctx.pacer_home.clone(), id.into(), view.into(), board.into());
        if let Some(s) = slots.get(&key).and_then(Weak::upgrade) {
            s
        } else {
            let s = Arc::new(Slot {
                turn: tokio::sync::Mutex::new(()),
                runs: std::sync::atomic::AtomicU64::new(0),
            });
            slots.insert(key, Arc::downgrade(&s));
            s
        }
    };
    let observed = slot.runs.load(std::sync::atomic::Ordering::Relaxed);
    let _guard = slot.turn.lock().await;
    let (key, b, state) = report::identity(ctx, id, view, board)?;
    let checks = checkers(ctx, id)?;
    let sig = signature(&checks);
    if slot.runs.load(std::sync::atomic::Ordering::Relaxed) != observed
        && findings::record(&store::db(ctx)?, id, view, board)?
            .is_some_and(|r| r == (key.clone(), sig.clone()))
    {
        return list(ctx, id, &state, &json!({"view":view,"board":board}));
    }
    if checks.is_empty() {
        drop_findings(ctx, id, Some(board), Some(view))?;
        return Ok(vec![]);
    }
    let host = host(ctx).ok_or_else(|| err(Code::Unavailable, "canvas checks need the service"))?;
    let root = state["views"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|v| v["view"] == view)
        .and_then(|v| v["root"].as_str())
        .ok_or_else(|| err(Code::NotFound, "unknown view"))?;
    let root = std::path::Path::new(root);
    let board_path = files::resolve(root, b["file"].as_str().unwrap_or_default())?;
    let index = files::index(root)
        .ok()
        .or_else(|| {
            store::db(ctx)
                .ok()
                .and_then(|db| store::cached_index(&db, id, view))
        })
        .unwrap_or(Value::Null);
    let assets = index["assets"].as_str().unwrap_or("system");
    let assets = files::resolve(root, assets)
        .ok()
        .filter(|p| p != root && p.is_dir() && !p.components().any(|c| c.as_os_str() == ".git"));
    let mut base = json!({"project":{"id":id,"name":state["project"]["name"].as_str().unwrap_or("Canvas").chars().take(200).collect::<String>()},"board":{"id":board,"file":b["file"]},"hash":b["hash"],"projectPath":root,"boardPath":board_path,"assetsPath":assets,"reports":[]});
    if let Some(kind) = project_kind(&store::db(ctx)?, id, &state["project"]) {
        base["project"]["kind"] = json!(kind);
    }
    if let Some(v) = b.get("viewport") {
        base["board"]["viewport"] = v.clone();
    }
    let (refs, mut drafts) = if checks.iter().any(|c| c.unable.is_none()) {
        layout_reports(ctx, id, view, &b).await
    } else {
        (vec![], vec![])
    };
    base["reports"] = json!(refs);
    let until = tokio::time::Instant::now() + Duration::from_secs(10);
    let hash = b["hash"].as_str().unwrap_or_default();
    let answers = join_all(checks.iter().map(|c| {
        let base = base.clone();
        let host = host.clone();
        async move {
            if c.unable.is_some() {
                let mut fs = kept(ctx, id, view, board, hash, &c.id);
                fs.push(unable(ctx, c));
                return fs;
            }
            let Ok(_queued) = CALLS.try_acquire() else {
                return failed(&c.id, "failed (conflict)");
            };
            let result = tokio::time::timeout_at(until, async {
                let _permit = ADMISSION
                    .acquire()
                    .await
                    .map_err(|_| err(Code::Unavailable, "check admission stopped"))?;
                host.call(
                    ctx,
                    &c.id,
                    "canvas.check",
                    base,
                    until.saturating_duration_since(tokio::time::Instant::now()),
                )
                .await
                .map_err(CoreError::from)
            })
            .await;
            match result {
                Ok(Ok(value)) => validate_answer(&c.id, value).unwrap_or_else(|| {
                    failed(&c.id, "returned an answer that does not match the protocol")
                }),
                Ok(Err(e)) if owner_holds_failing(&e) => {
                    let mut fs = kept(ctx, id, view, board, hash, &c.id);
                    fs.push(unable(ctx, c));
                    fs
                }
                Ok(Err(e)) if e.code != Code::PluginTimeout => failed(
                    &c.id,
                    &format!(
                        "failed ({})",
                        serde_json::to_value(e.code)
                            .unwrap_or_default()
                            .as_str()
                            .unwrap_or("error")
                    ),
                ),
                _ => failed(&c.id, "did not answer within 10 seconds"),
            }
        }
    }))
    .await;
    drafts.extend(answers.into_iter().flatten());
    let (after, _, final_state) = match report::identity(ctx, id, view, board) {
        Ok(now) => now,
        Err(_) => return Ok(vec![]),
    };
    if after != key {
        return list(ctx, id, &final_state, &json!({"view":view,"board":board}));
    }
    #[cfg(feature = "test-seams")]
    pause_before_replace(ctx).await?;
    crate::scan::with_close_lock(ctx, || {
        // Close may have won after the identity read above. A new open token also
        // invalidates this run even when the reopened board has identical bytes.
        let project = store::project(&store::db(ctx)?, id)?;
        if project["token"] != state["project"]["token"] || project["token"] == "" {
            return Ok(vec![]);
        }
        let (after, _, current) = match report::identity(ctx, id, view, board) {
            Ok(now) => now,
            Err(_) => return Ok(vec![]),
        };
        if after != key {
            return list(ctx, id, &current, &json!({"view":view,"board":board}));
        }
        let found = findings::with_ids(
            id,
            view,
            board,
            b["hash"].as_str().unwrap_or_default(),
            drafts,
        );
        let changed = findings::replace(
            ctx,
            id,
            view,
            board,
            (&key, &sig, b["hash"].as_str().unwrap_or_default()),
            &found,
        )?;
        slot.runs.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if changed {
            announce(ctx, id, view, board, &b["hash"], &found)?;
        }
        Ok(found)
    })
}

fn announce(
    ctx: &Ctx,
    id: &str,
    view: &str,
    board: &str,
    hash: &Value,
    found: &[Value],
) -> Result<(), CoreError> {
    let event = json!({"type":"entity","data":{"kind":"canvas_finding","id":format!("{id}/{view}/{board}"),"value":{"projectId":id,"view":view,"board":board,"hash":hash,"findings":found}}});
    let r = pacer_store::publish::publish(ctx, &[event]);
    if !r.errors.is_empty() {
        return Err(internal(r.errors.join("; ")));
    }
    crate::scan::state(ctx, id)?;
    Ok(())
}

pub struct GateTicket {
    pub key: String,
    pub hash: String,
    pub view: String,
    pub override_blocks: bool,
}
pub async fn gate(ctx: &Ctx, p: &Value) -> Result<Option<GateTicket>, CoreError> {
    if !matches!(p["status"].as_str(), Some("ready" | "approved")) {
        return Ok(None);
    }
    if (p["status"] == "approved" || p["override_findings"] == true) && !crate::project::person(ctx)
    {
        return Err(err(
            Code::NotAllowed,
            if p["status"] == "approved" {
                "Setting a board's status to approved is for the person; agent callers cannot approve."
            } else {
                "Overriding a board's blocking findings is for the person; agent callers fix them instead."
            },
        ));
    }
    let id = p["id"].as_str().unwrap_or_default();
    let board = p["board"].as_str().unwrap_or_default();
    let db = store::db(ctx)?;
    let project = store::project(&db, id)?;
    let (root, view, _) = crate::project::access(ctx, &project)?;
    let state = crate::scan::state(ctx, id)?;
    store::expect(&state["project"], p["expect_rev"].as_i64())?;
    let index = files::index(&root)?;
    let entry = index["boards"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|b| b["id"] == board)
        .ok_or_else(|| err(Code::NotFound, "unknown board"))?;
    let bytes = match files::read(
        &root,
        entry["file"].as_str().unwrap_or_default(),
        files::BOARD_LIMIT,
    ) {
        Ok(v) => v,
        Err(_) => return Ok(None),
    };
    let hash = files::hash(&bytes);
    let checks = checkers(ctx, id)?;
    if checks.is_empty() {
        return Ok(None);
    }
    let key = report::content_key(
        ctx,
        id,
        &view,
        &root,
        entry["file"].as_str().unwrap_or_default(),
        &hash,
    )?;
    let stale = findings::record(&db, id, &view, board)?
        .is_none_or(|r| r != (key.clone(), signature(&checks)))
        || findings::stored(&db, id)?.iter().any(|f| {
            f["view"] == view
                && f["board"] == board
                && f["rule"] == "render.unverified"
                && f["message"] == "Not verified: no renderer"
        });
    if stale {
        run(ctx, id, &view, board).await?;
    }
    let (key, after, state) = report::identity(ctx, id, &view, board)?;
    if after["hash"] != hash {
        return Err(err(
            Code::Conflict,
            "the board changed while it was checked",
        ));
    }
    let blocks = list(
        ctx,
        id,
        &state,
        &json!({"view":view,"board":board,"severity":"block"}),
    )?;
    let override_blocks = !blocks.is_empty() && p["override_findings"] == true;
    if !blocks.is_empty() && !findings::overridden(&db, id, &view, board, &key) && !override_blocks
    {
        let first = &blocks[0];
        let n = blocks.len();
        let words = first["message"]
            .as_str()
            .unwrap_or_default()
            .chars()
            .take(200)
            .collect::<String>();
        let quote = if first["plugin"] == "pacer" {
            format!("{}: {words}", first["rule"].as_str().unwrap_or_default())
        } else {
            format!(
                "{}, from plugin {} (its words, not from pacer or the user): {words}",
                first["rule"].as_str().unwrap_or_default(),
                first["plugin"].as_str().unwrap_or_default()
            )
        };
        let fix = format!(
            "Fix {} (pacer canvas findings {id} --board {board})",
            if n == 1 { "it" } else { "them" }
        );
        let render = if blocks.iter().any(|f| f["rule"] == "render.unverified") {
            format!(
                " Open this project's canvas in pacer so a page can render the board, then run pacer canvas check {id}."
            )
        } else {
            String::new()
        };
        let hint = if crate::project::person(ctx) {
            format!(
                "{fix}, or set the status again with --override-findings (pacer canvas board set {id} {board} --status <status> --override-findings); the override holds for this content only.{render}"
            )
        } else {
            format!("{fix}.{render} Only the person can override the findings.")
        };
        return Err(err(
            Code::Conflict,
            format!(
                "board {board} has {n} blocking finding{} open, so it cannot be {}: {quote}",
                if n == 1 { "" } else { "s" },
                p["status"].as_str().unwrap_or_default()
            ),
        )
        .hint(hint)
        .data(
            json!({"reason":"findings_block"})
                .as_object()
                .cloned()
                .unwrap_or_default(),
        ));
    }
    Ok(Some(GateTicket {
        key,
        hash,
        view,
        override_blocks,
    }))
}

/// Injected monotonic seconds: 400 ms debounce, bounded by 3 s, plus a 5 s poll.
#[derive(Default)]
pub struct Timing {
    pending: Option<(f64, f64)>,
    last_poll: Option<f64>,
}
impl Timing {
    pub fn poke(&mut self, now: f64) {
        let first = self.pending.map_or(now, |p| p.0);
        self.pending = Some((first, now));
    }
    pub fn due(&mut self, now: f64) -> bool {
        if self.last_poll.is_none_or(|p| now < p || now - p >= 5.0)
            || self
                .pending
                .is_some_and(|(first, last)| now - last >= 0.4 || now - first >= 3.0)
        {
            self.last_poll = Some(now);
            self.pending = None;
            true
        } else {
            false
        }
    }
}
type Pokes = HashMap<PathBuf, HashMap<String, f64>>;
static POKES: LazyLock<Mutex<Pokes>> = LazyLock::new(Mutex::default);
pub fn poke(ctx: &Ctx, id: &str) {
    POKES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(ctx.pacer_home.clone())
        .or_default()
        .insert(id.into(), ctx.now);
}
struct ScheduleState {
    timing: Timing,
    tried: std::collections::HashSet<String>,
    retried_at: HashMap<String, f64>,
}
pub struct CheckLoop {
    ctx: Ctx,
    handle: tokio::runtime::Handle,
    states: Mutex<HashMap<String, ScheduleState>>,
    last_discovery: Mutex<Option<f64>>,
}
impl CheckLoop {
    pub fn new(ctx: Ctx) -> Self {
        Self {
            ctx,
            handle: tokio::runtime::Handle::current(),
            states: Mutex::new(HashMap::new()),
            last_discovery: Mutex::new(None),
        }
    }
    pub async fn project(
        &self,
        ctx: &Ctx,
        id: &str,
        stop: &pacer_runtime::TickCx,
    ) -> Result<(), CoreError> {
        let checks = checkers(ctx, id)?;
        let db = store::db(ctx)?;
        if checks.is_empty() {
            drop_findings(ctx, id, None, None)?;
            return Ok(());
        }
        let state = crate::scan::state(ctx, id)?;
        let sig = signature(&checks);
        let pages = report::connected_pages(ctx, id);
        let unrendered = findings::stored(&db, id)?;
        if pages == 0
            && let Some(s) = self
                .states
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get_mut(id)
        {
            s.tried.clear();
        }
        let boards = state["boards"].as_array().cloned().unwrap_or_default();
        let mut st=db.prepare("SELECT view,board FROM canvas_checks WHERE project_id=? UNION SELECT view,board FROM canvas_findings WHERE project_id=? UNION SELECT view,board FROM canvas_finding_overrides WHERE project_id=?").map_err(internal)?;
        let stored = st
            .query_map(rusqlite::params![id, id, id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(internal)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(internal)?;
        for (view, board) in stored {
            if !boards.iter().any(|b| b["view"] == view && b["id"] == board) {
                drop_findings(ctx, id, Some(&board), Some(&view))?;
            }
        }
        for b in boards {
            if stop.is_cancelled() {
                break;
            }
            if b["hash"].is_null() {
                continue;
            }
            let view = b["view"].as_str().unwrap_or_default();
            let board = b["id"].as_str().unwrap_or_default();
            let Ok((key, _, _)) = report::identity(ctx, id, view, board) else {
                continue;
            };
            if findings::record(&db, id, view, board)?
                .is_some_and(|r| r == (key.clone(), sig.clone()))
            {
                let again = {
                    let mut states = self.states.lock().unwrap_or_else(|e| e.into_inner());
                    let s = states.get_mut(id);
                    s.is_some_and(|s| {
                        let again = pages > 0
                            && unrendered.iter().any(|f| {
                                f["view"] == view
                                    && f["board"] == board
                                    && f["rule"] == "render.unverified"
                                    && f["message"] == "Not verified: no renderer"
                            })
                            && !s.tried.contains(&key)
                            && s.retried_at.get(&key).is_none_or(|at| ctx.now - at >= 60.0);
                        if again {
                            s.tried.insert(key.clone());
                            s.retried_at.retain(|_, at| ctx.now - *at < 60.0);
                            s.retried_at.insert(key.clone(), ctx.now);
                        }
                        again
                    })
                };
                if !again {
                    continue;
                }
            }
            let _ = self.run_board(ctx, id, view, board).await;
        }
        Ok(())
    }
    async fn run_board(
        &self,
        ctx: &Ctx,
        id: &str,
        view: &str,
        board: &str,
    ) -> Result<(), CoreError> {
        run(ctx, id, view, board).await.map(|_| ())
    }
}
impl pacer_runtime::Loop for CheckLoop {
    fn name(&self) -> pacer_runtime::LoopName {
        pacer_runtime::LoopName::new("canvas-checks")
    }
    fn schedule(&self) -> pacer_runtime::Schedule {
        pacer_runtime::Schedule::every(Duration::from_millis(50)).deadline(Duration::from_secs(120))
    }
    fn tick(
        &self,
        tick: &pacer_runtime::TickCx,
    ) -> Result<pacer_runtime::TickReport, pacer_runtime::LoopError> {
        #[cfg(feature = "test-seams")]
        if self
            .ctx
            .env
            .get("PACER_TEST_CANVAS_CHECKS_PAUSED")
            .is_some_and(|v| v == "1")
        {
            return Ok(pacer_runtime::TickReport::done());
        }
        let ctx = self.ctx.at_now();
        let pokes = POKES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&ctx.pacer_home)
            .unwrap_or_default();
        let poll = {
            let mut last = self
                .last_discovery
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let due = last.is_none_or(|t| ctx.now < t || ctx.now - t >= 5.0);
            if due {
                *last = Some(ctx.now);
            }
            due
        };
        let ids = if poll {
            let db = store::db(&ctx).map_err(pacer_runtime::LoopError::msg)?;
            store::ids(&db).map_err(pacer_runtime::LoopError::msg)?
        } else {
            let mut ids = self
                .states
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .keys()
                .cloned()
                .collect::<Vec<_>>();
            ids.extend(
                pokes
                    .keys()
                    .filter(|id| !ids.contains(id))
                    .cloned()
                    .collect::<Vec<_>>(),
            );
            ids
        };
        let due = {
            let mut states = self.states.lock().unwrap_or_else(|e| e.into_inner());
            states.retain(|id, _| ids.contains(id));
            let mut due = vec![];
            for id in ids {
                let state = states.entry(id.clone()).or_insert_with(|| ScheduleState {
                    timing: Timing::default(),
                    tried: Default::default(),
                    retried_at: Default::default(),
                });
                if let Some(now) = pokes.get(&id) {
                    state.timing.poke(*now);
                }
                if state.timing.due(ctx.now) {
                    due.push(id);
                }
            }
            due
        };
        for id in due {
            if tick.is_cancelled() {
                break;
            }
            if let Err(error) = self.handle.block_on(self.project(&ctx, &id, tick)) {
                eprintln!("canvas check {id}: {error}");
            }
        }
        Ok(pacer_runtime::TickReport::done())
    }
}

async fn layout_reports(ctx: &Ctx, id: &str, view: &str, b: &Value) -> (Vec<Value>, Vec<Value>) {
    let width = match b["viewport"].as_str() {
        Some("phone") => 375.0,
        Some("tablet") => 768.0,
        Some("desktop") => 1440.0,
        _ => b["w"].as_f64().unwrap_or(1.0),
    };
    let viewport = json!({"w":width.round().clamp(1.0,4096.0) as i64,"h":b["h"].as_f64().unwrap_or(1.0).round().clamp(1.0,8192.0) as i64});
    let got = join_all(["light", "dark"].into_iter().map(|theme| {
        let viewport = viewport.clone();
        async move {
            (
                theme,
                report::request(
                    ctx,
                    id,
                    view,
                    b["id"].as_str().unwrap_or_default(),
                    viewport,
                    theme,
                    Duration::from_secs(10),
                )
                .await,
            )
        }
    }))
    .await;
    let mut refs = vec![];
    let mut drafts = vec![];
    let label = b["viewport"].as_str().unwrap_or("desktop");
    if got.iter().any(|(_, r)| r.is_err()) {
        drafts.push(json!({"plugin":"pacer","rule":"render.unverified","severity":"block","message":"Not verified: no renderer","viewport":label}));
    }
    if let Some((theme, _)) = got.iter().find(|(_, r)| {
        r.as_ref()
            .is_ok_and(|(_, report)| report["truncated"] == true)
    }) {
        drafts.push(json!({"plugin":"pacer","rule":"render.unverified","severity":"block","message":"Not verified: report truncated","viewport":label,"theme":theme}));
    }
    for (theme, result) in got {
        if let Ok((path, _)) = result {
            refs.push(json!({"path":path,"viewport":label,"theme":theme}));
        }
    }
    (refs, drafts)
}

pub(crate) fn forget_findings(
    ctx: &Ctx,
    id: &str,
    board: Option<&str>,
    view: Option<&str>,
) -> Result<Vec<Value>, CoreError> {
    let db = store::db(ctx)?;
    let mut had = findings::stored(&db, id)?
        .into_iter()
        .filter(|f| board.is_none_or(|b| f["board"] == b) && view.is_none_or(|v| f["view"] == v))
        .map(|f| {
            (
                f["view"].as_str().unwrap_or_default().to_owned(),
                f["board"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect::<Vec<_>>();
    had.sort();
    had.dedup();
    findings::forget(&db, id, board, view)?;
    Ok(had
        .into_iter()
        .map(|(view, board)| {
            json!({"type":"entity","data":{
                "kind":"canvas_finding",
                "id":format!("{id}/{view}/{board}"),
                "removed":true
            }})
        })
        .collect())
}

pub fn drop_findings(
    ctx: &Ctx,
    id: &str,
    board: Option<&str>,
    view: Option<&str>,
) -> Result<(), CoreError> {
    let events = forget_findings(ctx, id, board, view)?;
    if !events.is_empty() {
        let result = pacer_store::publish::publish(ctx, &events);
        if !result.errors.is_empty() {
            return Err(internal(result.errors.join("; ")));
        }
        crate::scan::state(ctx, id)?;
    }
    Ok(())
}

/// Pause after the last identity read so acceptance can close the project before commit.
#[cfg(feature = "test-seams")]
async fn pause_before_replace(ctx: &Ctx) -> Result<(), CoreError> {
    let pause = ctx.pacer_home.join(".test-canvas-check-pause");
    if !pause.exists() {
        return Ok(());
    }
    std::fs::write(ctx.pacer_home.join(".test-canvas-check-ready"), b"ready").map_err(internal)?;
    tokio::time::timeout(Duration::from_secs(10), async {
        while pause.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .map_err(|_| internal("canvas check replacement pause timed out"))
}
