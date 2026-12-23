//! An attempt in a terminal (`src/exec/direct.ts` with `session: "interactive"`), through the
//! session host: `pacer delegate --interactive` runs as a conversation, and a planner turn of an
//! interactive workflow step as a reporting run. [`start`] is the launch, [`run`] the tracker and
//! [`recover`] the takeover of a run an earlier service life started: the host outlives the
//! service, so a restart never touches the agent.
//!
//! Every other attempt is structured and headless (R38). Strict work is never launched here:
//! native child blocking is certified for headless launches only.
use super::{
    AttemptRunner, Inner, Ready,
    prepare::Account,
    settle, store,
    track::{self, Ended, Seen},
};
use crate::supervise::{Report, STOP_DEADLINE_S};
use pacer_exec::{
    driver::TurnStatus,
    env::Built,
    login_env::Env,
    procs::{is_wrapper_command, table},
};
use pacer_foundation::{Ctx, fsutil::write_private};
use pacer_interactive::{
    Kind, agent,
    args::{self, Program, Session},
    clock,
    end::{self, End, Look},
    reporting, screen,
    survivor::{self, Life},
    trust,
    watch::{Limits, Subject, Watcher},
};
use pacer_repos::Mode;
use pacer_session_host::{
    host::held_open_for_human,
    run_dir::{RunSpec, SessionMode, start_run, stop_run},
};
use pacer_sessions::{
    params::valid_session_id,
    reports::read_held_report,
    run::{RunState, read_run},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

/// The driver name of an interactive attempt: no protocol, so no events and no token counts.
pub(super) const DRIVER: &str = "interactive";
pub(super) const STRICT: &str = "Native subagent control is certified only for headless launches; remove the runner's session: interactive or set it to headless";
const POLL: Duration = Duration::from_secs(1);

/// `taskLaunchChoice` and the conversation of `runAttempt`: how a terminal run of `task` ends, or
/// `None` for a headless attempt.
pub(crate) fn kind_of(task: &Value) -> Option<Kind> {
    if task["interactive"] != true {
        return None;
    }
    if task["interactionMode"] == "conversation" {
        return Some(Kind::Conversation);
    }
    (task["kind"] == "orchestrate").then_some(Kind::Reporting)
}

/// What the attempt has decided when the terminal launch begins.
pub(super) struct Start<'a> {
    pub inner: &'a Inner,
    pub ctx: &'a Ctx,
    pub task: &'a Value,
    pub kind: Kind,
    pub attempt: usize,
    pub dir: &'a Path,
    pub executor: &'a str,
    pub agent: &'a str,
    pub model: Option<&'a str>,
    pub strategy: &'a Value,
    pub account: &'a Account,
    pub workdir: &'a Path,
    pub mode: Mode,
    pub note: &'a str,
    pub started_at: f64,
    pub built: &'a Built,
    /// The attempt's environment without credentials.
    pub env: Env,
    pub prompt: String,
}

/// Why no terminal was started: the text, and the exit code the attempt records (127 marks the
/// runner broken and falls back, as a TypeScript launch error did).
pub(super) enum NotStarted {
    Failed(String, i32),
    Stopped,
}

fn fail(text: impl Into<String>) -> NotStarted {
    NotStarted::Failed(text.into(), 127)
}

fn command_of(agent: &str) -> &str {
    match agent {
        "claude-code" => "claude",
        "cursor" => "cursor-agent",
        other => other,
    }
}

fn account_key(s: &Start<'_>) -> String {
    let account = &s.strategy["accounts"][s.account.name.as_str()];
    let digest = Sha256::digest(json!([s.agent, account]).to_string());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// The session a continued conversation goes on in: only its own runner's and account's.
fn saved_session<'a>(s: &Start<'a>, key: &str) -> Option<&'a str> {
    let conversation = &s.task["conversation"];
    conversation["agentSessionId"]
        .as_str()
        .filter(|id| valid_session_id(id))
        .filter(|_| conversation["executor"] == s.executor && conversation["accountKey"] == key)
}

