//! Canvas kinds: `canvas.kind.{list,enable,disable,start,build}` and `canvas.url.report`, answered
//! natively with the TypeScript core off (`src/canvas/kinds.ts`, `start.ts`, `build.ts` and the
//! handlers of `src/api/ops-canvas.ts`). The core names no kind; every kind comes from a plugin
//! manifest through the host snapshot, so bundled and folder plugins are listed alike.
//!
//! Starting a run is not here: `pacer-workflow-run` sits on the same layer, so the door that
//! starts it hands this crate a [`Runs`] to start with.
#![allow(clippy::result_large_err)]
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture, params},
};
use serde_json::{Value, json};
use std::path::PathBuf;

mod build;
mod kinds;
mod start;

pub use kinds::{KindPlugin, describe, kind_plugins};
pub use start::{normal_repo, slug_of};

/// A pattern written in this crate: constant text, so it always compiles (tests run every one).
#[allow(clippy::expect_used)]
pub(crate) fn regex(pattern: &str) -> regex::Regex {
    regex::Regex::new(pattern).expect("a constant pattern")
}
pub(crate) fn err(code: Code, text: impl Into<String>) -> CoreError {
    CoreError::new(code, text)
}
pub(crate) fn internal(e: impl std::fmt::Display) -> CoreError {
    err(Code::Internal, e.to_string())
}
pub(crate) fn invalid(text: impl Into<String>) -> CoreError {
    err(Code::InvalidInput, text)
}
pub(crate) fn conflict(text: impl Into<String>) -> CoreError {
    err(Code::Conflict, text)
}
pub(crate) fn not_found(text: impl Into<String>) -> CoreError {
    err(Code::NotFound, text)
}
/// JavaScript's string length (UTF-16 code units), which the TypeScript limits count.
pub(crate) fn utf16(text: &str) -> usize {
    text.encode_utf16().count()
}
/// `text.slice(0, max)` in UTF-16 units.
pub(crate) fn utf16_slice(text: &str, max: usize) -> String {
    String::from_utf16_lossy(&text.encode_utf16().take(max).collect::<Vec<_>>())
}

/// What a run is started with. A `seed` is the files its branch starts with (a build).
pub struct StartRequest {
    pub workflow: String,
    pub repo: String,
    pub brief: String,
    pub title: Option<String>,
    pub seed: Option<pacer_workflow_branch::seed::RunSeed>,
}

/// How the door starts a run on the person's behalf (`run.start`'s own path) and reads one back.
pub trait Runs: Sync {
    /// Starts the run and answers its row.
    fn start<'a>(&'a self, ctx: &'a Ctx, request: StartRequest) -> OpFuture<'a>;
    /// The row of a run that exists.
    fn row(&self, ctx: &Ctx, id: &str) -> Result<Value, CoreError>;
}

pub const KIND_REFUSAL: &str = "Turning a canvas kind on or off is for the person, in their own terminal (pacer canvas enable <kind>): it enables a plugin, lets planner sessions use its tools and installs its skill.";
pub const START_REFUSAL: &str = "Starting a run from a canvas kind is for the person: the run spends their agents' time. Agents inside a run never start another this way.";
pub const BUILD_REFUSAL: &str = "Starting a build run from approved boards is for the person (pacer canvas build <id> <board>...): it runs a workflow on their repository.";
pub const URL_REPORT_REFUSAL: &str = "Loading a built screen in a browser is for the person; agents verify a screen with the design plugin's verify tool.";
const EXECUTOR_REFUSAL: &str = "PACER_ROLE=executor: closing a canvas project, removing or restoring a board, and canvas kinds are for the person and the planner.";

/// `executorRefusal` then `personOnly` of `assertCanvasCall`: these operations are never an
/// executor's, and a caller that is not the person gets the operation's own refusal.
fn assert_call(
    ctx: &Ctx,
    executors_refused: bool,
    person_only: Option<&str>,
) -> Result<(), CoreError> {
    if executors_refused && pacer_canvas::project::executor(ctx) {
        return Err(err(Code::NotAllowed, EXECUTOR_REFUSAL));
    }
    if let Some(refusal) = person_only
        && !pacer_messaging_ops::msg_ops::is_human_caller(ctx)
    {
        return Err(err(Code::NotAllowed, refusal));
    }
    Ok(())
}

fn require_service() -> Result<(), CoreError> {
    if pacer_plugin_registry::serving_host().is_some() {
        Ok(())
    } else {
        Err(err(
            Code::NotAllowed,
            "This operation requires a running service",
        )
        .hint("Start pacer serve, or open the pacer app."))
    }
}

/// `requireProjectFiles`: the project's folder as the caller reaches it, and its row.
pub(crate) fn project_files(ctx: &Ctx, id: &str) -> Result<(PathBuf, Value), CoreError> {
    let db = pacer_canvas::store::db(ctx)?;
    let project = pacer_canvas::store::project(&db, id)?;
    let (root, _, _) = pacer_canvas::project::access(ctx, &project)?;
    Ok((root, project))
}

