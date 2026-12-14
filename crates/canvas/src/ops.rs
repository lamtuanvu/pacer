//! Native canvas operations; schemas validate wire params before file/store work.
use crate::{err, files, internal, invalid, locked, project, scan, store};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture, params},
};
use rusqlite::params as sql;
use serde_json::{Value, json};

fn text<'a>(p: &'a Value, key: &str) -> &'a str {
    p[key].as_str().unwrap_or_default()
}
fn url(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}
fn forbidden_executor(ctx: &Ctx, op: &str) -> Result<(), CoreError> {
    if project::executor(ctx)
        && matches!(
            op,
            "canvas.project.close" | "canvas.board.remove" | "canvas.board.restore"
        )
    {
        return Err(err(
            Code::NotAllowed,
            "PACER_ROLE=executor: closing a canvas project and removing or restoring a board are for the person and the planner.",
        ));
    }
    Ok(())
}
pub(crate) fn board<'a>(
    state: &'a Value,
    p: &Value,
    default: &str,
) -> Result<&'a Value, CoreError> {
    let wanted = p["view"].as_str().unwrap_or(default);
    state["boards"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|b| b["id"] == p["board"] && b["view"] == wanted)
        .or_else(|| {
            if p.get("view").is_none() {
                state["boards"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|b| b["id"] == p["board"] && b["view"] == "base")
            } else {
                None
            }
        })
        .ok_or_else(|| err(Code::NotFound, "unknown board"))
}
fn handle(
    ctx: &Ctx,
    op: &str,
    p: Value,
    ticket: Option<crate::check::GateTicket>,
) -> Result<Value, CoreError> {
    forbidden_executor(ctx, op)?;
    if op == "canvas.project.open" || op == "canvas.project.create" {
        let path = project::require_absolute(text(&p, "path"))?;
        project::allowed(ctx, path)?;
        let id = locked(ctx, || {
            if op.ends_with("create") {
                files::mkdir(&files::ancestor(path)?)?;
            }
            let root = path
                .canonicalize()
                .map_err(|_| err(Code::NotFound, "project folder not found"))?;
            if !root.is_dir() {
                return Err(invalid("project path must be a folder"));
            }
            project::allowed(ctx, &root)?;
            if op.ends_with("create") && std::fs::symlink_metadata(root.join("canvas.json")).is_ok()
            {
                return Err(err(
                    Code::Conflict,
                    "this folder already has a canvas.json; open it instead",
                ));
            }
            if op.ends_with("open")
                && files::read(&root, "canvas.json", files::BOARD_LIMIT)
                    .is_err_and(|e| e.code == Code::NotFound)
            {
                return Err(err(
                    Code::NotFound,
                    "this folder has no canvas.json; create it first",
                ));
            }
            let db = store::db(ctx)?;
            let id = project::open(
                ctx,
                &db,
                &root,
                if op.ends_with("create") {
                    Some(text(&p, "name"))
                } else {
                    None
                },
            )?;
            if op.ends_with("create") {
                let project = store::project(&db, &id)?;
                project::write_index(
                    &db,
                    &id,
                    project["rev"].as_i64(),
                    &root,
                    project["root"].as_str() == root.to_str(),
                    &json!({"v":1,"name":p["name"],"boards":[]}),
                )?;
            }
            Ok(id)
        })?;
        crate::watch::changed();
        let state = scan::state(ctx, &id)?;
        let db = store::db(ctx)?;
        let (_, _, task) = project::access(ctx, &store::project(&db, &id)?)?;
        return Ok(project::scoped(state, task.as_deref()));
    }
    if op == "canvas.project.list" {
        let db = store::db(ctx)?;
        let mut projects = Vec::new();
        for id in store::ids(&db)? {
            let result = store::project(&db, &id).and_then(|row| {
                project::access(ctx, &row)?;
                scan::state(ctx, &id)
            });
            match result {
                Ok(state) => projects.push(project::summary(&state)),
                Err(error) => eprintln!("canvas project {id}: {error}"),
            }
        }
        return Ok(json!({"projects":projects}));
    }
    let id = text(&p, "id");
    if op == "canvas.finding.list" {
        project::access(ctx, &store::project(&store::db(ctx)?, id)?)?;
    }
    let state = scan::state(ctx, id)?;
    let (root, view, task) = project::access(ctx, &state["project"])?;
    let state = project::scoped(state, task.as_deref());
    match op {
        "canvas.project.get" => {
            let mut state = state;
            state["attachments"] = json!(
                crate::attach::list(&crate::comments::db(ctx)?, id)?
                    .into_iter()
                    .filter(|a| project::visible(task.as_deref(), text(a, "view")))
                    .map(|a| crate::attach::public(ctx, a))
                    .collect::<Result<Vec<_>, _>>()?
            );
            state["preview_base"] = json!(format!(
                "/canvas-preview/{}/",
                state["project"]["token"].as_str().unwrap_or_default()
            ));
            return Ok(state);
        }
        "canvas.project.close" => {
            scan::close(ctx, id)?;
            return Ok(json!({"closed":true}));
        }
        "canvas.finding.list" => {
            if p["view"]
                .as_str()
                .is_some_and(|v| !project::visible(task.as_deref(), v))
            {
                return Err(err(Code::NotFound, "unknown view"));
            }
            return Ok(json!({"findings":crate::check::list(ctx,id,&state,&p)?}));
        }
        "canvas.board.list" => return Ok(json!({"boards":state["boards"]})),
        "canvas.board.get" => {
            let mut b = board(&state, &p, &view)?.clone();
            b["preview_url"] = json!(format!(
                "/canvas-preview/{}/{}/{}",
                state["project"]["token"].as_str().unwrap_or_default(),
                url(text(&b, "view")),
                text(&b, "file")
                    .split(['/', '\\'])
                    .map(url)
                    .collect::<Vec<_>>()
                    .join("/")
            ));
            return Ok(b);
        }
        "canvas.board.revisions" => {
            let b = board(&state, &p, "base")?;
            let db = store::db(ctx)?;
            let rows = store::revisions(&db, id, text(b, "file"), p["view"].as_str())?
                .into_iter()
                .filter(|r| {
                    project::visible(task.as_deref(), text(r, "view"))
                        && state["views"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .any(|v| v["view"] == r["view"])
                })
                .collect::<Vec<_>>();
            return Ok(json!({"revisions":rows}));
        }
        "canvas.project.export" => {
            let out = project::require_absolute(text(&p, "out"))?;
            project::allowed(ctx, out)?;
            return files::export(ctx, id, &root, out, task.as_deref());
        }
        _ => {}
    }
    if (op == "canvas.project.set"
        || (op == "canvas.board.set"
            && (p["status"] == "approved" || p["override_findings"] == true)))
        && !project::person(ctx)
    {
        return Err(err(
            Code::NotAllowed,
            if op == "canvas.project.set" {
                "Canvas project settings are for the person."
            } else if p["status"] == "approved" {
                "Setting a board's status to approved is for the person; agent callers cannot approve."
            } else {
                "Overriding a board's blocking findings is for the person; agent callers fix them instead."
            },
        ));
    }
    locked(ctx, || {
        let db = store::db(ctx)?;
        let project = store::project(&db, id)?;
        let (root, view, _) = project::access(ctx, &project)?;
        if op == "canvas.project.set" {
            if p["forget_check_kinds"] == true {
                db.execute("DELETE FROM canvas_check_kinds WHERE project_id=?", [id])
                    .map_err(internal)?;
            }
            if let Some(mode) = p["send_mode"].as_str() {
                db.execute(
                    "UPDATE canvas_projects SET send_mode=? WHERE id=?",
                    sql![mode, id],
                )
                .map_err(internal)?;
            }
            return Ok(());
        }
        // Rescan while holding the mutation lock so an external index edit wins expect_rev.
        let fresh = scan::scan(ctx, &db, id)?;
        store::expect(&fresh["project"], p["expect_rev"].as_i64())?;
        let mut index = files::index(&root)?;
        let pos = index["boards"]
            .as_array()
            .and_then(|bs| bs.iter().position(|b| b["id"] == p["board"]))
            .ok_or_else(|| err(Code::NotFound, "unknown board"))?;
        let file = text(&index["boards"][pos], "file").to_owned();
        match op {
            "canvas.board.set" => {
                if p.get("override_findings").is_some()
                    && !matches!(p["status"].as_str(), Some("ready" | "approved"))
                {
                    return Err(invalid(
                        "override_findings applies when the status is set to ready or approved",
                    ));
                }
                if let Some(t) = &ticket {
                    let hash = files::hash(&files::read(&root, &file, files::BOARD_LIMIT)?);
                    let key = crate::report::content_key(ctx, id, &view, &root, &file, &hash)?;
                    if hash != t.hash || key != t.key || view != t.view {
                        return Err(err(
                            Code::Conflict,
                            "the board changed while it was checked",
                        ));
                    }
                }
                let approved = if p["status"] == "approved" {
                    let bytes = files::read(&root, &file, files::BOARD_LIMIT).map_err(|error| {
                        if error.code == Code::TooLarge {
                            err(
                                Code::TooLarge,
                                format!(
                                    "{file} is larger than {} bytes and cannot be approved",
                                    files::BOARD_LIMIT
                                ),
                            )
                        } else {
                            invalid(format!("{file} cannot be read, so it cannot be approved"))
                        }
                    })?;
                    Some(files::hash(&bytes))
                } else {
                    None
                };
                let b = &mut index["boards"][pos];
                for key in ["title", "x", "y", "w", "h", "status"] {
                    if let Some(value) = p.get(key) {
                        b[key] = value.clone();
                    }
                }
                for (key, wire) in [
                    ("section", "section"),
                    ("viewport", "viewport"),
                    ("variantOf", "variant_of"),
                ] {
                    if let Some(value) = p.get(wire) {
                        if value.is_null() {
                            b.as_object_mut().map(|b| b.remove(key));
                        } else {
                            b[key] = value.clone();
                        }
                    }
                }
                index = crate::schema::validate(index)?;
                project::write_index(
                    &db,
                    id,
                    p["expect_rev"].as_i64(),
                    &root,
                    view == "base",
                    &index,
                )?;
                if let Some(t) = &ticket
                    && t.override_blocks
                {
                    crate::findings::override_content(ctx, id, &view, text(&p, "board"), &t.key)?;
                }
                if view == "base" {
                    if let Some(hash) = approved {
                        db.execute("INSERT INTO canvas_approvals(project_id,board,hash,at) VALUES(?,?,?,?) ON CONFLICT(project_id,board) DO UPDATE SET hash=excluded.hash,at=excluded.at",sql![id,text(&p,"board"),hash,ctx.now*1000.0]).map_err(internal)?;
                    } else if p.get("status").is_some() {
                        db.execute(
                            "DELETE FROM canvas_approvals WHERE project_id=? AND board=?",
                            sql![id, text(&p, "board")],
                        )
                        .map_err(internal)?;
                    }
                }
            }
            "canvas.board.remove" => {
                index["boards"].as_array_mut().map(|bs| bs.remove(pos));
                for b in index["boards"].as_array_mut().into_iter().flatten() {
                    if b["variantOf"] == p["board"] {
                        b.as_object_mut().map(|b| b.remove("variantOf"));
                    }
                }
                project::write_index(
                    &db,
                    id,
                    p["expect_rev"].as_i64(),
                    &root,
                    view == "base",
                    &index,
                )?;
                db.execute(
                    "DELETE FROM canvas_approvals WHERE project_id=? AND board=?",
                    sql![id, text(&p, "board")],
                )
                .map_err(internal)?;
            }
            "canvas.board.restore" => {
                let hash = text(&p, "hash");
                if !store::revisions(&db, id, &file, Some("base"))?
                    .iter()
                    .any(|r| r["hash"] == hash)
                {
                    return Err(err(Code::NotFound, "no base revision with that hash"));
                }
                let bytes = store::blob(ctx, hash)
                    .ok_or_else(|| err(Code::NotFound, "revision content is missing or damaged"))?;
                let anchor = crate::jail::root(&root)?;
                store::bump(&db, id, p["expect_rev"].as_i64())?;
                crate::jail::restore(&anchor, &file, &bytes)?;
                store::revision(ctx, &db, id, &view, &file, &bytes, "restore")?;
            }
            _ => return Err(invalid("unknown canvas operation")),
        }
        Ok(())
    })?;
    if op == "canvas.project.set" && p["forget_check_kinds"] == true {
        crate::check::checkers(ctx, id)?;
    }
    if op == "canvas.board.remove" && view == "base" {
        crate::report::forget(ctx, id, Some(text(&p, "board")));
    }
    Ok(project::scoped(scan::state(ctx, id)?, task.as_deref()))
}
fn clean_params(op: &str, mut value: Value) -> Result<Value, CoreError> {
    let suffix = op.strip_prefix("canvas.").unwrap_or_default();
    let fields: &[&str] = match suffix {
        "project.open" => &["path"],
        "project.create" => &["path", "name"],
        "project.list" => &[],
        "project.set" => &["id", "send_mode", "forget_check_kinds"],
        "project.export" => &["id", "out"],
        "board.get" | "board.revisions" => &["id", "board", "view"],
        "board.list" => &["id"],
        "finding.list" => &["id", "board", "view", "severity"],
        "check.run" => &["id", "board", "view"],
        "board.report" | "board.screenshot" => &["id", "board", "view", "viewport", "theme"],
        "board.set" => &[
            "id",
            "board",
            "expect_rev",
            "title",
            "x",
            "y",
            "w",
            "h",
            "section",
            "status",
            "viewport",
            "variant_of",
            "override_findings",
        ],
        "board.remove" => &["id", "board", "expect_rev"],
        "board.restore" => &["id", "board", "hash", "expect_rev"],
        _ => &["id"],
    };
    if let Some(map) = value.as_object_mut() {
        map.retain(|k, _| fields.contains(&k.as_str()));
    }
    if value
        .get("expect_rev")
        .is_some_and(|v| v.as_i64().is_none_or(|n| n < 0))
    {
        return Err(invalid("expect_rev must be a nonnegative integer"));
    }
    for key in ["w", "h"] {
        if value
            .get(key)
            .is_some_and(|v| v.as_f64().is_none_or(|n| n <= 0.0 || !n.is_finite()))
        {
            return Err(invalid(format!("{key} must be positive")));
        }
    }
    Ok(value)
}
macro_rules! op {
    ($name:ident,$wire:literal,$ty:ident) => {
        pub fn $name(ctx: &Ctx, value: Value) -> OpFuture<'_> {
            Box::pin(async move {
                let value = if value.is_null() { json!({}) } else { value };
                let value = clean_params($wire, value)?;
                let _: pacer_canvas_protocol::$ty = params(value.clone())?;
                let ticket = if $wire == "canvas.board.set" {
                    crate::check::gate(ctx, &value).await?
                } else {
                    None
                };
                handle(ctx, $wire, value, ticket)
            })
        }
    };
}
op!(project_open, "canvas.project.open", CanvasProjectOpenParams);
op!(
    project_create,
    "canvas.project.create",
    CanvasProjectCreateParams
);
op!(
    project_close,
    "canvas.project.close",
    CanvasProjectCloseParams
);
op!(project_get, "canvas.project.get", CanvasProjectGetParams);
op!(project_list, "canvas.project.list", CanvasProjectListParams);
op!(project_set, "canvas.project.set", CanvasProjectSetParams);
op!(
    project_export,
    "canvas.project.export",
    CanvasProjectExportParams
);
op!(board_get, "canvas.board.get", CanvasBoardGetParams);
op!(board_list, "canvas.board.list", CanvasBoardListParams);
op!(board_set, "canvas.board.set", CanvasBoardSetParams);
op!(board_remove, "canvas.board.remove", CanvasBoardRemoveParams);
op!(
    board_revisions,
    "canvas.board.revisions",
    CanvasBoardRevisionsParams
);
op!(
    board_restore,
    "canvas.board.restore",
    CanvasBoardRestoreParams
);

