//! Native, human-attended conversation tasks. The detached PTY host owns
//! process lifetime, so a service restart does not interrupt the agent.
#![allow(clippy::result_large_err)]
use crate::{
    conversation_launch,
    conversation_prepare::{self as preparation, Need},
    session_policy::{self, Amend, Asked},
};
use pacer_agent_sessions::Work;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
    lock::{LockError, LockOptions, with_lock, with_lock_async},
};
use pacer_sessions::{dirs::session_directory, run::read_run};
use pacer_store::{StoreError, TaskStore, attachments, conversations};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::Path;

pub(crate) fn internal(error: impl std::fmt::Display) -> CoreError {
    CoreError::new(Code::Internal, error.to_string())
}
pub(crate) fn invalid(message: impl Into<String>) -> CoreError {
    CoreError::new(Code::InvalidInput, message)
}
pub(crate) fn refused(message: impl Into<String>) -> CoreError {
    CoreError::new(Code::NotAllowed, message)
}
fn changed() -> CoreError {
    CoreError::new(Code::Conflict, "Session changed; refresh and try again")
}
pub(crate) fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}
pub(crate) fn store_error(error: StoreError) -> CoreError {
    match error {
        StoreError::Conflict => changed(),
        StoreError::Admission(message) => CoreError::new(Code::Conflict, message),
        other => internal(other),
    }
}

pub fn owns(op: &str) -> bool {
    matches!(
        op,
        "session.create"
            | "session.resume"
            | "session.end"
            | "session.prepare"
            | "session.draft.create"
            | "session.file.read"
            | "session.attachment.prepare"
    )
}

fn authorize(ctx: &Ctx) -> Result<(), CoreError> {
    if ctx
        .env
        .get("PACER_ROLE")
        .is_some_and(|r| r == "executor" || r == "orchestrator")
        || [
            "PACER_WORK_GRANT",
            "PACER_RUN_GRANT",
            "PACER_ASSISTANT_GRANT",
            "PACER_ENFORCEMENT_TOKEN",
        ]
        .iter()
        .any(|k| ctx.env.get(*k).is_some_and(|v| !v.is_empty()))
    {
        return Err(refused("An executor session cannot start another session"));
    }
    Ok(())
}

fn task(ctx: &Ctx, id: &str) -> Result<Value, CoreError> {
    if !pacer_store::is_task_id(id) {
        return Err(CoreError::new(
            Code::UnknownTask,
            format!("unknown task {id}"),
        ));
    }
    let task = TaskStore::open(&ctx.pacer_home)
        .map_err(internal)?
        .read(id)
        .map_err(internal)?
        .ok_or_else(|| CoreError::new(Code::UnknownTask, format!("unknown task {id}")))?;
    if task["interactionMode"] != "conversation" {
        return Err(refused("This task is not an interactive conversation"));
    }
    Ok(task)
}

macro_rules! handler {
    ($name:ident,$op:literal) => {
        pub fn $name(ctx: &Ctx, params: Value) -> OpFuture<'_> {
            Box::pin(async move { call(ctx, $op, params).await })
        }
    };
}
handler!(create, "session.create");
handler!(resume, "session.resume");
handler!(end, "session.end");
handler!(prepare, "session.prepare");
handler!(draft_create, "session.draft.create");
handler!(file_read, "session.file.read");
handler!(attachment_prepare, "session.attachment.prepare");

async fn call(ctx: &Ctx, op: &str, params: Value) -> Result<Value, CoreError> {
    authorize(ctx)?;
    crate::lifecycle::validate(op, &params)?;
    match op {
        "session.prepare" => preparation::prepare(ctx, &params).await,
        "session.draft.create" => {
            let mut store = TaskStore::open(&ctx.pacer_home).map_err(internal)?;
            Ok(json!({"id":attachments::create_draft(&mut store,ctx.now)?}))
        }
        "session.file.read" => crate::files::read_session_file(
            ctx,
            text(&params, "id"),
            params["attempt"].as_f64().unwrap_or_default(),
            text(&params, "reference"),
        ),
        "session.create" => {
            let _work = Work::begin(
                ctx,
                text(&params, "request_id"),
                "Starting interactive session",
            )?;
            with_lock_async(ctx, "session-create", LockOptions::default(), || async {
                create_inner(ctx, &params).await
            })
            .await
            .map_err(internal)?
        }
        _ => {
            let id = text(&params, "id");
            let _work = (op == "session.resume")
                .then(|| Work::begin(ctx, id, "Resuming interactive session"))
                .transpose()?;
            with_lock_async(
                ctx,
                &format!("conversation-{id}"),
                LockOptions::default(),
                || async {
                    match op {
                        "session.end" => end_inner(ctx, &params).await,
                        "session.resume" => resume_inner(ctx, &params).await,
                        _ => attachment_inner(ctx, &params),
                    }
                },
            )
            .await
            .map_err(internal)?
        }
    }
}