/// The main checkout of the repository `workdir` belongs to.
fn main_root(workdir: &Path) -> Option<PathBuf> {
    let out = pacer_repos::run(
        &[
            "git",
            "-C",
            &workdir.to_string_lossy(),
            "rev-parse",
            "--path-format=absolute",
            "--git-common-dir",
        ],
        None,
        Duration::from_secs(10),
    );
    let common = PathBuf::from(out.stdout.trim());
    (out.code == 0 && common.file_name().is_some_and(|n| n == ".git"))
        .then(|| common.parent().map(Path::to_owned))
        .flatten()
}

/// `pacerTaskWorktree`: only a worktree pacer made for the task, under its own root.
fn is_task_worktree(s: &Start<'_>) -> bool {
    let real = |p: &Path| std::fs::canonicalize(p).ok();
    s.mode == Mode::New
        && real(s.workdir)
            .zip(real(&s.inner.home.join("worktrees")))
            .is_some_and(|(dir, root)| dir != root && dir.starts_with(root))
}

/// Launches the attempt. The run is on the record before the host exists, so a report from a
/// fast agent finds its attempt and a crash never loses the run.
pub(super) fn start(mut s: Start<'_>) -> Result<(), NotStarted> {
    let mut env = std::mem::take(&mut s.env);
    // The task's own endpoint key, and no other one the service may hold (SEC-2).
    env.retain(|name, _| !name.starts_with("PACER_KEY_"));
    env.extend(s.account.secrets.clone());
    let command = command_of(s.agent);
    let path = env.get("PATH").cloned().unwrap_or_default();
    let program = pacer_agents::program::resolve_program(command, &path)
        .ok_or_else(|| fail(format!("{command}: command not found")))?;
    let program = program.to_string_lossy().into_owned();
    let p = Program {
        agent: s.agent,
        path: &program,
        model: s.model,
    };
    if s.agent == "opencode" {
        reporting::opencode_model(&mut env, s.model).map_err(fail)?;
    }
    private_dir(s.dir).map_err(|e| fail(format!("the run directory could not be made: {e}")))?;
    let key = account_key(&s);
    let root = main_root(s.workdir);
    let mut session = Session::New(None);
    let mut argv = match s.kind {
        Kind::Conversation => {
            let saved = saved_session(&s, &key);
            let probe = agent::probe(&p, saved.is_some(), s.workdir, &env).map_err(fail)?;
            let id = s.task["id"].as_str().unwrap_or_default();
            session = agent::identity(&p, saved, id, s.workdir, &env).map_err(fail)?;
            let request = args::request(s.dir, &s.prompt).map_err(|e| fail(e.to_string()))?;
            args::conversation(&p, &session, &request, s.workdir, s.dir, probe.no_daemon)
        }
        Kind::Reporting => {
            if s.agent == "codex" {
                agent::require_codex_hooks(&program, s.workdir, &env).map_err(fail)?;
            }
            let id = s.task["id"].as_str().unwrap_or_default();
            let prompt = format!("{}{}", s.prompt, args::report_instructions(id));
            let trusted = root.as_deref().unwrap_or(s.workdir);
            args::reporting(&p, &prompt, s.workdir, trusted, s.dir)
        }
    }
    .map_err(fail)?;
    let mut notes = s.note.to_owned();
    let mcp = (s.agent == "claude-code")
        .then(|| {
            trust::answer_prompts(
                &trust::config_file(&env, &s.ctx.home),
                s.workdir,
                is_task_worktree(&s),
                Path::new(s.task["brief"]["repo"].as_str().unwrap_or_default()),
                root.as_deref(),
                &mut notes,
            )
        })
        .flatten();
    reporting::hooks(s.agent, &s.inner.cfg.exe, s.dir, &mut argv, mcp.as_ref()).map_err(fail)?;
    if s.agent == "opencode"
        && let Some(id) = session.id()
    {
        reporting::opencode_plugin(s.dir, id, &mut env).map_err(fail)?;
    }
    let shown = |p: &Path| p.to_string_lossy().into_owned();
    env.insert("PACER_HOME".into(), shown(&s.inner.home));
    env.insert("PACER_RUN_DIR".into(), shown(s.dir));
    env.insert(
        "PACER_TRANSCRIPT_REPORT".into(),
        shown(&s.dir.join("transcript-report.md")),
    );
    let _ = write_private(
        &s.dir.join("environment.json"),
        &serde_json::to_vec(&s.built.record).unwrap_or_default(),
    );
    // Issued last: the short CLI calls above never see a grant.
    env.remove("PACER_ENFORCEMENT_TOKEN");
    env.extend(
        super::credentials::issue(s.ctx, s.task, s.attempt)
            .map_err(|e| NotStarted::Failed(e, 1))?,
    );
    publish(&s, &session, &key, &notes)?;
    let spec = RunSpec {
        dir: s.dir.to_path_buf(),
        argv,
        cwd: s.workdir.to_path_buf(),
        env,
        session: Some(SessionMode::Interactive),
        interaction_mode: (s.kind == Kind::Conversation).then(|| "conversation".into()),
        task_id: s.task["id"].as_str().map(str::to_owned),
        umask: s.built.umask.clone(),
        keep_color: s.built.record.profile_keys.clone(),
        delegated: true,
        ..Default::default()
    };
    start_run(&spec).map(drop).map_err(|e| {
        // A host that would not confirm its end may still be there: no other runner starts
        // beside it.
        let code = if s.dir.join("cleanup-pending.json").exists() {
            1
        } else {
            127
        };
        NotStarted::Failed(
            format!("Could not launch the interactive session: {e}"),
            code,
        )
    })
}

