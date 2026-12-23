//! Write-ahead steps 2 and 3 (design §3.5): placement and worktree (S1.7), the environment, the
//! driver's argv, `launch.json` in a fresh run directory, and the gated wrapper. Step 1 (the
//! reservation) is the drain's; step 5 (recording the wrapper) is here too.
use super::{
    Inner, store,
    strict::{Refused, Strict},
};
use pacer_exec::{
    driver::{AttemptPlan, DriverLaunch, RunnerSpec, SessionSpec, TaskView},
    env::executor_env,
    launch::{self, Launch},
    login_env::{Env, TerminalEnv},
    start::start_attempt,
};
use pacer_foundation::{
    Ctx,
    lock::{LockOptions, with_lock},
};
use pacer_repos::{
    BaseBrief, Mode, PlacementTask, RepoInfo, Requested, WorktreeBase, WorktreeMode,
    create_task_worktree, placement_refusal, resolve_placement, resolve_worktree_base,
    reuse_worktree_placement, run, task_worktree_path, worktree_dirty,
};
use pacer_routing::{
    runner::resolve_runner,
    support::{Protocol, protocol_for},
};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

/// An attempt whose wrapper is running.
#[derive(Debug, Clone)]
pub(crate) struct Ready {
    pub id: String,
    pub attempt: usize,
    pub dir: PathBuf,
    pub executor: String,
    pub agent: String,
    pub driver: String,
    pub model: Option<String>,
    pub account: String,
    pub workdir: PathBuf,
    pub mode: Mode,
    pub started_at: f64,
    pub pid: i32,
    pub timeout_s: f64,
    /// The attempt runs in a terminal (`attempt::interactive`).
    pub terminal: Option<pacer_interactive::Kind>,
}

/// Why no wrapper could be started. The attempt is recorded as an exit with this text, as TS
/// records a refused launch (`outcome(... code 1 ...)`); `code` 127 is a missing CLI.
#[derive(Debug, Clone)]
pub(crate) struct Refusal {
    pub text: String,
    pub code: i32,
    pub executor: String,
    pub model: Option<String>,
    pub started_at: f64,
    /// A stop was requested before the wrapper started: no executor ran (R52).
    pub stopped: bool,
    /// Strict work whose native control is not verified now: the task waits instead of failing.
    pub unverified: Option<String>,
}

impl Ready {
    /// The key marks are kept under: the executor id.
    pub fn account_key(&self) -> String {
        self.executor.clone()
    }
}

pub(super) fn driver_of(agent: &str) -> Option<&'static str> {
    Some(match protocol_for(agent)? {
        Protocol::Claude => pacer_agents::claude::DRIVER_ID,
        Protocol::CodexAppServer => pacer_agents::codex::DRIVER_ID,
        Protocol::Acp => pacer_agents::acp::DRIVER_ID,
    })
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn git_info(repo: &str) -> Result<RepoInfo, String> {
    let top = run(
        &["git", "-C", repo, "rev-parse", "--show-toplevel"],
        None,
        Duration::from_secs(10),
    );
    if top.code != 0 {
        let line = top.stderr.lines().next().unwrap_or("not a git repository");
        return Err(line.trim().to_owned());
    }
    let prefix = run(
        &["git", "-C", repo, "rev-parse", "--show-prefix"],
        None,
        Duration::from_secs(10),
    );
    Ok(RepoInfo {
        top: top.stdout.trim().to_owned(),
        sub: prefix.stdout.trim().trim_end_matches('/').to_owned(),
    })
}

fn real(path: &str) -> String {
    std::fs::canonicalize(path).map_or_else(|_| path.to_owned(), |p| text(&p))
}