fn previous(
    store: &mut TaskStore,
    request: &str,
    payload: &str,
) -> Result<Option<Value>, CoreError> {
    let Some((hash, id)) = conversations::request(store, request).map_err(internal)? else {
        return Ok(None);
    };
    if hash != payload {
        return Err(CoreError::new(
            Code::Conflict,
            "This request ID was already used with different session details",
        ));
    }
    let task = store
        .read(&id)
        .map_err(internal)?
        .ok_or_else(|| CoreError::new(Code::Conflict, "Session creation needs recovery"))?;
    Ok(Some(json!({"task_id":id,"state":task["state"]})))
}

/// What a policy decided from besides the session itself.
fn policy_context(ctx: &Ctx) -> Result<Value, CoreError> {
    let strategy = pacer_config::strategy::load_strategy(&ctx.pacer_home).map_err(internal)?;
    let projects = pacer_lifecycle::read_project_strategies(&ctx.pacer_home).map_err(internal)?;
    Ok(json!([strategy, projects]))
}

fn policy_unchanged(ctx: &Ctx, before: &Value) -> Result<(), CoreError> {
    if policy_context(ctx).is_ok_and(|now| now == *before) {
        return Ok(());
    }
    Err(CoreError::new(Code::Conflict, "Policy context changed"))
}