/// Records the run, unless a stop landed first (R52).
fn publish(s: &Start<'_>, session: &Session, key: &str, notes: &str) -> Result<(), NotStarted> {
    let id = s.task["id"].as_str().unwrap_or_default();
    let stopped = std::cell::Cell::new(false);
    store::try_update(&s.inner.home, id, s.ctx.now, |t| {
        stopped.set(!t["stopPending"].is_null() || t["state"] != "running");
        if stopped.get() {
            return;
        }
        let run = &mut t["run"];
        run["state"] = json!("spawned");
        run["session"] = json!("interactive");
        run["startedAt"] = json!(s.started_at);
        run["mode"] = json!(s.mode.as_str());
        run["executor"] = json!(s.executor);
        run["workdir"] = json!(s.workdir);
        run["logFile"] = json!(s.dir.join("stdout"));
        if let Some(id) = session.id() {
            run["agentSession"] = json!({"id": id, "source": "assigned"});
        }
        if s.kind == Kind::Conversation {
            run["interactionMode"] = json!("conversation");
            t["conversation"] = json!({"activity": "starting", "agent": s.agent,
                "executor": s.executor, "accountKey": key});
            if let Some(id) = session.id() {
                t["conversation"]["agentSessionId"] = json!(id);
            }
        }
        if !s.inner.cfg.version.is_empty() {
            t["runnerPacer"] = json!(s.inner.cfg.version);
        }
        if !notes.is_empty() {
            t["runNote"] = json!(notes);
        }
    })
    .map_err(|e| NotStarted::Failed(format!("recording the started attempt failed: {e}"), 1))?;
    if stopped.get() {
        return Err(NotStarted::Stopped);
    }
    Ok(())
}

fn private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}

/// The settle's part of an interactive attempt.
pub(crate) struct Terminal {
    /// The outcome a held root reported before the person ended it (`heldSettlement`).
    pub held: Option<(bool, String)>,
    /// `End::Provider`: the text the agent kept retrying.
    pub provider: Option<String>,
}

