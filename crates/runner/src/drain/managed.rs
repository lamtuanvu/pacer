//! Managed work in the drain (`resolveTaskDispatch` and `reserveDispatch`,
//! `src/dispatch/runtime.ts`, called from `src/tasks/runner.ts`): a task with a work node is
//! routed by the decision engine the strategy names (a plugin, or the ladder), not by the plain
//! ranking. The engine's candidates are filtered by route policy (a removed runner is resolved
//! again without it), the chosen one is reserved in `work_reservations` and `work_decisions`,
//! and a second resolve right before the launch decides whether that choice still stands.
use super::{
    Budget, Drain, Report, Step,
    decide::Routed,
    epoch::{Check, Epoch, capture},
    hold::{self, Written},
    host::{DrainError, DrainHost, Resolve},
};
use pacer_foundation::{
    Ctx,
    api::CoreError,
    lock::{LockOptions, with_lock},
};
use pacer_lifecycle::{AdmissionState, get_work, work_grants::append_work_event};
use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};

/// Whether a resolve judges its runners by native-control enforcement, as `previewDispatch`
/// does for a task id: strict work only (`work.options.delegationEnforcement`).
fn strict(work: &Value) -> bool {
    work["options"]["delegationEnforcement"] == "strict"
}

/// The engine's answer for one managed task, after route policy.
pub(super) struct Dispatched {
    pub preview: Value,
    /// Its ranked candidates in its order, only for the runners route policy allowed.
    pub candidates: Vec<Value>,
    /// Those runners, in order, the requested executor first when it is among them.
    pub permitted: Vec<String>,
    /// Runners the tool needs and route policy removed from the resolve.
    pub excluded: Vec<String>,
}

pub(super) enum Resolved {
    Ready(Box<Dispatched>),
    /// The task was refused, held or must be read again.
    Step(Step),
}

/// What a managed task's latest decision selected for its attempt (`selectedDispatchModel` and
/// `selectedDispatchTier`, `src/dispatch/runtime.ts`, read by `runner.ts` `:719` and `:748`).
pub(crate) struct Selected {
    /// The candidate's exact model, or none to leave the executor's default.
    pub model: Option<String>,
    /// The tier explanation, with the difficulty the task asked for.
    pub tier: Option<Value>,
}

/// `None` unless the task's latest decision ranked a candidate.
pub(crate) fn selected(home: &std::path::Path, task: &Value) -> Option<Selected> {
    let id = task["id"].as_str()?;
    let mut state = AdmissionState::open(home).ok()?;
    let work = state.work(id).ok()??;
    let data: String = state
        .tasks
        .connection()
        .ok()?
        .query_row(
            "SELECT data FROM work_decisions WHERE task_id=? ORDER BY attempt DESC LIMIT 1",
            [id],
            |r| r.get(0),
        )
        .ok()?;
    let preview: Value = serde_json::from_str(&data).ok()?;
    if preview["proposal"]["state"] != "ranked" {
        return None;
    }
    let wanted = match &preview["selectedCandidateId"] {
        Value::Null => &preview["proposal"]["choices"][0]["id"],
        chosen => chosen,
    };
    let candidate = preview["request"]["candidates"]
        .as_array()?
        .iter()
        .find(|c| &c["id"] == wanted);
    let binding = candidate.map(|c| &c["binding"]);
    let model = binding
        .filter(|b| b["kind"] == "exact")
        .and_then(|b| b["id"].as_str().map(str::to_owned));
    let tier = preview["proposal"]["tier"].as_object().map(|tier| {
        let mut tier = Value::Object(tier.clone());
        let source = task["difficultySource"].as_str();
        tier["requestedDifficulty"] = match source {
            Some("unspecified") => json!("unspecified"),
            _ => json!(task["difficulty"].as_str().unwrap_or("unspecified")),
        };
        tier["difficultySource"] = json!(match source {
            Some("brief") => "explicit",
            Some("unspecified") => "unspecified",
            _ => "legacy",
        });
        tier["effectiveDifficulty"] = task["difficulty"]
            .as_str()
            .or_else(|| work["options"]["difficulty"].as_str())
            .map_or(json!("standard"), |d| json!(d));
        tier
    });
    Some(Selected { model, tier })
}