async fn create_inner(ctx: &Ctx, params: &Value) -> Result<Value, CoreError> {
    if text(params, "request").trim().is_empty() {
        return Err(invalid("A request is required"));
    }
    // Zod strips unknown keys and serializes fields in schema order in the
    // TypeScript creation path. Keep that hash stable across the two owners.
    let workspace = &params["workspace"];
    let workspace = if workspace["mode"] == "current" {
        format!("{{\"mode\":\"current\",\"path\":{}}}", workspace["path"])
    } else {
        format!("{{\"mode\":\"new\",\"base\":{}}}", workspace["base"])
    };
    let payload = format!(
        "{{\"request_id\":{},\"draftId\":{},\"request\":{},\"repo\":{},\"executor\":{},\"workspace\":{},\"attachments\":{}}}",
        params["request_id"],
        params["draftId"],
        params["request"],
        params["repo"],
        params["executor"],
        workspace,
        params["attachments"]
    );
    let hash = format!("{:x}", Sha256::digest(payload));
    let mut store = TaskStore::open(&ctx.pacer_home).map_err(internal)?;
    if let Some(reply) = previous(&mut store, text(params, "request_id"), &hash)? {
        return Ok(reply);
    }
    let prepared = preparation::prepare(ctx, params).await?;
    let selected = prepared["executors"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|e| e["id"] == params["executor"]);
    if !selected.is_some_and(|e| e["available"] == true) {
        return Err(refused(
            selected
                .and_then(|e| e["reason"].as_str())
                .unwrap_or("Choose an available interactive executor"),
        ));
    }
    let ids = params["attachments"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|v| v.as_str().unwrap_or_default().to_string())
        .collect::<Vec<_>>();
    let draft = text(params, "draftId");
    if ids.len() > 20 || ids.iter().collect::<std::collections::HashSet<_>>().len() != ids.len() {
        return Err(invalid("Choose at most 20 distinct attachments"));
    }
    attachments::list_draft(&mut store, draft, ctx.now)?.ok_or_else(|| {
        CoreError::new(Code::NotFound, "Attachment draft expired or does not exist")
    })?;
    for id in &ids {
        attachments::read(&mut store, draft, id, ctx.now)?;
    }
    let timestamp = chrono::DateTime::from_timestamp(ctx.now as i64, 0)
        .ok_or_else(|| invalid("Invalid session time"))?
        .format("%Y%m%d-%H%M%S");
    let id = format!("t-{timestamp}-{:04x}", rand::random::<u16>());
    let repo = Path::new(text(&prepared["repo"], "path"));
    let requested = text(&params["workspace"], "mode");
    let before = policy_context(ctx)?;
    let mode = session_policy::admit(
        ctx,
        Asked {
            task: &id,
            goal: &params["request"],
            repo: if requested == "current" {
                text(&params["workspace"], "path")
            } else {
                text(&prepared["repo"], "path")
            },
            kind: Value::Null,
            executor: text(params, "executor"),
            placement: requested,
        },
        Amend::Placement,
    )
    .await?;
    policy_unchanged(ctx, &before)?;
    // A policy that moved the session to its own worktree starts it from the repository's base.
    let branch = if requested == "new" {
        text(&params["workspace"], "base")
    } else {
        text(&prepared, "base")
    };
    let mut base = None;
    let mut created_tree = None;
    let cwd = if mode == "current" {
        let chosen = std::fs::canonicalize(text(&params["workspace"], "path"))
            .map_err(|_| invalid("Choose an existing checkout of this repository"))?;
        if !prepared["checkouts"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|t| std::fs::canonicalize(text(t, "path")).ok().as_ref() == Some(&chosen))
        {
            return Err(invalid("Choose an existing checkout of this repository"));
        }
        if pacer_sessions::agents::workspace_busy(ctx, &chosen, None)? {
            return Err(CoreError::new(
                Code::Conflict,
                "Another session owns this checkout",
            ));
        }
        chosen
    } else {
        if branch.is_empty()
            || !branch.as_bytes()[0].is_ascii_alphanumeric()
            || branch.contains("..")
            || !branch
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._/-".contains(&b))
        {
            return Err(invalid("Choose a valid base branch"));
        }
        let resolved = preparation::git(
            ctx,
            repo,
            &["rev-parse", "--verify", &format!("{branch}^{{commit}}")],
        )
        .await?;
        let sha = resolved.trim();
        if !(40..=64).contains(&sha.len()) || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(invalid("Base branch cannot be resolved"));
        }
        base = Some(sha.to_string());
        let source = Path::new(text(params, "repo"));
        let source = if source.is_absolute() { source } else { repo };
        let top_text = preparation::git(ctx, source, &["rev-parse", "--show-toplevel"]).await?;
        let top = std::fs::canonicalize(top_text.trim()).map_err(internal)?;
        let source = std::fs::canonicalize(source).map_err(internal)?;
        let sub = source.strip_prefix(&top).map_err(internal)?;
        let name = top.file_name().unwrap_or_default().to_string_lossy();
        let name: String = name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || "._-".contains(c) {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let digest = format!("{:x}", sha1::Sha1::digest(top.to_string_lossy().as_bytes()));
        let tree = ctx
            .pacer_home
            .join("worktrees")
            .join(format!("{}-{}", name, &digest[..8]))
            .join(&id);
        std::fs::create_dir_all(tree.parent().ok_or_else(|| invalid("Invalid worktree"))?)
            .map_err(internal)?;
        // Resolve the account before creating any worktree.
        preparation::executor(
            ctx,
            text(params, "executor"),
            source.as_path(),
            Need::Launch,
        )?;
        preparation::git(
            ctx,
            &top,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                &format!("pacer/{id}"),
                &tree.display().to_string(),
                sha,
            ],
        )
        .await?;
        created_tree = Some((top, tree.clone()));
        tree.join(sub)
    };
    let creation = (|| -> Result<_, CoreError> {
        #[cfg(feature = "test-seams")]
        if created_tree.is_some()
            && ctx
                .env
                .get("PACER_TEST_SESSION_CREATE_AFTER_WORKTREE")
                .is_some_and(|v| v == "fail")
        {
            let (_, tree) = created_tree
                .as_ref()
                .ok_or_else(|| invalid("Missing test worktree"))?;
            pacer_foundation::fsutil::write_private(
                &ctx.pacer_home.join("test-created-worktree"),
                tree.to_string_lossy().as_bytes(),
            )
            .map_err(internal)?;
            return Err(refused("Injected failure after worktree creation"));
        }
        let executor = preparation::executor(ctx, text(params, "executor"), &cwd, Need::Launch)?;
        let source_repo = if Path::new(text(params, "repo")).is_absolute() {
            text(params, "repo")
        } else {
            text(&prepared["repo"], "path")
        };
        let mut record = json!({"id":id,"rev":1,"state":"queued","createdAt":ctx.now,"updatedAt":ctx.now,"attempts":[],
        "brief":{"goal":params["request"],"repo":source_repo},"kind":null,"requestedExecutor":params["executor"],"timeoutS":3600,
        "interactionMode":"conversation","conversation":{"activity":"starting"},"sessionDraftId":draft,"requestId":params["request_id"],
        "source":"ui","repo":prepared["repo"],"placement":{"requested":mode,"mode":mode},"worktree":cwd,"backend":"direct"});
        if let Some(base) = base {
            record["brief"]["base"] = json!(base);
            record["baseSha"] = json!(base);
            record["baseBranch"] = json!(branch);
        }
        policy_unchanged(ctx, &before)?;
        conversations::create(&mut store, &record, &hash, &ids, ctx.now).map_err(store_error)?;
        Ok((record, executor))
    })();
    let (record, executor) = match creation {
        Ok(created) => created,
        Err(error) => {
            if let Some((top, tree)) = &created_tree {
                cleanup_created_tree(ctx, top, tree, &id).await?;
            }
            return Err(error);
        }
    };
    launch_record(ctx, &mut store, record, executor, None).await
}