fn alert(ctx: &Ctx, key: &str, level: &str, title: &str, body: &str) {
    let report = pacer_store::publish(
        ctx,
        &[
            json!({"type": "alert", "data": {"key": key, "level": level, "title": title,
            "body": body.chars().take(1000).collect::<String>(), "at": ctx.now as i64}}),
        ],
    );
    for error in report.errors {
        eprintln!("pacer: alert {key} was not published: {error}");
    }
}

/// One look at a live run: what it shows goes on the record, and what may end it is answered.
fn observe(
    inner: &Inner,
    ctx: &Ctx,
    r: &Ready,
    kind: Kind,
    s: &RunState,
    watcher: &mut Watcher,
) -> Option<(End, String)> {
    let subject = Subject {
        kind,
        agent: &r.agent,
        dir: &r.dir,
        started_at: r.started_at,
    };
    let seen = watcher.look(&subject, s, ctx.now, || {
        pacer_exec::broken::repo_fingerprint(&r.workdir)
    });
    if let Some(waits) = seen.waits {
        input_wait(inner, ctx, r, waits, clock::summary(s));
    }
    if let Some(minutes) = seen.idle {
        let body = format!("no output or file changes for {minutes} min");
        alert(
            ctx,
            &format!("idle-{}", r.id),
            "warn",
            "Task is idle",
            &body,
        );
    }
    if seen.write {
        store::update(&inner.home, &r.id, ctx.now, |t| {
            if !track::is_this_attempt(t, r.attempt) {
                return;
            }
            t["progress"] = json!({"phase": seen.phase, "lastOutputAt": s.last_output_at,
                "lastChangeAt": seen.changed_at, "files": 0, "commits": 0,
                "logBytes": s.stdout_bytes, "host": "local", "updatedAt": ctx.now});
            if seen.driving {
                t["progress"]["controlled"] = json!(true);
            }
            if let Some(id) = &seen.session {
                t["run"]["agentSession"] = json!({"id": id, "source": "lookup"});
            }
            if kind == Kind::Conversation {
                t["conversation"]["activity"] = json!(seen.activity);
                if let Some(id) = &seen.session {
                    t["conversation"]["agentSessionId"] = json!(id);
                }
            }
        });
    }
    seen.ends
}

/// The run began or stopped waiting for a person. The alert's key is on the record, so a
/// restarted service clears the alert its predecessor raised.
fn input_wait(inner: &Inner, ctx: &Ctx, r: &Ready, waits: bool, summary: &str) {
    let key = store::read(&inner.home, &r.id)
        .and_then(|t| t["run"]["waitKey"].as_str().map(str::to_owned));
    let set = |key: Option<&str>| {
        store::update(&inner.home, &r.id, ctx.now, |t| {
            if !track::is_this_attempt(t, r.attempt) {
                return;
            }
            match key {
                Some(key) => t["run"]["waitKey"] = json!(key),
                None => {
                    if let Some(run) = t["run"].as_object_mut() {
                        run.remove("waitKey");
                    }
                }
            }
        });
    };
    if waits {
        let key = format!("needs-input-{}-{:08x}", r.id, rand::random::<u32>());
        set(Some(&key));
        let title = "Task needs input: attach to answer";
        alert(ctx, &key, "warn", title, summary);
    } else if let Some(key) = key {
        set(None);
        let body = "The input wait has cleared";
        alert(ctx, &key, "info", "Task input resumed", body);
    }
}

/// Stops the host, which alone signals its agent. `None`: the end could not be confirmed.
fn stop(dir: &Path) -> Option<i64> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()?;
    match runtime.block_on(stop_run(dir, 5000)) {
        Ok(stopped) => Some(stopped.code),
        Err(_) => read_run(dir).exit,
    }
}