/// The candidate ids the task already ran and, for the runner-level preference, the executors
/// of those attempts. Only a retry after a limit or a broken executor has any (`triedCandidates`
/// of the runner's attempt loop); the decision of attempt `n` names the candidate it ran.
fn tried(
    state: &mut AdmissionState,
    task: &Value,
) -> Result<(Vec<String>, Vec<String>), DrainError> {
    if task["fallbackPending"] != true {
        return Ok((Vec::new(), Vec::new()));
    }
    let attempts = task["attempts"].as_array().cloned().unwrap_or_default();
    let runners = attempts
        .iter()
        .filter_map(|a| a["executor"].as_str().map(str::to_owned))
        .collect();
    let id = task["id"].as_str().unwrap_or_default();
    let db = state.tasks.connection()?;
    let mut rows = db.prepare(
        "SELECT data FROM work_decisions WHERE task_id=? AND attempt<=? ORDER BY attempt",
    )?;
    let rows = rows.query_map(params![id, attempts.len() as i64], |r| {
        r.get::<_, String>(0)
    })?;
    let mut candidates = Vec::new();
    for data in rows {
        let data: Value = serde_json::from_str(&data?).unwrap_or(Value::Null);
        if let Some(candidate) = data["selectedCandidateId"].as_str() {
            candidates.push(candidate.to_owned());
        }
    }
    Ok((candidates, runners))
}

/// The runners the task's tool needs rule out (`admission.toolExcluded`).
fn tool_excluded(strategy: &Value, routed: &Routed) -> Vec<String> {
    let Some(tool) = &routed.tool else {
        return Vec::new();
    };
    strategy["runners"]
        .as_object()
        .into_iter()
        .flat_map(|runners| runners.keys())
        .filter(|id| !tool.qualified.contains(id))
        .cloned()
        .collect()
}

/// The proposal's choices as the request's candidates, in the engine's order; none unless the
/// engine ranked.
fn ranked_candidates(preview: &Value) -> Vec<Value> {
    if preview["proposal"]["state"] != "ranked" {
        return Vec::new();
    }
    let all = preview["request"]["candidates"].as_array();
    preview["proposal"]["choices"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|choice| all?.iter().find(|c| c["id"] == choice["id"]).cloned())
        .collect()
}

/// `STRICT_INTERACTIVE_REASON` (`src/dispatch/enforcement.ts`).
pub(super) const STRICT_INTERACTIVE_REASON: &str = "Native subagent control is certified only for headless launches; remove the runner's session: interactive or set it to headless";

/// `strictInteractiveRefusal`: the runner whose explicit `session: interactive` alone blocks
/// strict work, the requested one, or the first when every runner is blocked that way.
pub(super) fn strict_interactive_refusal(
    preview: &Value,
    requested: Option<&str>,
) -> Option<String> {
    let excluded = preview["excluded"].as_array()?;
    let text = |e: &Value, key: &str| e[key].as_str().unwrap_or_default().to_owned();
    if let Some(requested) = requested.filter(|r| !r.is_empty()) {
        return excluded
            .iter()
            .find(|e| e["id"] == requested && text(e, "reason") == STRICT_INTERACTIVE_REASON)
            .map(|e| text(e, "id"));
    }
    let blocking: Vec<&Value> = excluded
        .iter()
        .filter(|e| e["reason"] != "planner")
        .collect();
    (!blocking.is_empty()
        && preview["request"]["candidates"]
            .as_array()
            .is_none_or(Vec::is_empty)
        && blocking
            .iter()
            .all(|e| text(e, "reason") == STRICT_INTERACTIVE_REASON))
    .then(|| text(blocking[0], "id"))
}

fn runners_of(candidates: &[Value]) -> Vec<String> {
    let mut runners: Vec<String> = Vec::new();
    for candidate in candidates {
        if let Some(runner) = candidate["runner"].as_str()
            && !runners.iter().any(|r| r == runner)
        {
            runners.push(runner.to_owned());
        }
    }
    runners
}