async fn cleanup_created_tree(
    ctx: &Ctx,
    top: &Path,
    tree: &Path,
    id: &str,
) -> Result<(), CoreError> {
    preparation::git(
        ctx,
        top,
        &["worktree", "remove", "--force", &tree.display().to_string()],
    )
    .await?;
    preparation::git(ctx, top, &["branch", "-D", &format!("pacer/{id}")]).await?;
    Ok(())
}

async fn launch_record(
    ctx: &Ctx,
    store: &mut TaskStore,
    record: Value,
    executor: preparation::Executor,
    resume: Option<&str>,
) -> Result<Value, CoreError> {
    let id = text(&record, "id");
    let attempt = record
        .pointer("/run/attempt")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        + 1;
    let dir = ctx
        .pacer_home
        .join("runs")
        .join(id)
        .join(attempt.to_string());
    let prepared = conversation_launch::prepare(ctx, &record, &dir, executor, resume).await;
    let reply = match prepared {
        Ok(launch) => store.with_task_lock(id, |locked| -> Result<Value, StoreError> {
            let current = locked.read()?;
            let rev = record["rev"].as_i64().unwrap_or(0);
            if current["rev"] != rev || current["state"] != "queued" {
                return Err(StoreError::Conflict);
            }
            // Persist the run and native identity before the process exists.
            // The host can report immediately, and a crash never loses the run.
            let running = locked.update(rev, ctx.now, |t| {
                t["state"] = json!("running");
                t["executor"] = record["requestedExecutor"].clone();
                t["attemptStartedAt"] = json!(ctx.now);
                t["run"] = json!({"dir":dir,"attempt":attempt,"workdir":record["worktree"],"mode":record["placement"]["mode"],
                    "executor":record["requestedExecutor"],"startedAt":ctx.now,"logFile":dir.join("stdout"),"agentSession":{"id":launch.identity,"source":"assigned"}});
                t["conversation"] = json!({"activity":"starting","agentSessionId":launch.identity,"accountKey":launch.account_key,"agent":launch.agent});
            })?;
            let rev = running["rev"].as_i64().unwrap_or(0);
            match pacer_session_host::run_dir::start_run(&launch.spec) {
                Ok(pid) => locked.update(rev, ctx.now, |t| { t["runnerPid"] = json!(pid); }),
                Err(error) => locked.update(rev, ctx.now, |t| {
                    // A failed launch may retain a host awaiting authenticated cleanup.
                    t["conversation"]["cleanupPending"] = json!(dir.join("cleanup-pending.json").exists());
                    t["state"] = json!("failed");
                    t["conversation"]["activity"] = json!("ended");
                    t["conversation"]["endReason"] = json!("failure");
                    t["result"] = json!({"status":"failed","report":format!("Could not launch interactive session: {error}"),"executor":record["requestedExecutor"],"model":null,"files":"","backend":"direct"});
                }),
            }
        }).map_err(store_error)?,
        Err(error) => store.update(id,record["rev"].as_i64().unwrap_or(1),ctx.now,|t| {
            t["state"] = json!("failed");
            t["conversation"]["activity"] = json!("ended");
            t["conversation"]["endReason"] = json!("failure");
            t["result"] = json!({"status":"failed","report":error.message,"executor":record["requestedExecutor"],"model":null,"files":"","backend":"direct"});
        }).map_err(store_error)?,
    };
    Ok(json!({"task_id":id,"state":reply["state"]}))
}