/// The host and the agent are gone, or never confirmed gone. Another runner never starts beside a
/// living agent, so a lost run waits for its agent; a person's stop ends that agent too, and is
/// given up on after its deadline (R46). `None`: the run goes on, its host is back.
fn confirm_ended(ctx: &Ctx, inner: &Inner, r: &Ready, mut end: End) -> Option<(End, Option<i64>)> {
    let since = ctx.at_now().now;
    loop {
        let now = ctx.at_now().now;
        let stop_at = stop_requested(inner, r, now);
        if stop_at.is_some() && !matches!(end, End::Exited(_) | End::Reported(_)) {
            end = End::Stopped;
        }
        let state = read_run(&r.dir);
        if end == End::Lost && (state.exit.is_some() || state.alive) {
            return None;
        }
        // The host stops its agent; without a host the agent is stopped by its saved identity.
        let code = match end {
            End::Exited(_) => state.exit,
            End::Lost => (survivor::agent(&r.dir) == Life::Gone).then_some(137),
            _ => state.exit.or_else(|| stop(&r.dir)).or_else(|| {
                (survivor::host_gone(&read_run(&r.dir))
                    && survivor::stop_agent(&r.dir, Duration::from_secs(5)) == Life::Gone)
                    .then_some(137)
            }),
        };
        if code.is_some() {
            return Some((end, code));
        }
        if stop_at.is_some_and(|at| now - at > STOP_DEADLINE_S) {
            return Some((end, None));
        }
        if now - since > 60.0 {
            track::stuck(inner, ctx, r);
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// When the person asked to stop this run.
fn stop_requested(inner: &Inner, r: &Ready, now: f64) -> Option<f64> {
    let task = store::read(&inner.home, &r.id)?;
    (!task["stopPending"].is_null() || task["state"] == "stopped")
        .then(|| task["stopPending"]["requestedAt"].as_f64().unwrap_or(now))
}

/// Follows the run to its end and settles it.
pub(crate) fn run(inner: &Inner, ctx: &Ctx, task: &Value, r: &Ready, kind: Kind) -> Ended {
    let strategy = inner.host.strategy().unwrap_or_default();
    let mut watcher = Watcher::new(
        Limits::of(&strategy["execution"]),
        task["run"]["waitKey"].is_string(),
    );
    let mut missing = false;
    let deadline = task["attemptStartedAt"].as_f64().unwrap_or(r.started_at) + r.timeout_s;
    let (end, confirmed, detail) = loop {
        let at = ctx.at_now();
        let mut state = read_run(&r.dir);
        state.alive = state.exit.is_none() && !survivor::host_gone(&state);
        let live = state.alive && state.exit.is_none();
        let watched = live
            .then(|| observe(inner, &at, r, kind, &state, &mut watcher))
            .flatten();
        let look = Look {
            held: held_open_for_human(&inner.home, &r.id),
            stop_requested: stop_requested(inner, r, at.now).is_some(),
            deadline_expired: kind == Kind::Reporting
                && live
                && clock::deadline_expired(&r.dir, deadline, &state, at.now),
            missing_before: missing,
            watched: watched.as_ref().map(|(end, _)| *end),
        };
        missing = !state.alive;
        if let Some(end) = end::decide(kind, &state, look, at.now)
            && let Some((end, confirmed)) = confirm_ended(ctx, inner, r, end)
        {
            let text = watched.map(|(_, text)| text).unwrap_or_default();
            break (end, confirmed, text);
        }
        std::thread::sleep(POLL);
    };
    let code = match end {
        End::Reported(done) => i64::from(!done),
        End::Exited(code) => code,
        End::Limit | End::Provider => confirmed.filter(|c| *c != 0).unwrap_or(1),
        End::Lost => 137,
        _ => confirmed.unwrap_or(143),
    };
    let mut report = end::report(kind, &r.dir, end, &detail);
    let mut limit = (end == End::Limit).then(|| "screen".to_owned());
    if kind == Kind::Reporting
        && limit.is_none()
        && matches!(end, End::Exited(c) if c != 0)
        && let Some(text) = screen::exit_limit(&r.agent, &r.dir)
    {
        // An agent that exits on its limit error leaves it only in the transcript.
        limit = Some("screen".to_owned());
        report = format!("{report}\n\n{text}");
    }
    let held = (end == End::Stopped && held_open_for_human(&inner.home, &r.id))
        .then(|| read_held_report(&r.dir, Some(r.attempt as u64)))
        .flatten()
        .map(|h| (h.status == "done", h.summary));
    let seen = Seen {
        ended: Some(if code == 0 {
            TurnStatus::Completed
        } else {
            TurnStatus::Failed {
                category: String::new(),
                text: String::new(),
            }
        }),
        final_text: Some(report),
        limit_category: limit,
        timed_out: end == End::Timeout,
        stopped: end == End::Stopped,
        lost: end == End::Lost,
        unverified: confirmed.is_none(),
        terminal: Some(Terminal {
            held,
            provider: (end == End::Provider).then_some(detail),
        }),
        ..Seen::default()
    };
    let current = store::read(&inner.home, &r.id).unwrap_or_else(|| task.clone());
    let code = i32::try_from(code).unwrap_or(1);
    if !settle::settle(inner, ctx, &current, r, seen, code, None) {
        return Ended::Kept;
    }
    if confirmed.is_none() {
        // R46: the lease stays, so a desktop update still sees what could not be confirmed gone.
        return Ended::Unconfirmed;
    }
    track::close_receipt(&r.dir);
    Ended::Committed
}

/// Takes up an interactive run nothing in this process follows. False when no agent ever ran in
/// it: the shared recovery starts the attempt again.
pub(crate) fn recover(
    runner: &AttemptRunner,
    ctx: &Ctx,
    task: &Value,
    dir: &Path,
    report: &mut Report,
) -> bool {
    let inner = runner.inner();
    let id = task["id"].as_str().unwrap_or_default().to_owned();
    let Some(kind) = kind_of(task) else {
        return false;
    };
    if !dir.join("child").exists() && !dir.join("exit").exists() {
        let Some(rows) = table() else {
            report.kept.push(id);
            return true;
        };
        let starting = rows
            .iter()
            .any(|p| !p.is_dead() && is_wrapper_command(&p.command, dir));
        if starting {
            // Its spawner is gone: a host that was not released yet ends by itself.
            report.kept.push(id);
        }
        return starting;
    }
    let Some(guard) = inner.claim_active(&id) else {
        return true;
    };
    let run = &task["run"];
    let executor = run["executor"].as_str().unwrap_or_default().to_owned();
    let strategy = inner.host.strategy().unwrap_or_default();
    let configured = pacer_routing::runner::resolve_runner(&strategy, &executor);
    let ready = Ready {
        id: id.clone(),
        attempt: run["attempt"].as_u64().unwrap_or(1) as usize,
        dir: dir.to_path_buf(),
        agent: configured
            .and_then(|r| r["agent"].as_str())
            .unwrap_or(&executor)
            .to_owned(),
        executor,
        driver: DRIVER.into(),
        model: task["pendingAttempt"]["model"].as_str().map(str::to_owned),
        account: task["pendingAttempt"]["usageAtStart"]["account"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        workdir: run["workdir"]
            .as_str()
            .or(task["worktree"].as_str())
            .unwrap_or_default()
            .into(),
        mode: if run["mode"] == "new" {
            Mode::New
        } else {
            Mode::Current
        },
        started_at: run["startedAt"].as_f64().unwrap_or(ctx.now),
        pid: 0,
        timeout_s: task["timeoutS"].as_f64().unwrap_or(1800.0),
        terminal: Some(kind),
    };
    let held = inner
        .take_kept_lease(&id)
        .or_else(|| crate::supervise::recover::lease_for(&inner.home, &id, dir));
    let attached = super::Attached {
        ready,
        held,
        guard,
        client: None,
        start: track::Start::Reattach,
    };
    match runner.track(ctx, task, attached) {
        Ok(()) => report.attached.push(id),
        Err(_) => report.kept.push(id),
    }
    true
}
