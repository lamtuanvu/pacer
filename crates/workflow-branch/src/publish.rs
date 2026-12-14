//! Gated, recoverable publication; TypeScript workflow/publish.ts is the oracle.
use crate::{
    branch,
    model::{RunRow, StepKey},
    ports::Store,
    publish_hold as hold, publish_process as process,
};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_workflow::defs::internal;
use rusqlite::{Connection, params};
use serde_json::{Value, json};

pub struct Input {
    pub draft: bool,
    pub title: String,
    pub body: String,
    pub expect_rev: i64,
}
fn err(code: Code, message: impl Into<String>) -> CoreError {
    CoreError::new(code, message.into())
}
fn unavailable(message: impl Into<String>) -> CoreError {
    err(Code::Unavailable, message)
}
fn denied(message: impl Into<String>) -> CoreError {
    err(Code::NotAllowed, message)
}
fn trim_js(s: &str) -> &str {
    s.trim_matches(|c| {
        matches!(
            c,
            '\u{0009}'..='\u{000d}'
                | '\u{0020}'
                | '\u{00a0}'
                | '\u{1680}'
                | '\u{2000}'..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
        )
    })
}

fn first(s: &str) -> &str {
    s.trim().lines().next().unwrap_or("")
}
fn cap(s: &str) -> String {
    s.chars().take(4096).collect()
}
impl Input {
    pub fn validate_text(title: &str, body: &str) -> Result<(), CoreError> {
        if trim_js(title).is_empty() || title.encode_utf16().count() > 256 {
            return Err(err(Code::InvalidInput, "title must be 1..256 characters"));
        }
        if title.starts_with('-') {
            return Err(err(Code::InvalidInput, "title must not start with '-'"));
        }
        if title.chars().any(|c| c <= '\u{1f}' || c == '\u{7f}') {
            return Err(err(
                Code::InvalidInput,
                "title must not contain control characters",
            ));
        }
        if body.len() > 60 * 1024 {
            return Err(err(Code::InvalidInput, "body must be at most 61440 bytes"));
        }
        Ok(())
    }
}
pub fn branch_tip(ctx: &Ctx, run: &RunRow) -> Result<String, CoreError> {
    let branch = run
        .branch
        .as_deref()
        .ok_or_else(|| unavailable("cannot read branch tip for publish approval"))?;
    let got = branch::git(
        ctx,
        &run.repo,
        &["rev-parse", "--verify", &format!("refs/heads/{branch}")],
        10,
    )?;
    let sha = got.stdout.trim().to_ascii_lowercase();
    if got.code != 0 || !branch::is_sha(&sha) {
        return Err(unavailable(format!(
            "cannot read branch tip: {}",
            first(&got.stderr)
        )));
    }
    Ok(sha)
}
pub fn approve<S: Store>(
    ctx: &Ctx,
    db: &Connection,
    of: &RunRow,
    key: &StepKey,
    answer: &str,
) -> Result<(), CoreError> {
    if ctx
        .env
        .get("PACER_RUN_GRANT")
        .is_some_and(|s| !s.is_empty())
    {
        return Err(denied("publish approval requires a person"));
    }
    if generated::<S>(db, of)? {
        return Ok(());
    }
    let run = branch::owner::<S>(db, of)?;
    let tip = branch_tip(ctx, &run)?;
    let mut key = key.clone();
    key.run_id = run.id;
    hold::record(
        db,
        &key,
        "person",
        "publish_approved",
        answer,
        &format!("approves: publish tip={tip}"),
        ctx.now,
    )
}
fn gate(ctx: &Ctx, db: &Connection, run: &RunRow, draft: bool) -> Result<bool, CoreError> {
    if run.branch.is_none() {
        return Err(err(
            Code::InvalidInput,
            format!("run {} has no branch to publish", run.id),
        ));
    }
    if run
        .conflict
        .as_deref()
        .and_then(|s| serde_json::from_str::<Vec<Value>>(s).ok())
        .is_some_and(|v| !v.is_empty())
    {
        return Err(denied("run has an unresolved conflict task"));
    }
    let approved = || -> Result<(), CoreError> {
        let ds = hold::decisions(db, &run.id)?;
        let approval = ds
            .iter()
            .rfind(|d| d.kind == "publish_approved" && d.actor == "person")
            .ok_or_else(|| denied("publishing requires a must approval or draft opt-in"))?;
        let current = branch_tip(ctx, run)?;
        if let Some(tip) = hold::tip(&approval.reason) {
            if tip != current {
                return Err(denied("publish approval is for a different run branch tip"));
            }
        } else {
            let branch = run.branch.as_deref().unwrap_or("");
            let got = branch::git(
                ctx,
                &run.repo,
                &["log", "-1", "--format=%ct", &format!("refs/heads/{branch}")],
                10,
            )?;
            let ct = got.stdout.trim().parse::<f64>().map_err(|_| {
                unavailable(format!(
                    "cannot read branch tip time: {}",
                    first(&got.stderr)
                ))
            })?;
            if got.code != 0 || !ct.is_finite() {
                return Err(unavailable(format!(
                    "cannot read branch tip time: {}",
                    first(&got.stderr)
                )));
            }
            if approval.at.floor() <= ct {
                return Err(denied(
                    "publish approval is older than the run branch's last change",
                ));
            }
        }
        Ok(())
    };
    match approved() {
        Ok(()) => Ok(false),
        Err(_) if run.publish_opt_in.as_deref() == Some("draft") && draft => Ok(true),
        Err(mut error) => {
            if let Some(url) = &run.pr_url {
                error.message = format!(
                    "the run branch has work that was not pushed to {url}: {}. {}",
                    error.message,
                    by_hand(run)
                );
            }
            Err(error)
        }
    }
}
fn by_hand(run: &RunRow) -> String {
    run.branch
        .as_ref()
        .map(|b| format!("To publish it yourself, run: git push origin {b}"))
        .unwrap_or_else(|| "To publish it yourself, push the approved tip".into())
}
fn https(url: &str) -> Result<String, CoreError> {
    let url = trim_js(url);
    if !url
        .get(..8)
        .is_some_and(|s| s.eq_ignore_ascii_case("https://"))
    {
        return Err(unavailable("gh returned a non-https PR URL"));
    }
    Ok(url.into())
}
struct Pr {
    url: String,
    state: String,
    draft: bool,
    tip: Option<String>,
}
fn pr(v: &Value, fallback: Option<&str>) -> Option<Pr> {
    Some(Pr {
        url: v["url"].as_str().or(fallback)?.to_owned(),
        state: v["state"].as_str()?.to_ascii_uppercase(),
        draft: v["isDraft"].as_bool()?,
        tip: v["headRefOid"]
            .as_str()
            .map(str::to_ascii_lowercase)
            .filter(|s| branch::is_sha(s)),
    })
}
fn gh_json(ctx: &Ctx, run: &RunRow, args: &[&str], what: &str) -> Result<Value, CoreError> {
    let got = process::run(ctx, &run.id, args, "", 30)?;
    if got.code == 0
        && let Ok(v) = serde_json::from_str(&got.stdout)
    {
        return Ok(v);
    }
    let fallback = format!("gh exit {}", got.code);
    Err(unavailable(format!(
        "cannot confirm {what}, so nothing was pushed: {}",
        cap(if first(&got.stderr).is_empty() {
            &fallback
        } else {
            first(&got.stderr)
        })
    )))
}
fn required(ctx: &Ctx, db: &Connection, run: &RunRow) -> Result<Option<String>, CoreError> {
    if let Some(d) = hold::unpaid(db, &run.id)?
        && let Some(t) = hold::tip(&d.reason)
    {
        return Ok(Some(t));
    }
    if let Ok(t) = branch_tip(ctx, run) {
        return Ok(Some(t));
    }
    Ok(hold::decisions(db, &run.id)?
        .iter()
        .rfind(|d| d.kind == "published")
        .and_then(|d| hold::tip(&d.reason)))
}
fn confirm(ctx: &Ctx, db: &Connection, run: &RunRow) -> Result<Option<String>, CoreError> {
    let Some(url) = run.pr_url.as_deref() else {
        return Ok(None);
    };
    process::require_gh(ctx)?;
    let value = gh_json(
        ctx,
        run,
        &["publish-pr-view"],
        &format!("the state of {url}"),
    )?;
    let pr = pr(&value, Some(url)).ok_or_else(|| {
        unavailable(format!(
            "cannot confirm the state of {url}, so nothing was published"
        ))
    })?;
    let required = required(ctx, db, run)?;
    let local = branch_tip(ctx, run).ok();
    match pr.state.as_str() {
        "CLOSED" => Err(denied(format!(
            "{url} is closed: it does not count as published. {}",
            by_hand(run)
        ))),
        "MERGED" => {
            if required.is_some() && pr.tip == required && (local.is_none() || local == required) {
                return Ok(required);
            }
            Err(denied(format!(
                "{url} is merged: the later work was not pushed. {}",
                by_hand(run)
            )))
        }
        "OPEN" => {
            let Some(tip) = required else {
                return Ok(None);
            };
            if local.is_some_and(|t| t != tip) {
                return Ok(None);
            }
            if let Some(head) = pr.tip {
                return Ok((head == tip).then_some(tip));
            }
            if run.branch.is_none() {
                return Ok(None);
            }
            let got = process::run(ctx, &run.id, &["publish-remote"], "", 60)?;
            if got.code != 0 {
                return Err(unavailable(format!(
                    "cannot confirm that {url} has the run branch's latest work: {}",
                    if first(&got.stderr).is_empty() {
                        format!("git ls-remote exit {}", got.code)
                    } else {
                        first(&got.stderr).to_owned()
                    }
                )));
            }
            Ok((got
                .stdout
                .split_whitespace()
                .next()
                .map(str::to_ascii_lowercase)
                .as_deref()
                == Some(&tip))
            .then_some(tip))
        }
        _ => Err(unavailable(format!(
            "cannot confirm the state of {url}, so nothing was published"
        ))),
    }
}
fn published_draft(reason: &str) -> bool {
    regex::Regex::new(r"(?-u:\bdraft=true\b)").is_ok_and(|re| re.is_match(reason))
}
fn already<S: Store>(
    db: &Connection,
    run: &RunRow,
    tip: &str,
    now: f64,
) -> Result<Value, CoreError> {
    let url = run
        .pr_url
        .as_deref()
        .ok_or_else(|| internal("missing PR"))?;
    if hold::unpaid(db, &run.id)?.is_some() {
        let draft = hold::decisions(db, &run.id)?
            .iter()
            .rfind(|d| d.kind == "published")
            .is_some_and(|d| published_draft(&d.reason));
        published(db, run, url, tip, draft, now)?;
    }
    Ok(json!({"pr_url":url,"run":S::entity_value(&S::require_run(db,&run.id)?)}))
}
fn published(
    db: &Connection,
    run: &RunRow,
    url: &str,
    tip: &str,
    draft: bool,
    now: f64,
) -> Result<(), CoreError> {
    hold::record(
        db,
        &StepKey {
            run_id: run.id.clone(),
            step_id: "publish".into(),
            attempt: 1,
            branch: String::new(),
        },
        "engine",
        "published",
        url,
        &format!("tip={tip} draft={draft}"),
        now,
    )
}
fn slug(ctx: &Ctx, run: &RunRow) -> Result<String, CoreError> {
    let got = process::run(ctx, &run.id, &["publish-slug"], "", 10)?;
    if got.code != 0 {
        return Ok(String::new());
    }
    let re =
        regex::Regex::new(r"(?i)(?:github\.com[:/]|git@[^:]+:|[:/])([^/]+)/([^/]+?)(?:\.git)?$")
            .map_err(internal)?;
    Ok(re
        .captures(got.stdout.trim())
        .map(|m| format!("{}/{}", &m[1], &m[2]))
        .unwrap_or_default())
}
fn existing(ctx: &Ctx, run: &RunRow, slug: &str) -> Result<Option<String>, CoreError> {
    let got = process::run(ctx, &run.id, &["publish-pr-list", slug], "", 30)?;
    if got.code != 0 {
        return Ok(None);
    }
    if let Ok(v) = serde_json::from_str::<Value>(&got.stdout)
        && let Some(url) = v.get(0).and_then(|v| v["url"].as_str())
    {
        return https(url).map(Some);
    }
    let token = got.stdout.split_whitespace().next().unwrap_or("");
    if token
        .get(..8)
        .is_some_and(|s| s.eq_ignore_ascii_case("https://"))
    {
        https(token).map(Some)
    } else {
        Ok(None)
    }
}
fn pushable(
    ctx: &Ctx,
    db: &Connection,
    run: &RunRow,
    draft_only: bool,
    slug: &str,
) -> Result<Option<Pr>, CoreError> {
    let only_draft = |url: &str| {
        denied(format!(
            "the draft opt-in only publishes to a draft pull request, and {url} is not one (or cannot be confirmed as one): nothing was pushed. {}",
            by_hand(run)
        ))
    };
    if let Some(url) = run.pr_url.as_deref() {
        let value = gh_json(
            ctx,
            run,
            &["publish-pr-pushable"],
            &format!("the state of {url}"),
        )?;
        let pr = pr(&value, Some(url)).ok_or_else(|| {
            unavailable(format!(
                "cannot confirm the state of {url}, so nothing was pushed"
            ))
        })?;
        if pr.state != "OPEN" {
            return Err(denied(format!(
                "{url} is {}: the later work was not pushed. {}",
                pr.state.to_ascii_lowercase(),
                by_hand(run)
            )));
        }
        let was_draft = hold::decisions(db, &run.id)?
            .iter()
            .rfind(|d| d.kind == "published")
            .is_some_and(|d| published_draft(&d.reason));
        if draft_only && !(pr.draft && was_draft) {
            return Err(only_draft(url));
        }
        return Ok(Some(pr));
    }
    if draft_only {
        let value = gh_json(
            ctx,
            run,
            &["publish-pr-drafts", slug],
            "that the branch has no ready pull request",
        )?;
        let list = value.as_array().ok_or_else(|| {
            unavailable(
                "cannot confirm that the branch has no ready pull request, so nothing was pushed",
            )
        })?;
        for value in list {
            let pr = pr(value, None);
            if !pr.as_ref().is_some_and(|p| p.draft) {
                return Err(only_draft(
                    pr.as_ref()
                        .map(|p| p.url.as_str())
                        .unwrap_or("an open pull request of the branch"),
                ));
            }
        }
    }
    Ok(None)
}
fn push_reason(stderr: &str, stdout: &str, code: i32) -> String {
    let text = format!("{stderr}\n{stdout}");
    let lines = text
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();
    let preferred = lines.iter().find(|s| {
        !s.starts_with("To ")
            && ["rejected", "non-fast-forward", "failed to push", "error:"]
                .iter()
                .any(|word| s.to_ascii_lowercase().contains(word))
    });
    cap(preferred
        .copied()
        .or_else(|| lines.iter().copied().find(|s| !s.starts_with("To ")))
        .unwrap_or(&format!("git push exit {code}"))
        .trim_start_matches('!')
        .trim()
        .trim_start_matches("error: "))
}
pub fn publish<S: Store>(ctx: &Ctx, id: &str, input: &Input) -> Result<Value, CoreError> {
    Input::validate_text(&input.title, &input.body)?;
    let mut db = S::open(ctx)?;
    let asked = S::require_run(&db, id)?;
    if asked.rev != input.expect_rev {
        return Err(err(
            Code::Conflict,
            format!("conflict: run {id} changed since rev {}", input.expect_rev),
        ));
    }
    crate::publish_adopt::require_adoption::<S>(ctx, &mut db, &asked)?;
    let run = branch::owner::<S>(&db, &S::require_run(&db, &asked.id)?)?;
    branch::prune_abandoned::<S>(ctx, &mut db, &run)?;
    branch::with_merge_lock(ctx, &run.id, || {
        let live = S::require_run(&db, &run.id)?;
        if live.rev != run.rev {
            return Err(err(Code::Conflict, "run changed"));
        }
        if let Some(tip) = confirm(ctx, &db, &live)? {
            return already::<S>(&db, &live, &tip, ctx.now);
        }
        let draft_only = gate(ctx, &db, &live, input.draft)?;
        let branch = live
            .branch
            .as_deref()
            .ok_or_else(|| err(Code::InvalidInput, "run has no branch to publish"))?;
        let base = live
            .base_ref
            .as_deref()
            .ok_or_else(|| err(Code::InvalidInput, "run has no branch to publish"))?;
        let count = branch::git(
            ctx,
            &live.repo,
            &[
                "rev-list",
                "--count",
                &format!(
                    "{}..refs/heads/{branch}",
                    live.base_sha.as_deref().unwrap_or(base)
                ),
            ],
            15,
        )?;
        if count.code == 0 && count.stdout.trim() == "0" {
            return Err(denied(
                "the run branch has no commits beyond its base: nothing to publish",
            ));
        }
        branch::integration_under_lock::<S>(ctx, &db, &live)?;
        process::require_gh(ctx)?;
        let slug = slug(ctx, &live)?;
        let stored = pushable(ctx, &db, &live, draft_only, &slug)?;
        let pushed = process::run(ctx, &live.id, &["publish-push"], "", 120)?;
        if pushed.code != 0 {
            return Err(unavailable(push_reason(
                &pushed.stderr,
                &pushed.stdout,
                pushed.code,
            )));
        }
        let mut url = if live.pr_url.is_some() {
            live.pr_url.clone()
        } else {
            existing(ctx, &live, &slug)?
        };
        let mut draft = stored
            .as_ref()
            .map(|p| p.draft)
            .unwrap_or(url.is_some() && draft_only);
        if url.is_none() {
            draft = input.draft;
            let created = process::run(
                ctx,
                &live.id,
                &[
                    "publish-pr-create",
                    if input.draft { "true" } else { "false" },
                    &input.title,
                    &slug,
                ],
                &input.body,
                120,
            )?;
            if created.code != 0 {
                url = existing(ctx, &live, &slug)?;
                draft = false;
                if url.is_none() {
                    let fallback = format!("gh pr create exit {}", created.code);
                    return Err(unavailable(cap(if !first(&created.stderr).is_empty() {
                        first(&created.stderr)
                    } else if !first(&created.stdout).is_empty() {
                        first(&created.stdout)
                    } else {
                        &fallback
                    })));
                }
            } else {
                if let Some(token) = created
                    .stdout
                    .split_whitespace()
                    .find(|s| s.contains("://"))
                {
                    url = Some(https(token)?);
                } else {
                    url = existing(ctx, &live, &slug)?;
                }
                if url.is_none() {
                    return Err(unavailable("gh pr create succeeded without a PR URL"));
                }
            }
        }
        let url = https(url.as_deref().ok_or_else(|| internal("missing PR URL"))?)?;
        let changed = db.execute(
            "UPDATE workflow_runs SET pr_url=?,meaningful_at=CASE WHEN pr_url IS NULL OR pr_url='' OR pr_url!=? THEN ? ELSE meaningful_at END WHERE id=? AND (pr_url IS NULL OR pr_url='' OR pr_url=?)",
            params![url, url, ctx.now, live.id, url],
        ).map_err(internal)?;
        if changed == 0 {
            return Err(err(
                Code::Conflict,
                format!("conflict: run {} already has a different PR URL", live.id),
            ));
        }
        let tip = branch_tip(ctx, &live)?;
        published(&db, &live, &url, &tip, draft, ctx.now)?;
        Ok(json!({"pr_url":url,"run":S::entity_value(&S::require_run(&db,&live.id)?)}))
    })
}

