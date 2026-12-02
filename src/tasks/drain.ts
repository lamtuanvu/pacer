import { fallbackTier } from "../dispatch/tier-fallback";
import { dispatchConfigSchema } from "../dispatch/types";
import { authorizeRoute } from "./policy-route";
import { policySummary } from "../plugins/policy";
import { CoreError } from "../core/errors";
import { getWork, pendingDependencies } from "../dispatch/work";
import { beginWorkSync, finishWorkSync, finishUnlaunchedWorkSync } from "../update/desktop/admission";
import { executorExclusion } from "../executors/availability";
import { PROJECT_STRATEGIES_LOCK, projectRevision, readProjectStrategies } from "../config/project-strategies";
import { projectSnapshot, requireProjectExecutor } from "../core/project-policy";
import { resolvePolicyRepo, requirePolicyIdentity } from "../core/project-policy";
import { loadStrategy, type Strategy } from "../config/strategy";
import { resolveRunner } from "../config/runner-id";
import { validateExecution } from "../config/execution";
import type { DecisionHooks } from "../classify/hooks";
import { activeHooks } from "../classify/active";
import { withLock } from "../core/lock";
import { readPause } from "../core/pause";
import { readBlocked } from "../executors/blocked";
import { readBroken } from "../exec/broken";
import { rankExecutors, type RankedExecutor } from "../engine/rank";
import { balanceByLoad } from "../engine/balance";
import { SLOT_STATES, slotBlock, slotUse, type SlotUse } from "../engine/slots";
import { queueCapacity } from "./capacity";
import { computeStatus, type Status } from "../engine/status";
import { remoteExclusion } from "../remote/eligibility";
import { gitInfo } from "../core/git";
import type { Ctx } from "../types";
import { spawnRunner, launchTaskRunner, type SpawnRunner } from "./api";
import { listTasksWhere, readTask, updateTask } from "./store";
import { resolvePlacement } from "./types";
import { pinTurnPlanner, plannerWaitDetail, rankTurnPlanner } from "../workflow/turn-planner";
import { goalForToolDecision, routeByRunnerTools, type ToolRouteDecision } from "../workflow/tool-route";

export interface DrainDeps {
  now?: () => number;
  hooks?: DecisionHooks;
  loadStrategy(ctx: Ctx): Strategy;
  computeStatus(ctx: Ctx, s: Strategy, o?: {includePlannerSignIn?: boolean}): Promise<Status>;
}
const defaults: DrainDeps = {loadStrategy, computeStatus};

const CAPACITY_REASONS: readonly string[] = ["no_slot", "machine_memory_pressure", "machine_load"];
/** Keep a capacity wait's reason current: machine pressure can change without any task finishing. */
const NO_EXECUTOR = "Waiting for an available executor";
/** A capacity wait, or the neutral wait this function wrote in place of a stale machine reason. */
const refreshable = (q: {reason: string; limit?: string; detail?: string}) => CAPACITY_REASONS.includes(q.reason) || (q.reason === "waiting_retry" && q.limit === "machine" && q.detail === NO_EXECUTOR);
function refreshCapacityWait(ctx: Ctx, id: string, s: Strategy, executor: string | undefined, use: SlotUse): void {
  const current = readTask(ctx, id)?.queue;
  if (!current || !refreshable(current)) return;
  const next = executor ? queueCapacity(s, executor, use) : undefined;
  if (!next) {
    // Nothing capacity-related holds it now (e.g. every executor is excluded): drop a stale machine reason.
    if (current.reason.startsWith("machine_")) updateTask(ctx, id, t => {
      if (t.state !== "queued" || !t.queue || !refreshable(t.queue)) return;
      t.queue = {reason: "waiting_retry", limit: "machine", detail: NO_EXECUTOR, since: t.queue.since, position: t.queue.position};
    });
    return;
  }
  const same = current.reason === next.reason && current.limit === next.limit && current.detail === next.detail
    && JSON.stringify(current.capacity) === JSON.stringify(next.capacity) && JSON.stringify(current.machine) === JSON.stringify(next.machine);
  if (same) return;
  updateTask(ctx, id, t => {
    if (t.state !== "queued" || !t.queue || !refreshable(t.queue)) return;
    const {since, position} = t.queue;
    t.queue = {reason: next.reason, since, position, limit: next.limit,
      ...(next.capacity ? {capacity: next.capacity} : {}), ...(next.detail ? {detail: next.detail} : {}), ...(next.machine ? {machine: next.machine} : {})};
  });
}