/// Another running task works in the same checkout in place.
fn workspace_busy(inner: &Inner, ctx: &Ctx, id: &str, path: &str) -> bool {
    // An agent added to another task works there, or its checks do. What cannot be read is busy.
    if pacer_sessions::agents::agent_workspace_busy(ctx, Path::new(path), Some(id)).unwrap_or(true)
    {
        return true;
    }
    let base = real(path);
    let Ok(mut state) = pacer_lifecycle::AdmissionState::open(&inner.home) else {
        return false;
    };
    let running = state
        .tasks
        .list(&pacer_store::TaskFilter {
            states: Some(&["running"]),
            ..Default::default()
        })
        .unwrap_or_default();
    running.iter().any(|t| {
        t["id"] != id
            && t["placement"]["mode"] == "current"
            && (t["run"]["state"] == "spawned" || t["interactionMode"] == "conversation")
            && {
                let other = real(
                    t["worktree"]
                        .as_str()
                        .or(t["brief"]["repo"].as_str())
                        .unwrap_or(""),
                );
                other == base || other.starts_with(&format!("{base}/"))
            }
    })
}

fn worktree_mode(strategy: &Value) -> (WorktreeMode, Option<String>) {
    let execution = &strategy["execution"];
    let base = execution["base_branch"].as_str().map(str::to_owned);
    let mode = match (execution["worktree"].as_str(), base.is_some()) {
        (Some("current"), _) => WorktreeMode::Current,
        (Some("new-child"), _) | (None, true) => WorktreeMode::NewChild,
        _ => WorktreeMode::ChildOfCurrent,
    };
    (mode, base)
}

pub(super) struct Account {
    pub name: String,
    pub env: Env,
    /// `PACER_KEY_*` values for the secrets pipe (fd 3). Never in `env`, `launch.json`, the
    /// journal or an error text.
    pub secrets: std::collections::BTreeMap<String, String>,
}

/// The account's environment (`runnerEnv`): its folder, the endpoint launch settings and key
/// (fd 3 only), and nothing for default accounts.
fn account_env(ctx: &Ctx, strategy: &Value, runner: &Value) -> Result<Account, String> {
    let name = runner["account"].as_str().unwrap_or("").to_owned();
    let account = &strategy["accounts"][name.as_str()];
    let mut env = Env::new();
    let mut secrets = std::collections::BTreeMap::new();
    // Only a managed connection has launch settings and a key; `kind: endpoint` with
    // `source: opencode` takes the plain opencode env, as TS `runnerEnv` does.
    if account["connection"].is_object() {
        // `runnerEnv`: re-render `opencode.json`, point OPENCODE_CONFIG at it and read the key
        // now, at launch, so every attempt (a retry included) gets a fresh fd-3 frame. An absent
        // key fails the launch rather than starting an agent without it.
        let keys = pacer_endpoints::KeyStore::from_ctx(ctx);
        // TS reads the key before it asks the endpoint plugin for launch settings, so a missing or
        // unreadable key is what a launch reports first. Only its presence is checked here: the
        // value is read once, by `launch_env`, and never while the plugin is off.
        if let Some(source) = account["connection"]["key"].as_str()
            && !keys.has(&name, source).map_err(|e| e.to_string())?
        {
            return Err(format!("Key missing for endpoint {name}"));
        }
        let launch = match pacer_plugin_ops::bundled::require(
            ctx,
            "pacer-endpoints",
            pacer_plugin_ops::bundled::NO_ENDPOINTS,
        ) {
            Ok(()) => {
                pacer_endpoints::launch_env(ctx, &keys, Some(&name)).map_err(|e| match e {
                    pacer_endpoints::EndpointError::KeyMissing(_) => {
                        format!("Key missing for endpoint {name}")
                    }
                    other => other.to_string(),
                })?
            }
            // An installed endpoint plugin stands in while the bundled one is off.
            Err(off) => pacer_endpoints::plugin::standing_in(ctx, off)
                .and_then(|plugin| plugin.launch_env(ctx, &keys, &strategy["accounts"], &name))
                .map_err(|e| e.message)?,
        };
        secrets = launch.secrets_for_frame();
        env.extend(launch.env);
        return Ok(Account { name, env, secrets });
    }
    let kind = account["kind"].as_str().unwrap_or("");
    if matches!(kind, "claude" | "codex")
        && !matches!(
            account["source"].as_str(),
            Some("default" | "endpoint" | "opencode")
        )
    {
        let home = account["home"]
            .as_str()
            .map(|h| match h.strip_prefix('~') {
                Some(rest) if rest.is_empty() || rest.starts_with('/') => {
                    format!("{}{rest}", ctx.home.display())
                }
                _ => h.to_owned(),
            })
            .ok_or_else(|| format!("account folder not found: {name}"))?;
        env.insert(
            if kind == "claude" {
                "CLAUDE_CONFIG_DIR"
            } else {
                "CODEX_HOME"
            }
            .into(),
            home,
        );
    }
    Ok(Account { name, env, secrets })
}

