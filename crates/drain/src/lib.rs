#![allow(clippy::result_large_err)] // CoreError is part of the host seam API by value.

//! The queue drain (R30 to R34, FIX8 to FIX11, DROP4, DROP5; `src/tasks/drain.ts`).
//!
//! One tick takes the desktop work leases the updater honours, then walks the queued tasks in
//! launch order: pause, deadline, `nextAt`, dependencies, repository identity, routing with the
//! route policy, and the atomic reservation. A reserved task is handed to the [`Launcher`];
//! if that fails the task is queued again with the wait it had.
mod decide;
mod epoch;
mod error;
mod hold;
mod managed;
mod nobody;
mod order;
mod reserve;
mod strict;

pub use error::DrainError;
pub use pacer_runner::drain::{DrainHost, LaunchError, Launcher, Resolve};

use epoch::{Check, capture, needs_of, stopped};
use hold::Written;
use pacer_admission::{AdmissionError as LeaseError, Blocker, BlockerKind, WorkLease, begin_work};
use pacer_engine::pause::read_pause;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
    lock::{LockOptions, with_lock},
};
use pacer_lifecycle::{
    AdmissionState,
    policy::{PolicyPoint, PolicyRefusal},
};
use reserve::{Reservation, Reserved, reserve};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

/// DROP5: optimistic attempts at one task before it is held.
pub const ADMISSION_ATTEMPTS: usize = 3;
/// The route policy's budget for one tick, shared by every task (TS `policyBudget`).
const POLICY_BUDGET: Duration = Duration::from_secs(10);

/// What one tick did, by task id.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Report {
    /// Reserved and handed to the launcher.
    pub launched: Vec<String>,
    /// Failed (a terminal refusal of R33, DROP4, a deadline, a repository that cannot be used).
    pub refused: Vec<String>,
    /// Held as `waiting_retry` (a transient error, route policy, inputs that kept changing).
    pub held: Vec<String>,
    /// Left in the queue with a refreshed capacity reason.
    pub waiting: Vec<String>,
}

/// The queue drain of one service.
pub struct Drain {
    home: PathBuf,
    host: Arc<dyn DrainHost>,
    launcher: Arc<dyn Launcher>,
    read_only: bool,
}

impl Drain {
    pub fn new(home: PathBuf, host: Arc<dyn DrainHost>, launcher: Arc<dyn Launcher>) -> Self {
        Self {
            home,
            host,
            launcher,
            read_only: false,
        }
    }

    /// A read-only service never launches (R30).
    pub fn read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    /// One drain tick at `ctx.now`. Nothing happens read-only, while paused, while a desktop
    /// update holds the lease, or while another drain runs.
    pub fn tick(&self, ctx: &Ctx) -> Result<Report, DrainError> {
        let mut report = Report::default();
        if self.read_only || read_pause(ctx).is_some() {
            return Ok(report);
        }
        // An empty queue costs nothing: no lease, no boot-id probe, no admission writes.
        let mut state = AdmissionState::open(&self.home)?;
        if order::queued(&mut state)?.is_empty() {
            return Ok(report);
        }
        let operation = match begin_work(
            &self.home,
            Blocker {
                kind: BlockerKind::Operation,
                id: "queue-drain".into(),
                label: "Queue drain".into(),
            },
        ) {
            Ok(lease) => lease,
            // Queued work keeps its retry intent.
            Err(_) => return Ok(report),
        };
        let mut leases: Vec<(String, WorkLease)> = Vec::new();
        let outcome = (|| -> Result<(), DrainError> {
            for entry in order::queued(&mut state)? {
                let id = entry.task["id"].as_str().unwrap_or("").to_owned();
                match begin_work(
                    &self.home,
                    Blocker {
                        kind: BlockerKind::Task,
                        id: id.clone(),
                        label: format!("Queued task {id}"),
                    },
                ) {
                    Ok(lease) => leases.push((id, lease)),
                    Err(LeaseError::Reserved) => return Ok(()),
                    Err(error) => return Err(DrainError::Store(error.to_string())),
                }
            }
            if leases.is_empty() {
                return Ok(());
            }
            let held = LockOptions {
                timeout: Duration::ZERO,
                ..LockOptions::default()
            };
            match with_lock(ctx, "drain", held, || {
                self.run(ctx, &mut state, &leases, &mut report)
            }) {
                Ok(done) => done,
                // Another drain is running: its tick covers these tasks.
                Err(_) => Ok(()),
            }
        })();
        // Each release is independent: one busy coordination must not leak the others.
        for (_, lease) in &leases {
            let _ = lease.finish_unlaunched();
        }
        let _ = operation.finish();
        outcome.map(|()| report)
    }