fn object(value: Value) -> Value {
    if value.is_null() { json!({}) } else { value }
}

/// `canvas.kind.list`.
pub async fn kind_list(ctx: &Ctx, value: Value) -> Result<Value, CoreError> {
    let _: pacer_canvas_protocol::CanvasKindListParams = params(object(value))?;
    assert_call(ctx, true, None)?;
    Ok(json!({"kinds": kinds::list(ctx)?}))
}

/// `canvas.kind.enable`: a preview changes nothing and is open to the planner.
pub async fn kind_enable(ctx: &Ctx, value: Value) -> Result<Value, CoreError> {
    let p: pacer_canvas_protocol::CanvasKindEnableParams = params(object(value))?;
    let p = serde_json::to_value(&p).map_err(internal)?;
    let preview = p["preview"] == true;
    assert_call(ctx, true, (!preview).then_some(KIND_REFUSAL))?;
    let kind = p["kind"].as_str().unwrap_or_default();
    if preview {
        return kinds::preview(ctx, kind);
    }
    kinds::enable(ctx, kind).await
}

/// `canvas.kind.disable`.
pub async fn kind_disable(ctx: &Ctx, value: Value) -> Result<Value, CoreError> {
    let p: pacer_canvas_protocol::CanvasKindDisableParams = params(object(value))?;
    let p = serde_json::to_value(&p).map_err(internal)?;
    assert_call(ctx, true, Some(KIND_REFUSAL))?;
    kinds::disable(ctx, p["kind"].as_str().unwrap_or_default()).await
}

/// `canvas.kind.start`.
pub async fn kind_start(ctx: &Ctx, value: Value, runs: &dyn Runs) -> Result<Value, CoreError> {
    let p: pacer_canvas_protocol::CanvasKindStartParams = params(object(value))?;
    let p = serde_json::to_value(&p).map_err(internal)?;
    assert_call(ctx, true, Some(START_REFUSAL))?;
    start::run(ctx, p, runs).await
}

/// `canvas.kind.build`.
pub async fn kind_build(ctx: &Ctx, value: Value, runs: &dyn Runs) -> Result<Value, CoreError> {
    let p: pacer_canvas_protocol::CanvasKindBuildParams = params(object(value))?;
    let p = serde_json::to_value(&p).map_err(internal)?;
    assert_call(ctx, true, Some(BUILD_REFUSAL))?;
    require_service()?;
    build::run(ctx, p, runs).await
}

/// Only `http:` on a loopback host with no user name or password (`assertLoopbackUrl`).
fn assert_loopback(url: &str) -> Result<(), CoreError> {
    let Some(rest) = url.strip_prefix("http://") else {
        let scheme = url.split_once(':').filter(|(s, _)| {
            !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b))
        });
        return Err(match scheme {
            Some((s, _)) => invalid(format!("{}: addresses are not verified", s.to_ascii_lowercase()))
                .hint("Only http://127.0.0.1:<port>/, http://[::1]:<port>/ and http://localhost:<port>/ are."),
            None => invalid("that is not a URL").hint("Give the address of the running screen, for example http://127.0.0.1:5173/"),
        });
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.contains('@') {
        return Err(invalid("the address has a user name or password").hint("Leave them out."));
    }
    let host = match authority.strip_prefix('[') {
        Some(inner) => inner.split(']').next().unwrap_or_default().to_owned(),
        None => authority
            .split(':')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase(),
    };
    if !matches!(host.as_str(), "127.0.0.1" | "::1" | "localhost") {
        return Err(invalid("only this machine's own loopback addresses are verified")
            .hint("Use http://127.0.0.1:<port>/, http://[::1]:<port>/ or http://localhost:<port>/; a LAN address or a name is never loaded."));
    }
    Ok(())
}

/// `canvas.url.report`: person only, needs the service and a known project and board. Pacer has no
/// headless browser in this build, so a valid request ends in `unavailable: no_renderer`, the answer
/// the TypeScript core gives on a machine without Chrome, Chromium, Edge or Brave.
pub async fn url_report(ctx: &Ctx, value: Value) -> Result<Value, CoreError> {
    let p: pacer_canvas_protocol::CanvasUrlReportParams = params(object(value))?;
    let p = serde_json::to_value(&p).map_err(internal)?;
    assert_call(ctx, false, Some(URL_REPORT_REFUSAL))?;
    require_service()?;
    let id = p["id"].as_str().unwrap_or_default();
    project_files(ctx, id)?;
    let board = p["board"].as_str().unwrap_or_default();
    pacer_canvas::ops::board_get(ctx, json!({"id": id, "board": board})).await?;
    assert_loopback(p["url"].as_str().unwrap_or_default())?;
    Err(err(
        Code::Unavailable,
        "no_renderer: canvas screenshot renderer is unavailable in this build",
    )
    .data(serde_json::Map::from_iter([(
        "reason".to_owned(),
        json!("no_renderer"),
    )])))
}