op!(finding_list, "canvas.finding.list", CanvasFindingListParams);
pub fn check_run(ctx: &Ctx, value: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let p = clean_params("canvas.check.run", value)?;
        let _: pacer_canvas_protocol::CanvasCheckRunParams = params(p.clone())?;
        let id = text(&p, "id");
        let (_, view, task) = project::access(ctx, &store::project(&store::db(ctx)?, id)?)?;
        let state = scan::state(ctx, id)?;
        let state = project::scoped(state, task.as_deref());
        if p["view"]
            .as_str()
            .is_some_and(|v| !project::visible(task.as_deref(), v))
        {
            return Err(err(Code::NotFound, "unknown view"));
        }
        let targets = if p.get("board").is_some() {
            vec![board(&state, &p, &view)?.clone()]
        } else {
            state["boards"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|b| !b["hash"].is_null() && p.get("view").is_none_or(|v| v == &b["view"]))
                .cloned()
                .collect()
        };
        let checks = crate::check::checkers(ctx, id)?;
        if checks.is_empty() {
            crate::check::drop_findings(ctx, id, None, None)?;
        } else {
            for group in targets.chunks(3) {
                let results = futures_util::future::join_all(
                    group
                        .iter()
                        .map(|b| crate::check::run(ctx, id, text(b, "view"), text(b, "id"))),
                )
                .await;
                for result in results {
                    result?;
                }
            }
        }
        let state = project::scoped(scan::state(ctx, id)?, task.as_deref());
        let findings = crate::check::list(ctx, id, &state, &json!({}))?
            .into_iter()
            .filter(|f| {
                targets
                    .iter()
                    .any(|b| b["id"] == f["board"] && b["view"] == f["view"])
            })
            .collect::<Vec<_>>();
        Ok(
            json!({"checked":if checks.is_empty(){0}else{targets.len()},"checkers":checks.iter().map(|c|&c.id).collect::<Vec<_>>(),"findings":findings}),
        )
    })
}