/// The strategy and project policy the decision was made from still hold (`JSON.stringify` of
/// the strategy and the project revision, `runner.ts` after the second resolve).
fn inputs_hold(epoch: &Epoch, task: &Value, host: &dyn DrainHost) -> Result<bool, DrainError> {
    let strategy = host.strategy()?;
    let projects = host.projects()?;
    let (live, _) = capture(task, &strategy, &projects, &epoch.repo_key);
    Ok(live.strategy_key == epoch.strategy_key
        && live.project_rev == epoch.project_rev
        && live.selection_key == epoch.selection_key)
}

impl Drain {
    /// The first resolve (`runner.ts` `:436`): ask the engine, let route policy remove runners
    /// (each removal resolves again without them), and order what is left.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn resolve(
        &self,
        ctx: &Ctx,
        state: &mut AdmissionState,
        task: &Value,
        work: &Value,
        strategy: &Value,
        routed: &Routed,
        epoch: &Epoch,
        budget: &mut Budget,
        report: &mut Report,
    ) -> Result<Resolved, DrainError> {
        let id = epoch.id.as_str();
        let (tried_candidates, tried_runners) = tried(state, task)?;
        let mut excluded = tool_excluded(strategy, routed);
        loop {
            let preview = match self.host.dispatch(
                ctx,
                &Resolve {
                    task,
                    work,
                    strategy,
                    tried: &tried_candidates,
                    excluded: &excluded,
                    strict: strict(work),
                },
            ) {
                Ok(preview) => preview,
                Err(error) => {
                    return Ok(Resolved::Step(
                        self.unresolved(ctx, state, id, &error, report)?,
                    ));
                }
            };
            match epoch.check(state, self.host.as_ref())? {
                Check::Current(_) => {}
                Check::Changed => return Ok(Resolved::Step(Step::Retry)),
                Check::Gone => return Ok(Resolved::Step(Step::Done)),
            }
            let candidates: Vec<Value> = ranked_candidates(&preview)
                .into_iter()
                .filter(|c| {
                    !c["runner"]
                        .as_str()
                        .is_some_and(|r| excluded.iter().any(|e| e == r))
                })
                .collect();
            let runners = runners_of(&candidates);
            let allowed = if runners.is_empty() {
                Vec::new()
            } else {
                match self.authorize(id, &runners, budget) {
                    Ok(allowed) => allowed,
                    Err(detail) => {
                        match epoch.check(state, self.host.as_ref())? {
                            Check::Current(_) => {}
                            Check::Changed => return Ok(Resolved::Step(Step::Retry)),
                            Check::Gone => return Ok(Resolved::Step(Step::Done)),
                        }
                        if hold::hold(state, id, ctx.now, &format!("Route policy: {detail}"))?
                            == Written::Yes
                        {
                            report.held.push(id.to_owned());
                        }
                        return Ok(Resolved::Step(Step::Done));
                    }
                }
            };
            // A model engine may offer only its next choice: resolve again with the runners
            // route policy removed. Every repeat removes at least one runner.
            let removed: Vec<String> = runners
                .iter()
                .filter(|r| !allowed.contains(r))
                .cloned()
                .collect();
            if !removed.is_empty() {
                excluded.extend(removed);
                continue;
            }
            // `filterExecutors` over the engine's runners, unless the requested executor is among
            // them and untried (`runner.ts` `:481`).
            let requested = task["requestedExecutor"].as_str().filter(|r| !r.is_empty());
            let pinned = requested.is_some_and(|r| {
                !tried_runners.iter().any(|t| t == r) && runners.iter().any(|x| x == r)
            });
            let mut permitted = if pinned {
                runners
            } else {
                let kept = self.host.filter_executors(ctx, strategy, task, &runners);
                runners.into_iter().filter(|r| kept.contains(r)).collect()
            };
            if let Some(requested) = task["requestedExecutor"].as_str().filter(|r| !r.is_empty())
                && !tried_runners.iter().any(|t| t == requested)
                && let Some(at) = permitted.iter().position(|r| r == requested)
            {
                let first = permitted.remove(at);
                permitted.insert(0, first);
            }
            return Ok(Resolved::Ready(Box::new(Dispatched {
                preview,
                candidates,
                permitted,
                excluded,
            })));
        }
    }

    /// The engine could not be asked: an error that says "try again later" (FIX8) holds the
    /// task; any other fails it with the runner's text (`pacer runner error: ...`), as the
    /// thrown error of `resolveTaskDispatch` does.
    fn unresolved(
        &self,
        ctx: &Ctx,
        state: &mut AdmissionState,
        id: &str,
        error: &CoreError,
        report: &mut Report,
    ) -> Result<Step, DrainError> {
        if !super::transient(error) {
            let text = match &error.hint {
                Some(hint) => format!("pacer runner error: {}. {hint}", error.message),
                None => format!("pacer runner error: {}", error.message),
            };
            let result = hold::failed_result(None, &text, None);
            return Ok(
                match hold::refuse(state, id, None, ctx.now, result, |_| {})? {
                    Written::Yes => {
                        report.refused.push(id.to_owned());
                        Step::Done
                    }
                    Written::Stale => Step::Retry,
                },
            );
        }
        if hold::hold(state, id, ctx.now, &format!("Dispatch: {}", error.message))? == Written::Yes
        {
            report.held.push(id.to_owned());
        }
        Ok(Step::Done)
    }

    /// The second resolve (`runner.ts` `:875`) with the revalidation compare. The task is
    /// reserved; the fresh decision must still hold the candidate that was chosen, for a runner
    /// route policy still allows, while strategy and project policy are unchanged. Only then is
    /// the reservation written again from the fresh decision. `Step::Retry` after the task went
    /// back to the queue.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn revalidate(
        &self,
        ctx: &Ctx,
        state: &mut AdmissionState,
        task: &Value,
        work: &Value,
        epoch: &Epoch,
        chosen: &Dispatched,
        routed: &Routed,
        queue: &Value,
        report: &mut Report,
    ) -> Result<Option<Step>, DrainError> {
        let id = epoch.id.as_str();
        let executor = task["executor"].as_str().unwrap_or_default();
        let original = chosen.candidates.iter().find(|c| c["runner"] == executor);
        let current = self.host.strategy()?;
        let (tried_candidates, tried_runners) = tried(state, task)?;
        // `prepareLaunch`: the picked account's usage is read again, and a runner that is now
        // ineligible is not launched (`runner.ts` `:862`).
        let prepared = self.host.prepare_launch(ctx, executor);
        let state_now = prepared.as_ref().and_then(|p| p["state"].as_str());
        let ineligible = state_now == Some("ineligible");
        // An uncertain pick yields to a runner that is eligible now, unless the task asked for
        // this one or the pick is the planner tier fallback (`runner.ts` `:872`).
        let tier_fallback = routed
            .ranking
            .ranked
            .iter()
            .any(|r| r["id"] == executor && pacer_routing::runner::truthy(&r["tierFallback"]));
        let yields = state_now == Some("uncertain")
            && task["requestedExecutor"].as_str().is_none_or(str::is_empty)
            && !tier_fallback
            && prepared
                .as_ref()
                .and_then(|p| p["eligible"].as_array())
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .any(|r| {
                    r != executor
                        && chosen.permitted.iter().any(|p| p == r)
                        && !tried_runners.iter().any(|t| t == r)
                });
        if yields {
            release(state, id)?;
            hold::requeue(state, id, ctx.now, queue)?;
            return Ok(Some(Step::Retry));
        }
        let fresh = self.host.dispatch(
            ctx,
            &Resolve {
                task,
                work,
                strategy: &current,
                tried: &tried_candidates,
                excluded: &chosen.excluded,
                strict: strict(work),
            },
        );
        let valid = match &fresh {
            _ if ineligible => false,
            Err(_) => false,
            Ok(fresh) => {
                let outer = with_lock(ctx, "slots", LockOptions::default(), || {
                    with_lock(ctx, "project-strategies", LockOptions::default(), || {
                        let live = state.read(id)?;
                        let held = live
                            .as_ref()
                            .is_some_and(|t| t["state"] == "running" && t["executor"] == executor)
                            && inputs_hold(epoch, task, self.host.as_ref())?;
                        let selected = fresh["request"]["candidates"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .find(|c| {
                                c["runner"].as_str().is_some_and(|r| {
                                    chosen.permitted.iter().any(|p| p == r)
                                        && !chosen.excluded.iter().any(|e| e == r)
                                }) && Some(&c["id"]) == original.map(|o| &o["id"])
                                    && fresh["proposal"]["state"] == "ranked"
                                    && fresh["proposal"]["choices"]
                                        .as_array()
                                        .is_some_and(|ch| ch.iter().any(|ch| ch["id"] == c["id"]))
                            });
                        Ok::<_, DrainError>(
                            held && prepared.as_ref().is_none_or(|p| {
                                self.host.launch_evidence_current(ctx, p, executor)
                            }) && self
                                .host
                                .executor_exclusion(ctx, &current, executor)
                                .is_none()
                                && match selected {
                                    Some(candidate) => {
                                        reserve_dispatch(state, ctx, id, candidate, fresh)?
                                    }
                                    None => false,
                                },
                        )
                    })
                });
                matches!(outer, Ok(Ok(Ok(true))))
            }
        };
        if valid {
            return Ok(None);
        }
        release(state, id)?;
        if let Err(error) = &fresh {
            // As for the first resolve: an error that says "later" holds the task, any other
            // fails it with the runner's text.
            if hold::requeue(state, id, ctx.now, queue)? == Written::Yes {
                return Ok(Some(self.unresolved(ctx, state, id, error, report)?));
            }
            return Ok(Some(Step::Done));
        }
        hold::requeue(state, id, ctx.now, queue)?;
        Ok(Some(Step::Retry))
    }
}