struct Placed {
    workdir: PathBuf,
    mode: Mode,
    why: String,
    note: String,
}

fn place(inner: &Inner, ctx: &Ctx, task: &Value, strategy: &Value) -> Result<Placed, String> {
    let id = task["id"].as_str().unwrap_or("");
    let repo = task["brief"]["repo"].as_str().unwrap_or("");
    let git = git_info(repo);
    let reused = task["worktree"].as_str().filter(|w| !w.is_empty());
    let top = git.as_ref().map_or_else(|_| real(repo), |g| real(&g.top));
    let busy = workspace_busy(inner, ctx, id, reused.unwrap_or(&top));
    let dirty = git
        .as_ref()
        .ok()
        .and_then(|g| worktree_dirty(&g.top))
        .unwrap_or(false);
    let requested = match task["placement"]["requested"].as_str() {
        Some("current") => Requested::Current,
        Some("new") => Requested::New,
        _ => Requested::Auto,
    };
    let (default_mode, configured_base) = worktree_mode(strategy);
    let mut placement = match reused {
        Some(w) => reuse_worktree_placement(w, repo),
        None => resolve_placement(
            &PlacementTask {
                research: task["kind"] == "research",
                requested,
                reason: task["placement"]["reason"].as_str(),
                goal: task["brief"]["goal"].as_str(),
                context: task["brief"]["context"].as_str(),
                scope: task["brief"]["scope"].as_str(),
            },
            default_mode,
            busy,
            dirty,
        ),
    };
    let mut note = String::new();
    if placement.mode == Mode::New
        && let Err(error) = &git
    {
        if task["interactionMode"] == "conversation" {
            return Err(format!("Cannot create an isolated conversation: {error}"));
        }
        note = format!("ran in place: {error}\n\n");
        placement.mode = Mode::Current;
    }
    if let Some(refusal) =
        placement_refusal(&placement, reused.is_some(), busy, dirty && git.is_ok())
    {
        return Err(refusal.to_owned());
    }
    let mut workdir = PathBuf::from(repo);
    if placement.mode == Mode::New
        && let Ok(info) = &git
    {
        let path = task_worktree_path(&inner.home, &info.top, id);
        if let Some(w) = reused {
            if !Path::new(w).exists() {
                return Err(
                    "original task worktree is unavailable; restore it before retrying".into(),
                );
            }
            workdir = PathBuf::from(w);
        } else if path.exists()
            && run(
                &[
                    "git",
                    "-C",
                    &info.top,
                    "show-ref",
                    "--verify",
                    "--quiet",
                    &format!("refs/heads/pacer/{id}"),
                ],
                None,
                Duration::from_secs(10),
            )
            .code
                == 0
        {
            workdir = if info.sub.is_empty() {
                path
            } else {
                path.join(&info.sub)
            };
        } else {
            let brief = BaseBrief {
                base: task["brief"]["base"].as_str().map(str::to_owned),
                worktree_base: (task["brief"]["worktree_base"] == "head"
                    || task["brief"]["worktreeBase"] == "head")
                    .then_some(WorktreeBase::Head),
            };
            let base = resolve_worktree_base(
                &info.top,
                &brief,
                configured_base.as_deref(),
                default_mode == WorktreeMode::ChildOfCurrent && requested != Requested::New,
            )?;
            // The intent is on disk before git changes anything (`worktreeIntent`).
            let target = task_worktree_path(&inner.home, &info.top, id);
            store::try_update(&inner.home, id, ctx.now, |t| {
                t["worktreeIntent"] = json!({"attempt": t["run"]["attempt"], "providerId": "pacer-exec-direct",
                    "repoTop": info.top, "repoMain": info.top, "path": text(&target),
                    "workdir": text(&target), "branch": format!("pacer/{id}"), "baseSha": base.sha});
                t["baseBranch"] = json!(base.base);
                t["baseSha"] = json!(base.sha);
            })
            .map_err(|e| format!("recording the worktree intent failed: {e}"))?;
            let w = create_task_worktree(&inner.home, info, id, &base.sha)?;
            workdir = w.workdir;
            if dirty {
                note = format!(
                    "note: {} has uncommitted changes; the task's worktree starts from {} without them\n\n",
                    info.top, base.base
                );
            }
        }
    }
    if placement.mode == Mode::New && !workdir.is_dir() {
        let sub = git.as_ref().map_or("", |g| g.sub.as_str());
        return Err(format!(
            "{sub} is not in the commit the task's worktree starts from; commit it, or run the task in the current checkout"
        ));
    }
    Ok(Placed {
        workdir,
        mode: placement.mode,
        why: placement.why,
        note,
    })
}