    fn run(
        &self,
        ctx: &Ctx,
        state: &mut AdmissionState,
        leases: &[(String, WorkLease)],
        report: &mut Report,
    ) -> Result<(), DrainError> {
        let mut budget = Budget::new(!self.host.policy().snapshot.installed.is_empty());
        let candidates: Vec<_> = order::queued(state)?
            .into_iter()
            .filter(|q| {
                leases
                    .iter()
                    .any(|(id, _)| Some(id.as_str()) == q.task["id"].as_str())
            })
            .collect();
        for entry in candidates {
            if budget.spent() {
                break;
            }
            let id = entry.task["id"].as_str().unwrap_or("").to_owned();
            let Some((_, lease)) = leases.iter().find(|(lease_id, _)| *lease_id == id) else {
                continue;
            };
            // FIX9: a pause that begins mid-tick holds the rest.
            if read_pause(ctx).is_some() {
                break;
            }
            self.task(ctx, state, &id, lease, &mut budget, report)?;
        }
        order::refresh_positions(state, ctx.now)
    }

    /// R31: deadline, `nextAt`, dependencies, repository identity, then route admission.
    fn task(
        &self,
        ctx: &Ctx,
        state: &mut AdmissionState,
        id: &str,
        lease: &WorkLease,
        budget: &mut Budget,
        report: &mut Report,
    ) -> Result<(), DrainError> {
        let Some(task) = state.read(id)? else {
            return Ok(());
        };
        if task["state"] != "queued" || stopped(&task) {
            return Ok(());
        }
        let work = state.work(id)?;
        let rev = task["rev"].as_i64().unwrap_or(0);
        if work.as_ref().is_some_and(|w| {
            w["options"]["expiresAt"]
                .as_f64()
                .is_some_and(|at| at <= ctx.now)
        }) {
            if hold::expire(state, id, rev, ctx.now)? == Written::Yes {
                report.refused.push(id.to_owned());
            }
            return Ok(());
        }
        if task["queue"]["nextAt"]
            .as_f64()
            .is_some_and(|at| at > ctx.now)
        {
            return Ok(());
        }
        if work.is_some() && !state.pending_dependencies(id)?.is_empty() {
            return Ok(());
        }
        // Planner turns use their requested executor as a pool of one. Unassigned
        // legacy turns wait; workflow roots are bookkeeping nodes, never launches.
        if task["kind"] == "workflow-root"
            || (task["kind"] == "orchestrate"
                && (task["requestedExecutor"].as_str().is_none_or(str::is_empty)
                    || !pacer_runner::attempt::credentials::planner_ready(ctx, &task)
                        .map_err(|e| DrainError::Store(e.message))?))
        {
            return Ok(());
        }
        let projects = match self.host.projects() {
            Ok(projects) => projects,
            Err(error) => {
                hold::hold(state, id, ctx.now, &format!("Route policy: {}", error.0))?;
                report.held.push(id.to_owned());
                return Ok(());
            }
        };
        let Some(repo) = self.repo(ctx, state, &task, &projects, report)? else {
            return Ok(());
        };
        if read_pause(ctx).is_some() {
            return Ok(());
        }
        let had_work = work.is_some();
        for round in 0..ADMISSION_ATTEMPTS {
            // A root that ran out of strict routes loses its work node between rounds.
            let work = if round == 0 {
                work.clone()
            } else {
                state.work(id)?
            };
            // A root that lost its work node on this look is a plain task from here on.
            let unmanaged = had_work && work.is_none();
            match self.admit(
                ctx,
                state,
                id,
                &repo,
                work.as_ref(),
                unmanaged,
                lease,
                budget,
                report,
            )? {
                Step::Retry => {}
                Step::Done => return Ok(()),
            }
        }
        // DROP5: the inputs kept changing. A stop still wins: the hold writes nothing then.
        if hold::hold(
            state,
            id,
            ctx.now,
            "Route admission: its inputs kept changing",
        )? == Written::Yes
        {
            report.held.push(id.to_owned());
        }
        Ok(())
    }