async fn end_inner(ctx: &Ctx, params: &Value) -> Result<Value, CoreError> {
    let id = text(params, "id");
    let record = task(ctx, id)?;
    if record["rev"] != params["expect_rev"] {
        return Err(changed());
    }
    let mut store = TaskStore::open(&ctx.pacer_home).map_err(internal)?;
    let added = pacer_agent_sessions::held(ctx, id)?;
    // A delegated conversation is the runner's: it is stopped as a task (`taskStop`), its added
    // agents with it, and its tracker confirms the end and settles it.
    if record["interactive"] == true && record["state"] == "running" {
        let stopping = pacer_lifecycle::record_task_stop_native(
            &mut store,
            id,
            params["expect_rev"].as_f64(),
            ctx.now,
        )
        .map_err(|error| match error {
            pacer_lifecycle::RecordStopError::Conflict { .. } => changed(),
            other => internal(other),
        })?;
        let ended = pacer_agent_sessions::after_stop(ctx, id, added).await?;
        return Ok(ended.unwrap_or(stopping));
    }
    // Commit the revision check and stop intent before signalling any process.
    // A stale caller cannot stop a session whose revision changed after read.
    let stopping = store
        .update(id, record["rev"].as_i64().unwrap_or(0), ctx.now, |t| {
            if t["state"] == "queued" || t["state"] == "running" {
                t["state"] = json!("stopped");
            }
            t["conversation"]["activity"] = json!("stopping");
            t["conversation"]["endReason"] = json!("user");
            t["conversation"]["stopPending"] = json!(true);
        })
        .map_err(store_error)?;
    // Agents added to the conversation's checkout end with it, whatever becomes of its own process.
    if added {
        pacer_agent_sessions::end_added(ctx, id).await?;
    }
    let outcome = async {
        if let Some(dir) = session_directory(ctx, id)? {
            use pacer_agent_sessions::liveness::{Liveness, observe};
            match observe(
                ctx,
                &dir,
                read_run(&dir).pid.or_else(|| record["runnerPid"].as_i64()),
            )? {
                Liveness::Alive(pid) => {
                    pacer_session_host::run_dir::stop_run_recovered(&dir, pid, 5000)
                        .await
                        .map_err(internal)?;
                }
                Liveness::Dead => {}
                Liveness::Unknown => {
                    return Err(CoreError::new(
                        Code::Conflict,
                        "Session stop identity is unknown; retry to finish stopping",
                    ));
                }
            }
        }
        Ok::<(), CoreError>(())
    }
    .await;
    // Another write lands here; with `ended` in the file it is the liveness pass that saw the session
    // gone, after its host did not answer the stop.
    #[cfg(feature = "test-seams")]
    let outcome = {
        let seam = ctx.pacer_home.join(".test-session-end-other-write");
        let ended = std::fs::read_to_string(&seam).is_ok_and(|s| s == "ended");
        if std::fs::remove_file(seam).is_ok() {
            let _ = store.update_current(id, ctx.now, |t| {
                t["resolutionCheckedAt"] = json!(ctx.now);
                if ended {
                    t["conversation"]["activity"] = json!("ended");
                    t["conversation"]["stopPending"] = json!(false);
                }
                Ok(())
            });
        }
        if ended {
            Err(internal("the host did not answer the stop"))
        } else {
            outcome
        }
    };
    // The person's revision was checked above. A liveness pass may have written since, even this very
    // end: the outcome goes on the record as it is, unless it is there already.
    let updated = store.update_current(id, ctx.now, |t| {
        if t["conversation"]["stopPending"] != true {
            return Err(StoreError::Unchanged);
        }
        match &outcome {
            Ok(()) => {
                t["conversation"]["activity"] = json!("ended");
                t["conversation"]["stopPending"] = json!(false);
                if let Some(c) = t["conversation"].as_object_mut() {
                    c.remove("stopError");
                }
            }
            Err(error) => {
                t["conversation"]["activity"] = json!("stop-failed");
                t["conversation"]["stopError"] = json!(error.message);
            }
        }
        Ok(())
    });
    let updated = match updated {
        // The session is gone, however its stop went.
        Err(StoreError::Unchanged) => {
            return Ok(store.read(id).map_err(internal)?.unwrap_or(stopping));
        }
        other => other.map_err(store_error)?,
    };
    outcome?;
    Ok(updated)
}