/** An orchestrator turn says why it waits: its planner is unavailable, or the planner is at capacity. */
function holdForPlanner(ctx: Ctx, id: string, s: Strategy, planner: string, unavailable: {reason?: string} | undefined, use: SlotUse): void {
  const wait = unavailable ? {reason: "waiting_retry" as const, detail: plannerWaitDetail(planner, unavailable.reason)} : queueCapacity(s, planner, use);
  const current = readTask(ctx, id)?.queue;
  if (!wait || !current || current.reason === wait.reason && current.detail === wait.detail && !("capacity" in wait)) return;
  updateTask(ctx, id, t => {
    if (t.state !== "queued" || !t.queue) return;
    const {since, position} = t.queue;
    t.queue = {...wait, since, position};
  });
}

/** No enabled runner advertises every need. Settle here, without waiting for a free slot or spawning a runner. */
function settleMissingTools(ctx: Ctx, id: string, why: string, missing: readonly string[]): void {
  updateTask(ctx, id, t => {
    if (t.state !== "queued" || !t.queue || !t.toolRoute) return;
    t.state = "failed";
    t.result = { status: "failed", executor: null, model: null, files: "", report: why, backend: "direct" };
    t.toolRoute = { ...t.toolRoute, qualified: [], missing: [...missing] as typeof t.toolRoute.missing, chosen: null, why };
    t.brief = { ...t.brief, goal: goalForToolDecision(t.brief.goal, { missing, why }) };
    delete t.queue;
    delete t.executor;
    delete t.runnerPid;
    delete t.attemptStartedAt;
  });
}

function toolSources(s: Strategy) {
  return Object.values(s.runners).map(runner => ({ id: runner.id, enabled: runner.enabled, tools: runner.tools }));
}

/** What admission compared: runner id, whether it is enabled, and its tool set. */
function toolsFingerprint(s: Strategy): string {
  return JSON.stringify(toolSources(s).map(runner => ({
    id: runner.id,
    enabled: runner.enabled !== false,
    tools: [...(runner.tools ?? [])].sort(),
  })).sort((a, b) => a.id.localeCompare(b.id)));
}

/** A capacity wait records the decision it waited on and drops a stale host note. */
function rememberToolDecision(ctx: Ctx, id: string, decision: ToolRouteDecision): void {
  updateTask(ctx, id, t => {
    if (t.state !== "queued" || !t.queue || !t.toolRoute) return;
    t.toolRoute = {
      ...t.toolRoute,
      qualified: [...decision.qualified],
      missing: [...decision.missing] as typeof t.toolRoute.missing,
      chosen: null,
      why: decision.why,
    };
    t.brief = { ...t.brief, goal: goalForToolDecision(t.brief.goal, decision) };
  });
}

/** Hold a queued task whose route policy refused or failed; a conflict only retries on the next drain. */
function holdForPolicy(ctx: Ctx, id: string, error: unknown): void {
  if (error instanceof CoreError && error.code === "conflict") return;
  const detail = error instanceof CoreError ? `${error.message}${error.hint ? ` (${error.hint})` : ""}` : String(error);
  const now = Date.now() / 1000;
  updateTask(ctx, id, t => {
    if (t.state !== "queued" || !t.queue) return;
    t.queue = {...t.queue, reason: "waiting_retry", detail: `Route policy: ${detail}`.slice(0, 500), nextAt: now + 30};
  });
}