    /// The task's repository, resolved when the stored one is missing or unverified (`:133`),
    /// and written back when its key changed. `None` when the task was failed or held.
    fn repo(
        &self,
        ctx: &Ctx,
        state: &mut AdmissionState,
        task: &Value,
        projects: &Value,
        report: &mut Report,
    ) -> Result<Option<Value>, DrainError> {
        let id = task["id"].as_str().unwrap_or("");
        let stored = &task["repo"];
        if stored.is_object() && stored["identityUnverified"] != true {
            return Ok(Some(stored.clone()));
        }
        let path = task["brief"]["repo"].as_str().unwrap_or("");
        match self.host.resolve_repo(ctx, path, projects) {
            Ok(repo) => {
                if stored["key"] != repo["key"] {
                    hold::record_repo(state, id, ctx.now, &repo)?;
                }
                Ok(Some(repo))
            }
            Err(error) if transient(&error) => {
                hold::hold(state, id, ctx.now, &describe("Repository", &error))?;
                report.held.push(id.to_owned());
                Ok(None)
            }
            Err(error) => {
                let result = hold::failed_result(None, &describe_plain(&error), None);
                if hold::refuse(state, id, None, ctx.now, result, |_| {})? == Written::Yes {
                    report.refused.push(id.to_owned());
                }
                Ok(None)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn admit(
        &self,
        ctx: &Ctx,
        state: &mut AdmissionState,
        id: &str,
        repo: &Value,
        work: Option<&Value>,
        unmanaged: bool,
        lease: &WorkLease,
        budget: &mut Budget,
        report: &mut Report,
    ) -> Result<Step, DrainError> {
        let Some(task) = state.read(id)? else {
            return Ok(Step::Done);
        };
        if stopped(&task) || task["state"] != "queued" {
            return Ok(Step::Done);
        }
        let strategy = match self.host.strategy() {
            Ok(strategy) => strategy,
            Err(error) => {
                hold::hold(state, id, ctx.now, &format!("Route policy: {}", error.0))?;
                report.held.push(id.to_owned());
                return Ok(Step::Done);
            }
        };
        let projects = match self.host.projects() {
            Ok(projects) => projects,
            Err(error) => {
                hold::hold(state, id, ctx.now, &format!("Route policy: {}", error.0))?;
                report.held.push(id.to_owned());
                return Ok(Step::Done);
            }
        };
        let repo_key = repo["key"].as_str().unwrap_or("");
        let (epoch, selection) = capture(&task, &strategy, &projects, repo_key);
        // Status can take a while and holds no lock; the epoch is checked again after it.
        let providers = match self.host.providers(ctx, &strategy) {
            Ok(providers) => providers,
            // No status yet: leave the task for the next tick.
            Err(_) => return Ok(Step::Done),
        };
        match epoch.check(state, self.host.as_ref())? {
            Check::Current(_) => {}
            Check::Changed => return Ok(Step::Retry),
            Check::Gone => return Ok(Step::Done),
        }
        let kind = self.host.task_kind(ctx, &strategy, &task);
        let needs = needs_of(&task);
        // TypeScript started a runner for a new task at once; one that waits is the drain's.
        let fresh = task["queue"].is_null() || unmanaged;
        let may_fall_back = fresh
            && work.is_none()
            && !["orchestrate", "workflow-root"].contains(&task["kind"].as_str().unwrap_or(""))
            && task["interactionMode"] != "conversation"
            && task["harnessResume"].is_null()
            && task["pendingTurn"].is_null()
            && task["attempts"].as_array().is_none_or(Vec::is_empty);
        let allow_delegation = work.is_some_and(|w| w["options"]["allowDelegation"] == true);
        let routed = match decide::route(&decide::Inputs {
            task: &task,
            strategy: &strategy,
            selection: selection.as_ref(),
            providers: &providers,
            kind: kind.as_deref(),
            needs: &needs,
            allow_delegation,
            may_fall_back,
            hosts: self.host.hosts(),
            filter: &|ranked| self.host.filter_executors(ctx, &strategy, &task, ranked),
        }) {
            Ok(routed) => routed,
            Err(refusal) => {
                return Ok(
                    match hold::refuse(state, id, Some(epoch.rev), ctx.now, refusal.result, |t| {
                        if let Some(tool) = &refusal.tool {
                            decide::apply_route_decision(t, tool, None);
                            if let Some(map) = t.as_object_mut() {
                                for key in ["executor", "runnerPid", "attemptStartedAt"] {
                                    map.remove(key);
                                }
                            }
                        }
                    })? {
                        Written::Yes => {
                            report.refused.push(id.to_owned());
                            Step::Done
                        }
                        Written::Stale => Step::Retry,
                    },
                );
            }
        };
        // The route policy runs outside every lock; the epoch is checked again after it
        // (`drain.ts` `authorizeRoute` over the ranking). A managed task's engine runners pass
        // it again in `resolve` (`runner.ts`), so a plugin is asked twice, as in TypeScript.
        let permitted: Vec<String> = match self.authorize(id, &routed.candidates, budget) {
            Ok(permitted) => permitted,
            Err(detail) => {
                match epoch.check(state, self.host.as_ref())? {
                    Check::Current(_) => {}
                    Check::Changed => return Ok(Step::Retry),
                    Check::Gone => return Ok(Step::Done),
                }
                if hold::hold(state, id, ctx.now, &format!("Route policy: {detail}"))?
                    == Written::Yes
                {
                    report.held.push(id.to_owned());
                }
                return Ok(Step::Done);
            }
        };
        match epoch.check(state, self.host.as_ref())? {
            Check::Current(_) => {}
            Check::Changed => return Ok(Step::Retry),
            Check::Gone => return Ok(Step::Done),
        }
        // A project that names executors none of which the policy leaves ends the task in
        // `reserve` (DROP4), before the engine is asked.
        let dropped = selection.is_some()
            && permitted.is_empty()
            && task["interactionMode"] != "conversation";
        // A planner turn is ranked over its planner alone and is not managed work in TypeScript
        // (`createTask`, no work node): no engine, no reservation, no native-control check.
        let planner_turn = task["kind"] == "orchestrate";
        let dispatched = match work.filter(|_| !dropped && !planner_turn) {
            Some(work) => {
                match self.resolve(
                    ctx, state, &task, work, &strategy, &routed, &epoch, budget, report,
                )? {
                    managed::Resolved::Ready(dispatched) => Some(dispatched),
                    managed::Resolved::Step(step) => return Ok(step),
                }
            }
            None => None,
        };
        let reserved = reserve(
            state,
            &Reservation {
                ctx,
                host: self.host.as_ref(),
                epoch: &epoch,
                strategy: &strategy,
                selection: selection.as_ref(),
                projects: &projects,
                repo,
                routed: &routed,
                permitted: &permitted,
                fresh,
                dispatched: dispatched.as_deref(),
            },
        )?;
        match reserved {
            Reserved::Retry => Ok(Step::Retry),
            Reserved::Gone => Ok(Step::Done),
            Reserved::Waiting => {
                report.waiting.push(id.to_owned());
                Ok(Step::Done)
            }
            Reserved::Settled => {
                let kept = state.read(id)?;
                match kept.as_ref().map(|t| t["state"].as_str()) {
                    Some(Some("failed" | "limit")) => report.refused.push(id.to_owned()),
                    _ => report.held.push(id.to_owned()),
                }
                Ok(Step::Done)
            }
            Reserved::Task { task, queue } => {
                if let (Some(chosen), Some(work)) = (dispatched.as_deref(), work)
                    && let Some(step) = self.revalidate(
                        ctx, state, &task, work, &epoch, chosen, &routed, &queue, report,
                    )?
                {
                    return Ok(step);
                }
                // Strict work is launched only on a certificate read now (`runner.ts` `:921`).
                if let Some(work) = work
                    && !planner_turn
                    && work["options"]["delegationEnforcement"] == "strict"
                    && let Some(step) = self.strict_launch(
                        ctx,
                        state,
                        &task,
                        &strategy,
                        &routed.routable,
                        &queue,
                        report,
                    )?
                {
                    return Ok(step);
                }
                self.launch(ctx, state, &task, &queue, lease)?;
                report.launched.push(id.to_owned());
                Ok(Step::Done)
            }
        }
    }

    /// The route policy over `candidates` (`authorizeRoute`): the ones it allows, in order, or
    /// the reason it refused.
    fn authorize(
        &self,
        id: &str,
        candidates: &[String],
        budget: &mut Budget,
    ) -> Result<Vec<String>, String> {
        let gate = self.host.policy();
        let started = Instant::now();
        let verdict = gate.apply(
            PolicyPoint::Route,
            &json!({"taskId": id, "candidates": candidates}),
            started + budget.left(),
        );
        budget.spend(!gate.snapshot.installed.is_empty(), started.elapsed());
        match verdict {
            Ok(outcome) => Ok(outcome.input["candidates"]
                .as_array()
                .map(|list| {
                    list.iter()
                        .filter_map(|c| c.as_str().map(str::to_owned))
                        .filter(|c| candidates.contains(c))
                        .collect()
                })
                .unwrap_or_else(|| candidates.to_vec())),
            Err(PolicyRefusal::Unavailable(message)) => Err(message),
            Err(PolicyRefusal::NotAllowed { reason, .. }) => Err(reason),
        }
    }

    /// Hand the reserved task to the launcher. A launch the launcher refuses puts the task
    /// back in the queue; the lease stays pinned as launching, as TS does, because a launch
    /// that threw may still have started a process.
    fn launch(
        &self,
        ctx: &Ctx,
        state: &mut AdmissionState,
        task: &Value,
        queue: &Value,
        lease: &WorkLease,
    ) -> Result<(), DrainError> {
        let id = task["id"].as_str().unwrap_or("");
        let started = lease
            .mark_launch_started()
            .map_err(|e| e.to_string())
            .and_then(|()| self.launcher.launch(ctx, task, lease.id()).map_err(|e| e.0));
        match started {
            Ok(pid) => {
                let _ = state.tasks.update_current(id, ctx.now, |t| {
                    if t["state"] != "running" {
                        return Err(pacer_store::StoreError::Unchanged);
                    }
                    match pid {
                        Some(pid) => t["runnerPid"] = json!(pid),
                        None => {
                            if let Some(map) = t.as_object_mut() {
                                map.remove("runnerPid");
                            }
                        }
                    }
                    Ok(())
                });
                Ok(())
            }
            Err(message) => {
                hold::requeue(state, id, ctx.now, queue)?;
                Err(DrainError::Launch {
                    task: id.to_owned(),
                    message,
                })
            }
        }
    }
}

enum Step {
    Retry,
    Done,
}

/// FIX8: an error that says "try again later" rather than "this task cannot run".
fn transient(error: &CoreError) -> bool {
    matches!(error.code, Code::Conflict | Code::Unavailable)
        || ["timed out waiting for", "not responding", "timed out"]
            .iter()
            .any(|needle| error.message.contains(needle))
}

fn describe_plain(error: &CoreError) -> String {
    match &error.hint {
        Some(hint) => format!("{} ({hint})", error.message),
        None => error.message.clone(),
    }
}

fn describe(prefix: &str, error: &CoreError) -> String {
    format!("{prefix}: {}", describe_plain(error))
}

/// The route policy's shared time budget, in force only while a policy plugin is installed.
struct Budget {
    enforced: bool,
    left: Duration,
}

impl Budget {
    fn new(enforced: bool) -> Self {
        Self {
            enforced,
            left: POLICY_BUDGET,
        }
    }
    fn spent(&self) -> bool {
        self.enforced && self.left.is_zero()
    }
    fn left(&self) -> Duration {
        self.left
    }
    fn spend(&mut self, ran: bool, elapsed: Duration) {
        if ran && self.enforced {
            self.left = self.left.saturating_sub(elapsed);
        }
    }
}

#[cfg(test)]
mod tests;