pub fn adopt_generated<S: Store>(
    ctx: &Ctx,
    db: &mut Connection,
    run: &RunRow,
) -> Result<bool, CoreError> {
    crate::publish_adopt::adopt::<S>(ctx, db, run)
}

/// Transaction-safe check: Git adoption must finish before generated-child settlement.
pub fn adoption_pending<S: Store>(db: &Connection, run: &RunRow) -> Result<bool, CoreError> {
    Ok(!crate::publish_adopt::pending::<S>(db, run)?.is_empty())
}

#[cfg(test)]
#[path = "publish/tests.rs"]
mod tests;

pub fn adopt_for_answer<S: Store>(
    ctx: &Ctx,
    db: &mut Connection,
    run: &RunRow,
    step: &str,
    answer: &str,
    rev: i64,
) -> Result<(), CoreError> {
    if run.rev != rev {
        return Err(err(Code::Conflict, "run changed"));
    }
    if generated::<S>(db, run)? {
        return Ok(());
    }
    if S::load_def(db, run)?.is_some_and(|d| matches!(d.steps.get(step), Some(pacer_workflow::schema::StepDef::Human(h)) if h.approves.as_deref()==Some("publish") && (answer=="approve" || (h.question.kind==pacer_workflow::schema::QuestionKind::YesNo && answer.trim().eq_ignore_ascii_case("yes"))))) { crate::publish_adopt::require_adoption::<S>(ctx, db, run)?; }
    Ok(())
}

fn generated<S: Store>(db: &Connection, run: &RunRow) -> Result<bool, CoreError> {
    let mut run = run.clone();
    let mut seen = std::collections::HashSet::new();
    while let Some(parent) = run.parent_run_id.as_deref() {
        if !seen.insert(run.id.clone()) {
            return Err(internal("generated run parent cycle"));
        }
        let parent = S::require_run(db, parent)?;
        if S::load_def(db, &parent)?.is_some_and(|d| {
            run.parent_step.as_ref().is_some_and(|step| {
                matches!(
                    d.steps.get(step),
                    Some(pacer_workflow::schema::StepDef::Generate(_))
                )
            })
        }) {
            return Ok(true);
        }
        run = parent;
    }
    Ok(false)
}