/// `releaseDispatch`.
pub(super) fn release(state: &mut AdmissionState, id: &str) -> Result<(), DrainError> {
    state
        .tasks
        .connection()?
        .execute("DELETE FROM work_reservations WHERE task_id=?", [id])?;
    Ok(())
}

fn bounded(value: &Value) -> Result<String, DrainError> {
    let text = serde_json::to_string(value).map_err(|e| DrainError::Store(e.to_string()))?;
    if text.len() > 256 * 1024 {
        return Err(DrainError::Store("Work record exceeds 256 KiB".into()));
    }
    Ok(text)
}

/// A queued or running task of the node's tree that counts against `maxConcurrent`: running
/// work other than `id`, workflow roots excluded.
fn running_under(db: &Connection, root: &str, id: &str) -> Result<usize, DrainError> {
    let count: i64 = db.query_row(
        "SELECT count(*) FROM work_nodes n JOIN tasks t ON t.id=n.task_id WHERE n.root_id=? AND t.state='running' AND n.task_id!=? AND COALESCE(json_extract(t.record,'$.kind'),'')!='workflow-root'",
        params![root, id],
        |r| r.get(0),
    )?;
    Ok(count as usize)
}

fn running_in_subtree(db: &Connection, ancestor: &str, id: &str) -> Result<usize, DrainError> {
    let count: i64 = db.query_row(
        "WITH RECURSIVE subtree(id) AS (SELECT task_id FROM work_nodes WHERE task_id=? UNION ALL SELECT child.task_id FROM work_nodes child JOIN subtree ON child.parent_id=subtree.id) SELECT count(*) FROM subtree JOIN tasks t ON t.id=subtree.id WHERE t.state='running' AND t.id!=? AND COALESCE(json_extract(t.record,'$.kind'),'')!='workflow-root'",
        params![ancestor, id],
        |r| r.get(0),
    )?;
    Ok(count as usize)
}