async fn resume_inner(ctx: &Ctx, params: &Value) -> Result<Value, CoreError> {
    let id = text(params, "id");
    let record = task(ctx, id)?;
    if record["rev"] != params["expect_rev"]
        || record["state"] == "queued"
        || record["state"] == "running"
    {
        return Err(CoreError::new(
            Code::Conflict,
            "Session is active or changed; refresh and try again",
        ));
    }
    if let Some(why) = pacer_interactive::survivor::unconfirmed(ctx, &record) {
        return Err(CoreError::new(Code::Conflict, why));
    }
    if let Some(dir) = session_directory(ctx, id)? {
        use pacer_agent_sessions::liveness::{Liveness, observe};
        let saved_pid = read_run(&dir).pid.or_else(|| record["runnerPid"].as_i64());
        let mut state = observe(ctx, &dir, saved_pid)?;
        if state == Liveness::Unknown {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            state = observe(ctx, &dir, saved_pid)?;
        }
        if state != Liveness::Dead {
            if let Some(reason) = record["conversation"]["stopError"].as_str() {
                return Err(CoreError::new(
                    Code::Conflict,
                    format!(
                        "Previous session stop failed: {reason}; resume refused until its exit is confirmed"
                    ),
                ));
            }
            let message = if matches!(state, Liveness::Alive(_)) {
                "The previous session is still stopping; wait and try again"
            } else {
                "The previous session death is unknown; wait and retry"
            };
            return Err(CoreError::new(Code::Conflict, message));
        }
    }
    if let Some(dir) = session_directory(ctx, id)?
        && dir.join("cleanup-pending.json").exists()
    {
        return Err(CoreError::new(
            Code::Conflict,
            "Previous session cleanup is pending; retry after reconciliation confirms its exit",
        ));
    }
    let identity = record
        .pointer("/conversation/agentSessionId")
        .and_then(Value::as_str)
        .or_else(|| {
            record
                .pointer("/run/agentSession/id")
                .and_then(Value::as_str)
        })
        .filter(|s| !s.is_empty())
        .ok_or_else(|| refused("The agent did not report a resumable session identity"))?;
    let prepared = preparation::prepare(
        ctx,
        &json!({"repo":record["brief"]["repo"], "executor":record["requestedExecutor"]}),
    )
    .await?;
    let selected = prepared["executors"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|e| e["id"] == record["requestedExecutor"]);
    if !selected.is_some_and(|e| e["available"] == true && e["capabilities"]["resume"] == true) {
        return Err(refused(
            selected
                .and_then(|e| e["reason"].as_str())
                .unwrap_or("Resume is unavailable for this agent"),
        ));
    }
    let mode = record
        .pointer("/placement/mode")
        .or_else(|| record.pointer("/run/mode"))
        .and_then(Value::as_str)
        .unwrap_or(if record["placement"]["requested"] == "new" {
            "new"
        } else {
            "current"
        });
    let input = json!({"brief":record["brief"],"kind":null,"executor":record["requestedExecutor"],"worktree":mode,"repoValidated":true});
    let snapshot = || -> Result<Value, pacer_lifecycle::AdmissionError> {
        let strategy = pacer_config::strategy::load_strategy(&ctx.pacer_home)
            .map_err(|e| pacer_lifecycle::AdmissionError(e.to_string()))?;
        let projects = pacer_lifecycle::read_project_strategies(&ctx.pacer_home)?;
        let current = task(ctx, id).map_err(|e| pacer_lifecycle::AdmissionError(e.message))?;
        let repo = pacer_repos::resolve_repo_read_only(ctx, text(&record["brief"], "repo"), true)
            .map_err(|e| pacer_lifecycle::AdmissionError(e.message))?;
        // Recheck account configuration and executable resolution at every guard.
        let executor = preparation::executor(
            ctx,
            text(&record, "requestedExecutor"),
            Path::new(text(&record, "worktree")),
            Need::Probe,
        )
        .map_err(|e| pacer_lifecycle::AdmissionError(e.message))?;
        preparation::check_resume_account(&record, &executor)
            .map_err(|e| pacer_lifecycle::AdmissionError(e.message))?;
        Ok(
            json!({"strategy":strategy,"projects":projects,"repo":repo,"exclusions":preparation::exclusions(ctx, &strategy),"context":{"task":current,"preparation":prepared}}),
        )
    };
    let admission_error = |e: pacer_lifecycle::AdmissionError| {
        if e.is_conflict() {
            CoreError::new(Code::Conflict, e.0.trim_start_matches("conflict: "))
        } else {
            refused(e.0)
        }
    };
    let before = snapshot().map_err(admission_error)?;
    session_policy::admit(
        ctx,
        Asked {
            task: id,
            goal: &record["brief"]["goal"],
            repo: text(&record["brief"], "repo"),
            kind: Value::Null,
            executor: text(&record, "requestedExecutor"),
            placement: mode,
        },
        Amend::None,
    )
    .await?;
    if snapshot().map_err(admission_error)? != before {
        return Err(CoreError::new(Code::Conflict, "Policy context changed"));
    }
    let mut admission =
        pacer_lifecycle::PreparedAdmission::prepare_delegate(input, &[], None, snapshot, |input| {
            Ok(input.clone())
        })
        .map_err(admission_error)?;
    let executor = preparation::executor(
        ctx,
        text(&record, "requestedExecutor"),
        Path::new(text(&record, "worktree")),
        Need::Launch,
    )?;
    preparation::check_resume_account(&record, &executor)?;
    let mut store = TaskStore::open(&ctx.pacer_home).map_err(internal)?;
    let queued = admission
        .consume_checked(
            snapshot,
            |_| Ok(()),
            |_, guard| {
                let mut guard_error = None;
                let written = store.transition(
                    id,
                    record["rev"].as_i64().unwrap_or(0),
                    ctx.now,
                    pacer_store::transition::Transition::SessionResume,
                    |t| {
                        if let Err(error) = guard() {
                            guard_error = Some(error);
                            return;
                        }
                        t["state"] = json!("queued");
                        t["conversation"]["activity"] = json!("starting");
                        if let Some(t) = t.as_object_mut() {
                            t.remove("result");
                            t.remove("runnerPid");
                            // The stop that ended the last run is over.
                            t.remove("stopPending");
                        }
                    },
                );
                if let Some(error) = guard_error {
                    return Err(error);
                }
                written.map_err(pacer_lifecycle::AdmissionError::from)
            },
        )
        .map_err(admission_error)?;
    if record["interactive"] == true {
        // The runner continues the session under the task's own rules.
        return Ok(json!({"task_id": id, "state": "queued"}));
    }
    launch_record(ctx, &mut store, queued, executor, Some(identity)).await
}