pub fn board_report(ctx: &Ctx, value: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let p = clean_params("canvas.board.report", value)?;
        let _: pacer_canvas_protocol::CanvasBoardReportParams = params(p.clone())?;
        let (_, view, task) =
            project::access(ctx, &store::project(&store::db(ctx)?, text(&p, "id"))?)?;
        let state = scan::state(ctx, text(&p, "id"))?;
        let state = project::scoped(state, task.as_deref());
        let b = board(&state, &p, &view)?;
        let viewport=p.get("viewport").cloned().unwrap_or_else(||json!({"w":match b["viewport"].as_str(){Some("phone")=>375,Some("tablet")=>768,Some("desktop")=>1440,_=>b["w"].as_f64().unwrap_or(1.0).round().clamp(1.0,4096.0) as i64},"h":b["h"].as_f64().unwrap_or(1.0).round().clamp(1.0,8192.0) as i64}));
        let (path, report) = crate::report::request(
            ctx,
            text(&p, "id"),
            text(b, "view"),
            text(b, "id"),
            viewport,
            p["theme"].as_str().unwrap_or("light"),
            std::time::Duration::from_secs(15),
        )
        .await?;
        Ok(
            json!({"path":path,"truncated":report["truncated"],"elements":report["elements"].as_array().map_or(0,Vec::len)}),
        )
    })
}

/// C6 exposes the screenshot operation even when the optional C5 renderer is
/// absent. Validate and scope the board before reporting that capability gap;
/// never forward a core-off request to a nonexistent TypeScript process.
pub fn board_screenshot_unavailable(ctx: &Ctx, value: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let p = clean_params("canvas.board.screenshot", value)?;
        let _: pacer_canvas_protocol::CanvasBoardScreenshotParams = params(p.clone())?;
        let mut get = json!({"id":p["id"],"board":p["board"]});
        if let Some(view) = p.get("view") {
            get["view"] = view.clone();
        }
        board_get(ctx, get).await?;
        Err(err(
            Code::Unavailable,
            "no_renderer: canvas screenshot renderer is unavailable in this build",
        )
        .data(serde_json::Map::from_iter([(
            "reason".into(),
            json!("no_renderer"),
        )])))
    })
}