/// `reserveDispatch`: under the slots lock, the work node's own limits (running count of its
/// tree and of every ancestor, the deadline, pending dependencies) and the pool headroom, then
/// the `work_reservations` row, the `work_decisions` row of this attempt and the
/// `dispatch.reserved` event, in one transaction. `false` when any limit holds the candidate.
pub(super) fn reserve_dispatch(
    state: &mut AdmissionState,
    ctx: &Ctx,
    id: &str,
    candidate: &Value,
    preview: &Value,
) -> Result<bool, DrainError> {
    let Some(work) = state.work(id)? else {
        return Ok(false);
    };
    let Some(task) = state.read(id)? else {
        return Ok(false);
    };
    if !matches!(task["state"].as_str(), Some("queued" | "running"))
        || !state.pending_dependencies(id)?.is_empty()
    {
        return Ok(false);
    }
    let options = &work["options"];
    if options["expiresAt"]
        .as_f64()
        .is_some_and(|at| at <= ctx.now)
    {
        return Ok(false);
    }
    let attempt = task["attempts"].as_array().map_or(0, Vec::len) + 1;
    let root_id = work["rootId"].as_str().unwrap_or(id).to_owned();
    let db = state.tasks.connection()?;
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    let root = get_work(&tx, &root_id)
        .map_err(|e| DrainError::Store(e.0))?
        .unwrap_or(Value::Null);
    let limit = |node: &Value| {
        node["options"]["maxConcurrent"]
            .as_u64()
            .unwrap_or(u64::MAX) as usize
    };
    if running_under(&tx, &root_id, id)? >= limit(&root) {
        return Ok(false);
    }
    let mut ancestor = work["parentId"].as_str().map(str::to_owned);
    while let Some(parent) = ancestor {
        let Some(node) = get_work(&tx, &parent).map_err(|e| DrainError::Store(e.0))? else {
            break;
        };
        if running_in_subtree(&tx, &parent, id)? >= limit(&node) {
            return Ok(false);
        }
        ancestor = node["parentId"].as_str().map(str::to_owned);
    }
    let estimate = options["estimatePct"].as_f64().unwrap_or(0.0);
    let mut reserved: Vec<(String, f64)> = Vec::new();
    {
        let mut rows =
            tx.prepare("SELECT pools,estimate FROM work_reservations WHERE task_id!=?")?;
        let rows = rows.query_map([id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?)))?;
        for row in rows {
            let (pools, held) = row?;
            let pools: Vec<String> = serde_json::from_str(&pools).unwrap_or_default();
            for pool in pools {
                match reserved.iter_mut().find(|(p, _)| *p == pool) {
                    Some((_, total)) => *total += held,
                    None => reserved.push((pool, held)),
                }
            }
        }
    }
    let pools: Vec<String> = candidate["poolIds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p.as_str().map(str::to_owned))
        .collect();
    match candidate["headroom"].as_f64() {
        Some(headroom) => {
            let reserve = preview["request"]["config"]["reservePct"]
                .as_f64()
                .unwrap_or(0.0);
            let held = |pool: &String| {
                reserved
                    .iter()
                    .find(|(p, _)| p == pool)
                    .map_or(0.0, |(_, total)| *total)
            };
            if pools
                .iter()
                .any(|pool| held(pool) + estimate > headroom - reserve)
            {
                return Ok(false);
            }
        }
        None if estimate > 0.0 => return Ok(false),
        None => {}
    }
    tx.execute(
        "INSERT OR REPLACE INTO work_reservations(task_id,root_id,runner,pools,estimate,at) VALUES(?,?,?,?,?,?)",
        params![id, root_id, candidate["runner"].as_str(), bounded(&json!(pools))?, estimate, ctx.now],
    )?;
    let note = "Preview uses cached observations and makes no reservation; dispatch may differ.";
    let uncertainty: Vec<&Value> = preview["uncertainty"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|u| u.as_str() != Some(note))
        .collect();
    let mut decision = preview.clone();
    decision["uncertainty"] = json!(uncertainty);
    decision["selectedCandidateId"] = candidate["id"].clone();
    tx.execute(
        "INSERT OR REPLACE INTO work_decisions(task_id,attempt,data) VALUES(?,?,?)",
        params![id, attempt as i64, bounded(&decision)?],
    )?;
    append_work_event(
        &tx,
        id,
        ctx.now,
        "dispatch.reserved",
        &json!({"attempt": attempt, "runner": candidate["runner"], "model": candidate["binding"],
            "inputHash": preview["inputHash"], "engine": preview["engine"]}),
    )
    .map_err(|e| DrainError::Store(e.message))?;
    tx.commit()?;
    Ok(true)
}