/** Reserve slots before spawning so concurrent drains and runners see the same capacity. */
export async function drainQueue(ctx: Ctx, spawn: SpawnRunner = spawnRunner, deps: DrainDeps = defaults): Promise<string[]> {
  if (ctx.readOnly) return [];
  let operation: string;
  try { operation = beginWorkSync(ctx, { kind: "operation", id: "queue-drain", label: "Queue drain" }); }
  catch { return []; } // Queued work retains its existing retry intent.
  const launches = new Map<string, string>();
  try {
    for (const task of listTasksWhere(ctx, { states: ["queued"] }).filter(t => t.queue)) {
      launches.set(task.id, beginWorkSync(ctx, { kind: "task", id: task.id, label: `Queued task ${task.id}` }));
    }
    return await withLock(ctx, "drain", async () => {
    const waiting = listTasksWhere(ctx, { states: ["queued"] }).filter(t => t.queue && launches.has(t.id))
      .sort((a, b) => (getWork(ctx,b.id)?.options.priority??0)-(getWork(ctx,a.id)?.options.priority??0) || a.createdAt - b.createdAt || a.id.localeCompare(b.id));
    if (!waiting.length) return [];
    const budgetNow=deps.now??Date.now;
    let policyBudget=10_000;
    const summary=policySummary(ctx);
    const budgeted=summary.plugins>0;
    const spawned: string[] = [], hooks = deps.hooks ?? activeHooks;
    let st: Status | undefined;
    let policyChanges = 0;
    let toolRereads = 0;
    for (let index = 0; index < waiting.length; index++) {
      if(budgeted&&policyBudget<=0)break;
      let task = waiting[index];
      let toolsStale = false;
      let s = deps.loadStrategy(ctx);
      const work=getWork(ctx,task.id);
      if(work?.options.expiresAt!==undefined&&work.options.expiresAt<=Date.now()/1000){
        updateTask(ctx,task.id,t=>{t.state="failed";delete t.queue;t.result={status:"failed",executor:null,model:null,files:"",report:"Work dispatch deadline expired",backend:"direct"};});
        continue;
      }
      if(task.queue?.nextAt && task.queue.nextAt>Date.now()/1000)continue;
      if(work&&pendingDependencies(ctx,task.id).length)continue;
      const orchTurn = task.kind === "orchestrate";
      if (orchTurn) task = pinTurnPlanner(ctx, s, task);
      let snapshot: ReturnType<typeof projectSnapshot>;
      let repo: import("../api/read-model/types").RepoRef;
      try {
        repo = task.repo && !task.repo.identityUnverified ? task.repo : await resolvePolicyRepo(ctx, task.brief.repo);
        snapshot = projectSnapshot(ctx, s, repo.key);
        requireProjectExecutor(snapshot.selection, task.requestedExecutor);
        if (task.repo?.key !== repo.key) updateTask(ctx, task.id, t => { t.repo = repo; });
      } catch (error) {
        updateTask(ctx, task.id, t => {
          if (t.state !== "queued" || !t.queue) return;
          t.state = "failed"; delete t.queue;
          t.result = { status: "failed", executor: null, model: null, files: "", report: String(error), backend: "direct" };
        });
        continue;
      }
      const selection = snapshot.selection;
      const req = task.requestedExecutor;
      // A planner missing from the strategy keeps its turn waiting below.
      if (req && !orchTurn && !resolveRunner(s, req)) {
        updateTask(ctx, task.id, t => {
          if (t.state !== "queued" || !t.queue) return;
          t.state = "failed";
          delete t.queue;
          t.result = {status: "failed", executor: req, model: null, files: "", report: `${req} was removed while the task waited`, backend: "direct"};
        });
        continue;
      }
      if (readPause(ctx)) continue;
      st = await deps.computeStatus({ ...ctx, now: Date.now() / 1000 }, s, {includePlannerSignIn: orchTurn});
      const blocked = readBlocked(ctx), broken = readBroken(ctx);
      const statuses = Object.fromEntries(st.providers.map(p => [p.id, {...p,
        ...(blocked[p.id] ? {blockedReason: blocked[p.id].reason} : {}),
        ...(broken[p.id] ? {brokenReason: broken[p.id].reason} : {}),
      }]));
      const kind = await Promise.resolve().then(() => hooks.taskKind(ctx, task)).catch(() => task.kind);
      // Status and kind hooks are the in-flight window. Rank from the strategy they left behind,
      // then commit only if that same snapshot still holds.
      s = deps.loadStrategy(ctx);
      const ranking = orchTurn ? rankTurnPlanner(req!, s, statuses) : rankExecutors(kind, s, statuses, selection && { executors: selection.executors, order: "configured" }, {includePlanner:getWork(ctx,task.id)?.options.allowDelegation,
        targetTier: fallbackTier(task.difficulty, (s.dispatch ?? dispatchConfigSchema.parse({})).tierTargets)});
      let candidates = ranking.ranked.map(e => e.id);
      const live = readTask(ctx, task.id) ?? task;
      const needs = orchTurn ? [] : live.toolRoute?.needs ?? [];
      let basisRev = live.rev;
      const basisTools = toolsFingerprint(s);
      // Commit only when the task and the tool snapshot this decision used are still current.
      const admissionFresh = () => {
        const current = readTask(ctx, task.id);
        if (!current || current.rev !== basisRev || current.state !== "queued" || !current.queue) return false;
        const currentNeeds = current.toolRoute?.needs ?? [];
        if (JSON.stringify(currentNeeds) !== JSON.stringify(needs)) return false;
        return toolsFingerprint(deps.loadStrategy(ctx)) === basisTools;
      };
      let toolDecision: ToolRouteDecision | undefined;
      let qualified: ReadonlySet<string> | undefined;
      if (needs.length) {
        toolDecision = routeByRunnerTools(needs, toolSources(s));
        if (toolDecision.qualified.length === 0) {
          if (!admissionFresh()) {
            if (++toolRereads <= 20) index--;
            continue;
          }
          settleMissingTools(ctx, task.id, toolDecision.why, toolDecision.missing);
          continue;
        }
        qualified = new Set(toolDecision.qualified);
        candidates = candidates.filter(id => qualified!.has(id));
        ranking.ranked = ranking.ranked.filter(entry => qualified!.has(entry.id));
      }
      // An explicit request that does not advertise the step's needs is not a reservation.
      const pinRequest = !!req && (!qualified || qualified.has(req));
      if (pinRequest) candidates = candidates.filter(id => id === req);
      else {
        const filtered = await Promise.resolve().then(() => hooks.filterExecutors(ctx, task, candidates, s)).catch(() => candidates);
        if (Array.isArray(filtered)) candidates = candidates.filter(id => filtered.includes(id));
      }
      const eligible: string[] = [];
      for (const id of candidates) {
        if (resolveRunner(s, id)?.host) {
          const git = await gitInfo(ctx.run, task.brief.repo).catch(() => null);
          const placement = task.placement?.mode ?? resolvePlacement(task, validateExecution(s.execution).worktree, false, !!git && !("error" in git) && git.dirty).mode;
          const reason = await remoteExclusion(ctx, s, id, {repo: task.brief.repo, placement}, {skipSlots: true});
          if (reason) { ranking.excluded.push({id, reason}); continue; }
        }
        eligible.push(id);
      }
      // Bind the receipt to the goal the attempt will see. A later rewrite would change the
      // revision the receipt holds and cancel the admission it just made.
      if (needs.length && toolDecision && toolDecision.qualified.length > 0 && eligible.length > 0) {
        const why = toolDecision.why;
        const written = updateTask(ctx, task.id, t => {
          if (t.state !== "queued" || !t.queue) return;
          const next = goalForToolDecision(t.brief.goal, { missing: [], why });
          if (t.brief.goal !== next) t.brief = { ...t.brief, goal: next };
        });
        basisRev = written.rev;
      }
      let routeAdmission: Awaited<ReturnType<typeof authorizeRoute>>;
      const policyStarted=budgetNow();
      try {
        routeAdmission=await authorizeRoute({...ctx,now:Date.now()/1000},task.id,eligible,{
          strategy:current=>deps.loadStrategy(current),contextFingerprint:()=>JSON.stringify({repo:snapshot.repoKey,projectRevision:snapshot.rev}),
        });
      } catch (error) {
        // Route admission concerns this task only: hold it with the reason and keep draining.
        holdForPolicy(ctx, task.id, error);
        continue;
      } finally {
        if(budgeted)policyBudget-=Math.max(0,budgetNow()-policyStarted);
      }
      for(const [id,plugin] of Object.entries(routeAdmission.excludedBy)) ranking.excluded.push({id,reason:`excluded by plugin ${plugin}`});
      const permitted=routeAdmission.candidates;
      let policyChanged = false;
      try { await withLock(ctx, "slots", async () => {
        const reserved = await withLock(ctx, PROJECT_STRATEGIES_LOCK, async () => {
        routeAdmission.revalidate();
        requirePolicyIdentity(ctx, repo);
        if (projectRevision(readProjectStrategies(ctx), snapshot.repoKey) !== snapshot.rev) { policyChanged = true; return; }
        const current = readTask(ctx, task.id);
        if (current?.state !== "queued" || !current.queue || readPause(ctx)) return;
        // Tools, the project allowlist and the reservation commit together. A stale snapshot
        // retries the whole decision, including project exhaustion.
        if (needs.length && !admissionFresh()) { toolsStale = true; return; }
        if (selection && !permitted.length && task.interactionMode !== "conversation" && !orchTurn) {
          updateTask(ctx, task.id, t => {
            routeAdmission.revalidate();
            t.state = "limit"; delete t.queue;
            const reasons = ranking.excluded.map(e => `${e.id}: ${e.reason}`).join(", ") || "no choices passed the routing filter";
            t.result = {status:"limit",executor:null,model:null,files:"",report:`no project executor available (${reasons})`,backend:"direct"};
          });
          return;
        }
        const use = slotUse(listTasksWhere(ctx, { states: SLOT_STATES }),ctx);
        // Balance reorders the permitted candidates within a band by load before the first fit;
        // with balance off, permitted keeps its own order exactly as `permitted.find` did before.
        // Membership never changes: the budget bands and the routing exclusions still decide who
        // is a candidate.
        let slotCandidates: readonly string[];
        if (s.pacing.balance === "least-loaded") {
          const byId = new Map(ranking.ranked.map(e => [e.id, e] as const));
          const rankedPermitted: RankedExecutor[] = [];
          const rest: string[] = [];
          for (const id of permitted) {
            const e = byId.get(id);
            if (e) rankedPermitted.push(e); else rest.push(id);
          }
          slotCandidates = [...balanceByLoad(rankedPermitted, s, use, statuses).map(e => e.id), ...rest];
        } else slotCandidates = permitted;
        // A planner tier fallback pick waits for its own slot instead of falling to an executor below the tier.
        // Managed work is ranked by its dispatch engine, which the runner follows instead.
        const head = ranking.ranked[0];
        const tierHead = !req && !getWork(ctx, task.id) && head?.tierFallback && slotCandidates.includes(head.id) && !executorExclusion(ctx, s, head.id) ? head.id : undefined;
        if (tierHead) slotCandidates = [tierHead];
        const executor = slotCandidates.find(id => !executorExclusion(ctx, s, id) && !slotBlock(s, id, use, {guard: true}));
        if (!executor) {
          if (needs.length && toolDecision) rememberToolDecision(ctx, task.id, toolDecision);
          if (orchTurn) {
            const why = ranking.excluded.find(e => e.id === req)?.reason ?? executorExclusion(ctx, s, req!);
            holdForPlanner(ctx, task.id, s, req!, why !== undefined || !permitted.includes(req!) ? {reason: why} : undefined, use);
          } else refreshCapacityWait(ctx, task.id, s, tierHead ?? permitted.find(id => !executorExclusion(ctx, s, id)), use);
          return;
        }
        // A running reservation is claimed by the spawned process before its first attempt.
        const selected=updateTask(ctx, task.id, t => {
          routeAdmission.revalidate();
          if (toolDecision && t.toolRoute) {
            t.toolRoute = {
              ...t.toolRoute,
              qualified: [...toolDecision.qualified],
              missing: [],
              chosen: executor,
              why: toolDecision.why,
            };
          }
          t.state = "running"; t.executor = executor; delete t.queue; delete t.runnerPid;
        });
        routeAdmission.checkpoint(selected);
        return current;
        });
        if (!reserved) return;
        try {
          const pid = launchTaskRunner(ctx, task.id, spawn, launches.get(task.id));
          updateTask(ctx, task.id, t => {t.runnerPid = pid;});
          spawned.push(task.id);
        } catch (error) {
          updateTask(ctx, task.id, t => {t.state = "queued"; t.queue = reserved.queue; delete t.executor; delete t.runnerPid;});
          throw error;
        }
      }); } catch (error) {
        // A policy context change while reserving leaves the task queued for the next drain.
        if (error instanceof CoreError && error.code === "conflict") continue;
        throw error;
      }
      if (toolsStale) {
        if (++toolRereads <= 20) { index--; st = undefined; }
        continue;
      }
      if (policyChanged && ++policyChanges <= 20) { index--; st = undefined; }
    }
    // Positions are presentation metadata; preserve the age of each wait.
    listTasksWhere(ctx, { states: ["queued"] }).filter(t => t.queue)
      .sort((a, b) => a.createdAt - b.createdAt || a.id.localeCompare(b.id))
      .forEach((t, i) => updateTask(ctx, t.id, x => {if (x.queue) x.queue.position = i + 1;}));
    return spawned;
  }); } finally {
    // Each release is independent: one busy coordination must not leak the others.
    for (const lease of launches.values()) { try { finishUnlaunchedWorkSync(ctx, lease); } catch { /* deferred */ } }
    try { finishWorkSync(ctx, operation); } catch { /* deferred */ }
  }
}