pub(super) fn prepare(inner: &Inner, ctx: &Ctx, task: &Value) -> Result<Ready, Refusal> {
    let id = task["id"].as_str().unwrap_or("").to_owned();
    let executor = task["executor"].as_str().unwrap_or("").to_owned();
    let attempt = task["run"]["attempt"].as_u64().unwrap_or(1) as usize;
    let started_at = ctx.now;
    let refuse = |text: String, code: i32, model: Option<String>| Refusal {
        text,
        code,
        executor: executor.clone(),
        model,
        started_at,
        stopped: false,
        unverified: None,
    };
    pause(inner, ctx, "reserve");
    let strategy = inner.host.strategy().map_err(|e| refuse(e.0, 1, None))?;
    let runner = resolve_runner(&strategy, &executor)
        .ok_or_else(|| refuse(format!("runner not configured: {executor}"), 1, None))?
        .clone();
    let agent = runner["agent"].as_str().unwrap_or(&executor).to_owned();
    // Strict work is checked again, right before anything is made for the launch (fail closed).
    let strict =
        match super::strict::prepare(inner, ctx, task, &strategy, &executor, &agent, attempt) {
            Ok(strict) => strict,
            Err(Refused::Unverified(reason)) => {
                return Err(Refusal {
                    unverified: Some(format!(
                        "Native subagent control unverified for {executor}: {reason}"
                    )),
                    ..refuse(reason, 1, None)
                });
            }
            Err(Refused::Failed(text)) => return Err(refuse(text, 1, None)),
        };
    let terminal = super::interactive::kind_of(task);
    // The certificate covers headless launches only: no terminal ever runs strict work.
    if strict.is_some() && terminal.is_some() {
        return Err(refuse(super::interactive::STRICT.into(), 1, None));
    }
    // A managed task runs the model its decision selected, and records the tier it was chosen under.
    let managed = crate::drain::selected(&inner.home, task);
    let model = match &managed {
        Some(selected) => selected.model.clone(),
        None => task["model"]
            .as_str()
            .or(runner["model"].as_str())
            .map(str::to_owned),
    };
    let tier = managed.and_then(|selected| selected.tier);
    let driver_id = if terminal.is_some() {
        super::interactive::DRIVER
    } else {
        driver_of(&agent).ok_or_else(|| {
            refuse(
                format!("{agent} has no structured agent protocol; not available in this build"),
                1,
                model.clone(),
            )
        })?
    };
    let account = account_env(ctx, &strategy, &runner).map_err(|e| refuse(e, 1, model.clone()))?;
    // Every local attempt is owned by the bundled `pacer-exec-direct` plugin: with its row off the
    // call is refused as `PluginRegistry.call` refuses it, before anything is recorded.
    if let Some(why) = pacer_plugin_ops::bundled::unavailable(ctx, "pacer-exec-direct") {
        return Err(refuse(why, 1, model.clone()));
    }
    let dir = PathBuf::from(task["run"]["dir"].as_str().unwrap_or(""));
    let id_ref = id.as_str();
    // Placement is on the record before the wrapper exists, and before another session is let into
    // the checkout: every start in one takes this lock (`withLock(ctx,'session-create')`).
    let options = LockOptions {
        timeout: Duration::from_secs(120),
        stale: Duration::from_secs(600),
    };
    let placed = with_lock(ctx, "session-create", options, || {
        let placed = place(inner, ctx, task, &strategy)?;
        store::try_update(&inner.home, id_ref, ctx.now, |t| {
            let requested = t["placement"]["requested"].clone();
            let requested = if requested.is_null() {
                json!("auto")
            } else {
                requested
            };
            t["placement"]["requested"] = requested;
            t["placement"]["mode"] = json!(placed.mode.as_str());
            t["placement"]["why"] = json!(placed.why);
            t["worktree"] = json!(text(&placed.workdir));
            // As in TypeScript, a conversation belongs to no provider: it is never taken over.
            if terminal.is_none() {
                t["executorProvider"] = json!("pacer-exec-direct");
            } else if let Some(m) = t.as_object_mut() {
                m.remove("executorProvider");
            }
            t["attemptStartedAt"] = json!(ctx.now);
            t["pendingAttempt"] = json!({"model": model,
            "usageAtStart": {"account": account.name, "usedPct": null, "window": null,
                "at": ctx.now, "stale": true}});
            if let Some(tier) = &tier {
                t["pendingAttempt"]["tier"] = tier.clone();
            }
            t["startIntent"] =
                json!({"attempt": attempt, "providerId": "pacer-exec-direct", "dir": text(&dir)});
        })
        .map_err(|e| format!("recording the attempt failed: {e}"))?;
        Ok(placed)
    })
    .unwrap_or_else(|e| Err(format!("the checkout could not be reserved: {e}")))
    .map_err(|e| refuse(e, 1, model.clone()))?;
    let repo = task["brief"]["repo"].as_str().unwrap_or("");
    let shown = if placed.mode == Mode::New {
        if task["worktree"].is_string() {
            format!(
                "{} (the task worktree; keep its current branch; do not edit {repo} itself)",
                text(&placed.workdir)
            )
        } else {
            format!(
                "{} (a new git worktree of {repo} on branch pacer/{id}; do not edit {repo} itself)",
                text(&placed.workdir)
            )
        }
    } else {
        repo.to_owned()
    };
    // R48 step 2: a resumed session gets the turn, not the brief again. A driver that may start
    // a new session in its place (ACP without `session/load`) is given the whole brief, which
    // already carries the answer or the feedback.
    let resumed = task["harnessResume"]
        .as_str()
        .zip(task["resumeTurn"]["text"].as_str());
    // S5.6: a message turn claims the task's pending messages now, at launch, and sends them as
    // its turn. The claim is idempotent per turn, so a launch made again sends the same set.
    let message_turn = if task["pendingTurn"]["id"].is_string() {
        pacer_store::TaskStore::open(&inner.home)
            .and_then(|mut s| pacer_lifecycle::message_turn::claim_turn(&mut s, task, ctx.now))
            .map_err(|e| {
                refuse(
                    format!("claiming the turn's messages failed: {e}"),
                    1,
                    model.clone(),
                )
            })?
    } else {
        None
    };
    let prompt = match (&message_turn, resumed) {
        (Some(turn), Some(_)) if driver_id != pacer_agents::acp::DRIVER_ID => turn.prompt.clone(),
        (Some(turn), _) => [
            super::prompt::build_prompt(&task["brief"], &id, &shown),
            turn.replay.clone(),
            turn.prompt.clone(),
        ]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n"),
        (None, Some((_, turn))) if driver_id != pacer_agents::acp::DRIVER_ID => turn.to_owned(),
        (None, _) if terminal == Some(pacer_interactive::Kind::Conversation) => {
            super::prompt::conversation(&task["brief"])
        }
        (None, _) if task["kind"] == "orchestrate" => task["brief"]["goal"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        _ => super::prompt::build_prompt(&task["brief"], &id, &shown),
    };
    let service: Env = ctx
        .env
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    // Strict work runs with exactly the service environment its certification checked.
    let base = if strict.is_some() {
        TerminalEnv::Service {
            reason: super::strict::SERVICE_ENV.into(),
        }
    } else {
        inner.login.terminal_env(&service, &placed.workdir)
    };
    let built = executor_env(&base, &service, &account.env, &id, &placed.workdir);
    let mut env = built.env.clone();
    // `execution.build_cache`: share compiled Rust dependencies across tasks through sccache (#1538).
    env.extend(pacer_exec::build_cache::build_cache_env(
        &env,
        pacer_exec::build_cache::build_cache_configured(&ctx.pacer_home),
        task["brief"]["repo"].as_str(),
    ));
    let ready = |pid| Ready {
        id: id.clone(),
        attempt,
        dir: dir.clone(),
        executor: executor.clone(),
        agent: agent.clone(),
        driver: driver_id.to_owned(),
        model: model.clone(),
        account: account.name.clone(),
        workdir: placed.workdir.clone(),
        mode: placed.mode,
        started_at,
        pid,
        timeout_s: task["timeoutS"].as_f64().unwrap_or(1800.0),
        terminal,
    };
    if let Some(kind) = terminal {
        use super::interactive::{NotStarted, Start, start};
        pause(inner, ctx, "prepared");
        let started = start(Start {
            inner,
            ctx,
            task,
            kind,
            attempt,
            dir: &dir,
            executor: &executor,
            agent: &agent,
            model: model.as_deref(),
            strategy: &strategy,
            account: &account,
            workdir: &placed.workdir,
            mode: placed.mode,
            note: &placed.note,
            started_at,
            built: &built,
            env,
            prompt,
        });
        return match started {
            Ok(()) => Ok(ready(0)),
            Err(NotStarted::Failed(text, code)) => Err(refuse(text, code, model.clone())),
            Err(NotStarted::Stopped) => Err(Refusal {
                stopped: true,
                ..refuse("stopped before an executor ran".into(), 143, model.clone())
            }),
        };
    }
    let drivers = pacer_agents::registry();
    let driver = drivers.get(driver_id).ok_or_else(|| {
        refuse(
            format!("driver {driver_id} is not registered"),
            1,
            model.clone(),
        )
    })?;
    let mut account_vars = std::collections::BTreeMap::new();
    if let Some(v) = service.get("OPENCODE_CONFIG_CONTENT") {
        account_vars.insert("OPENCODE_CONFIG_CONTENT".to_owned(), v.clone());
    }
    let session = match resumed {
        Some((s, _)) => SessionSpec::Resume { id: s.to_owned() },
        None => SessionSpec::New {
            id: (driver_id == pacer_agents::claude::DRIVER_ID)
                .then(|| {
                    task["orchestratorSession"]["id"]
                        .as_str()
                        .map(str::to_owned)
                })
                .flatten(),
        },
    };
    let spec = driver
        .launch(
            &TaskView {
                id: id.clone(),
                brief: prompt.clone(),
                cwd: text(&placed.workdir),
            },
            &RunnerSpec {
                executor: agent.clone(),
                model: model.clone(),
                account_env: account_vars,
            },
            &AttemptPlan {
                attempt: attempt as u32,
                session,
                launch: DriverLaunch::autonomous(),
            },
        )
        .map_err(|e| refuse(e.to_string(), 1, model.clone()))?;
    let mut argv = spec.argv.clone();
    let path = env.get("PATH").cloned().unwrap_or_default();
    match pacer_agents::program::resolve_program(&argv[0], &path) {
        Some(found) => argv[0] = text(&found),
        None => {
            return Err(refuse(
                format!("{}: command not found", argv[0]),
                127,
                model,
            ));
        }
    }
    // The settings file is written once the run directory exists (`launch::prepare` makes it);
    // the argv names it now.
    if strict.as_ref().is_some_and(|s| s.settings.is_some()) {
        argv = super::strict::claude_argv(&argv, &super::strict::settings_path(&dir));
    }
    env.extend(spec.env.clone());
    env.remove("PACER_ENFORCEMENT_TOKEN");
    env.extend(
        super::credentials::issue(ctx, task, attempt).map_err(|e| refuse(e, 1, model.clone()))?,
    );
    if let Some(strict) = &strict {
        env.insert("PACER_ENFORCEMENT_MODE".into(), "strict".into());
        env.insert(
            "PACER_GUARD_FAILURE_MARKER".into(),
            strict.marker.to_string_lossy().into_owned(),
        );
    }
    // The brief is the first turn (service side); keep a copy for the tracker.
    let file = Launch {
        driver: driver_id.to_owned(),
        argv,
        cwd: placed.workdir.clone(),
        env_names: env.keys().cloned().collect(),
        profile: pacer_exec::driver::ProfileRecord::Autonomous,
        session: spec.session.clone(),
        socket: PathBuf::new(),
        umask: built.umask.clone(),
        secrets: !account.secrets.is_empty(),
        journal_cap_bytes: journal_cap(ctx),
        stop_grace_ms: None,
    };
    launch::prepare(&dir, file).map_err(|e| refuse(e.to_string(), 1, model.clone()))?;
    if let Some(Strict {
        settings: Some(settings),
        ..
    }) = &strict
    {
        super::strict::write_settings(&dir, settings).map_err(|e| {
            refuse(
                format!("the strict Claude settings could not be written: {e}"),
                1,
                model.clone(),
            )
        })?;
    }
    let _ = pacer_foundation::fsutil::write_private(&dir.join("turn.txt"), prompt.as_bytes());
    let _ = pacer_foundation::fsutil::write_private(
        &dir.join("environment.json"),
        &serde_json::to_vec(&built.record).unwrap_or_default(),
    );
    pause(inner, ctx, "prepared");
    // R52: a stop that landed during the reserve or the preparation ends it before anything runs.
    if store::read(&inner.home, id_ref).is_some_and(|t| !t["stopPending"].is_null()) {
        return Err(Refusal {
            stopped: true,
            ..refuse("stopped before an executor ran".into(), 143, model.clone())
        });
    }
    let started = start_attempt(
        &inner.cfg.exe,
        &dir,
        &env,
        (!account.secrets.is_empty()).then_some(&account.secrets),
        Some(&inner.reaper),
    )
    .map_err(|e| refuse(e.to_string(), 1, model.clone()))?;
    pause(inner, ctx, "spawned");
    let recorded = store::try_update(&inner.home, id_ref, ctx.now, |t| {
        t["run"]["state"] = json!("spawned");
        t["run"]["pid"] = json!(started.pid);
        t["run"]["startedAt"] = json!(started_at);
        t["run"]["mode"] = json!(placed.mode.as_str());
        t["run"]["executor"] = json!(executor);
        if !inner.cfg.version.is_empty() {
            t["runnerPacer"] = json!(inner.cfg.version);
        }
        if !placed.note.is_empty() {
            t["runNote"] = json!(placed.note);
        }
    });
    if let Err(e) = recorded {
        // Never leave an agent running that the record does not know about: the wrapper, then
        // the agent's own group, which `kill_tree` on the wrapper does not reach (R1-N1).
        use nix::sys::signal::Signal;
        pacer_exec::procs::kill_tree(started.pid, Signal::SIGTERM);
        std::thread::sleep(std::time::Duration::from_secs(2));
        pacer_exec::procs::kill_tree(started.pid, Signal::SIGKILL);
        super::track::stop_agent_group(inner, &dir, started.pid);
        return Err(refuse(
            format!("recording the started attempt failed: {e}"),
            1,
            model.clone(),
        ));
    }
    Ok(ready(started.pid))
}

/// Test seam: holds the launch at a write-ahead step (`reserve`, `prepared` or `spawned`) so a
/// scenario can crash the service inside that window. The marker file says the step was reached.
#[cfg(feature = "test-seams")]
fn pause(inner: &Inner, ctx: &Ctx, at: &str) {
    if ctx.env.get("PACER_TEST_PAUSE_AT").map(String::as_str) != Some(at) {
        return;
    }
    let ms = ctx
        .env
        .get("PACER_TEST_PAUSE_MS")
        .and_then(|v| v.parse().ok())
        .unwrap_or(60_000u64);
    let _ = std::fs::write(inner.home.join(format!(".paused-{at}")), "");
    std::thread::sleep(Duration::from_millis(ms));
}
#[cfg(not(feature = "test-seams"))]
fn pause(_: &Inner, _: &Ctx, _: &str) {}

#[cfg(feature = "test-seams")]
fn journal_cap(ctx: &Ctx) -> Option<u64> {
    ctx.env
        .get("PACER_TEST_JOURNAL_CAP")
        .and_then(|v| v.parse().ok())
}
#[cfg(not(feature = "test-seams"))]
fn journal_cap(_: &Ctx) -> Option<u64> {
    None
}

#[cfg(test)]
#[path = "endpoint_account_tests.rs"]
mod endpoint_account_tests;