fn attachment_inner(ctx: &Ctx, params: &Value) -> Result<Value, CoreError> {
    let id = text(params, "id");
    let record = task(ctx, id)?;
    let draft = text(&record, "sessionDraftId");
    if draft.is_empty() || record["state"] != "running" {
        return Err(CoreError::new(Code::Conflict, "Session is not running"));
    }
    // `prepareAgentAttachment` is a call to the bundled agent-session plugin.
    pacer_plugin_ops::bundled::call_gate(ctx, "pacer-agent-session")?;
    let mut store = TaskStore::open(&ctx.pacer_home).map_err(internal)?;
    let attachment = text(params, "attachmentId");
    let file = attachments::read(&mut store, draft, attachment, ctx.now)?;
    if file.meta.size > attachments::FILE_LIMIT {
        return Err(CoreError::new(Code::TooLarge, "Attachment exceeds 25 MiB"));
    }
    attachments::claim(&mut store, draft, id, &[attachment.into()], ctx.now)?;
    Ok(
        json!({"kind":"reference","text":format!("Use the attached file {} at {}.",json!(file.meta.name),json!(file.path)),"requiresUserSubmit":true}),
    )
}

/// A chat is `queued` only while `session.create` or `session.resume` opens it, under a lock it
/// holds to the end, and nothing else starts one. A queued chat whose locks are free was left by
/// a service that died in between: it ends with that reason, and can be resumed or retried.
fn fail_unopened(ctx: &Ctx, store: &mut TaskStore) -> Result<(), CoreError> {
    let queued = store
        .list(&pacer_store::TaskFilter {
            states: Some(&["queued"]),
            ..Default::default()
        })
        .map_err(internal)?;
    let chat = |t: &Value| t["interactionMode"] == "conversation" && t["interactive"] != true;
    for record in queued.iter().filter(|t| chat(t)) {
        let id = text(record, "id");
        // Long enough to take a free lock, or one whose holder is gone.
        let options = || LockOptions {
            timeout: std::time::Duration::from_millis(200),
            ..Default::default()
        };
        let fail = || {
            store.update_current(id, ctx.now, |t| {
                if t["state"] != "queued" || !chat(t) {
                    return Err(StoreError::Unchanged);
                }
                t["state"] = json!("failed");
                t["conversation"]["activity"] = json!("ended");
                t["conversation"]["endReason"] = json!("failure");
                t["result"] = json!({"status":"failed","report":"pacer stopped before this session opened. Start it again.","executor":t["requestedExecutor"],"model":null,"files":"","backend":"direct"});
                if let Some(t) = t.as_object_mut() {
                    t.remove("queue");
                }
                Ok(())
            })
        };
        let outcome = with_lock(ctx, "session-create", options(), || {
            with_lock(ctx, &format!("conversation-{id}"), options(), fail)
        });
        match outcome {
            Ok(Ok(Ok(_) | Err(StoreError::Unchanged))) => {}
            // Being opened right now.
            Ok(Err(LockError::Timeout(_))) | Err(LockError::Timeout(_)) => {}
            Ok(Ok(Err(error))) => return Err(internal(error)),
            Ok(Err(error)) | Err(error) => return Err(internal(error)),
        }
    }
    Ok(())
}

/// Reconcile durable host evidence on the existing two-second liveness pass.
pub fn reconcile(ctx: &Ctx) -> Result<(), CoreError> {
    let mut store = TaskStore::open(&ctx.pacer_home).map_err(internal)?;
    fail_unopened(ctx, &mut store)?;
    for record in store
        .list(&pacer_store::TaskFilter {
            states: Some(&["running", "stopped", "failed"]),
            ..Default::default()
        })
        .map_err(internal)?
    {
        // The runner follows and settles a delegated conversation; only the cleanup of a host that
        // failed to start is shared.
        if record["interactionMode"] != "conversation"
            || (record["interactive"] == true && record["state"] != "failed")
        {
            continue;
        }
        let Some(dir) = record.pointer("/run/dir").and_then(Value::as_str) else {
            continue;
        };
        if record["state"] == "failed" {
            let path = Path::new(dir).join("cleanup-pending.json");
            if let Ok(raw) = std::fs::read(&path)
                && let Ok(pending) = serde_json::from_slice::<Value>(&raw)
                && let Some(pid) = pending["pid"].as_i64()
            {
                let dir = Path::new(dir).to_owned();
                std::thread::spawn(move || {
                    if let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        && runtime
                            .block_on(pacer_session_host::run_dir::stop_run_recovered(
                                &dir, pid, 0,
                            ))
                            .is_ok()
                    {
                        let _ = std::fs::remove_file(path);
                    }
                });
            } else if record["conversation"]["cleanupPending"] == true && !path.exists() {
                store
                    .update(
                        text(&record, "id"),
                        record["rev"].as_i64().unwrap_or(0),
                        ctx.now,
                        |t| {
                            t["conversation"]["cleanupPending"] = json!(false);
                        },
                    )
                    .map_err(store_error)?;
            }
            continue;
        }
        let run = read_run(Path::new(dir));
        let liveness = pacer_agent_sessions::liveness::observe(
            ctx,
            Path::new(dir),
            run.pid.or_else(|| record["runnerPid"].as_i64()),
        )?;
        if record["state"] == "stopped" {
            if liveness == pacer_agent_sessions::liveness::Liveness::Dead
                && record["conversation"]["stopPending"] == true
            {
                store
                    .update(
                        text(&record, "id"),
                        record["rev"].as_i64().unwrap_or(0),
                        ctx.now,
                        |t| {
                            t["conversation"]["activity"] = json!("ended");
                            t["conversation"]["stopPending"] = json!(false);
                            if let Some(c) = t["conversation"].as_object_mut() {
                                c.remove("stopError");
                            }
                        },
                    )
                    .map_err(store_error)?;
                continue;
            }
            if (record["conversation"]["endReason"] == "user"
                || record["conversation"]["stopPending"] == true)
                && let pacer_agent_sessions::liveness::Liveness::Alive(pid) = liveness
            {
                let dir = std::path::PathBuf::from(dir);
                std::thread::spawn(move || {
                    if let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        && let Err(error) = runtime.block_on(
                            pacer_session_host::run_dir::stop_run_recovered(&dir, pid, 5000),
                        )
                    {
                        eprintln!(
                            "pacer: conversation stop recovery refused for {}: {error}",
                            dir.display()
                        );
                    }
                });
            }
            continue;
        }
        let reported_identity = std::fs::read_to_string(Path::new(dir).join("agent-session-id"))
            .ok()
            .filter(|id| pacer_sessions::params::valid_session_id(id));
        let identity_changed = reported_identity
            .as_ref()
            .is_some_and(|id| record["conversation"]["agentSessionId"].as_str() != Some(id));
        let ended = liveness == pacer_agent_sessions::liveness::Liveness::Dead;
        let activity = if ended {
            "ended"
        } else {
            match run.report.as_ref().and_then(|r| r["status"].as_str()) {
                Some("needs-input") => "waiting",
                Some("turn-ended" | "done" | "failed") => "idle",
                Some("running") => "working",
                _ if run.last_output_at.is_some() => "working",
                _ => "starting",
            }
        };
        if !ended && !identity_changed && record["conversation"]["activity"] == activity {
            continue;
        }
        let result = store.update(text(&record,"id"),record["rev"].as_i64().unwrap_or(0),ctx.now,|t| {
            t["conversation"]["activity"] = json!(activity);
            if let Some(id) = reported_identity { t["conversation"]["agentSessionId"] = json!(id); }
            if ended {
                let success = run.exit == Some(0);
                t["state"] = json!(if success {"done"} else {"failed"});
                t["conversation"]["endReason"] = json!(if success {"agent_exit"} else {"failure"});
                t["result"] = json!({"status":if success {"done"} else {"failed"},"executor":record["requestedExecutor"],"model":null,"files":"","report":"Conversation ended","backend":"direct"});
                if let Some(t) = t.as_object_mut() { t.remove("runnerPid"); }
            }
        });
        match result {
            Ok(_) | Err(StoreError::Conflict) => {}
            Err(error) => return Err(internal(error)),
        }
    }
    Ok(())
}
