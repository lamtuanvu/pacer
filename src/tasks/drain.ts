import { fallbackTier } from "../dispatch/tier-fallback";
import { dispatchConfigSchema } from "../dispatch/types";
import { authorizeRoute } from "./policy-route";
import { policySummary } from "../plugins/policy";
import { CoreError } from "../core/errors";
import { getWork, pendingDependencies } from "../dispatch/work";
import { stoppingForUpdate } from "../update/desktop/pause";
import { beginWorkSync, finishWorkSync, finishUnlaunchedWorkSync } from "../update/desktop/admission";
import { executorExclusion } from "../executors/availability";
import { PROJECT_STRATEGIES_LOCK } from "../config/project-strategies";
import { requireProjectExecutor } from "../core/project-policy";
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
import { resolvePlacement, type TaskRecord } from "./types";
import { pinTurnPlanner, plannerWaitDetail, rankTurnPlanner } from "../workflow/turn-planner";
import { goalForToolDecision } from "../workflow/tool-route";
import { ADMISSION_RETRY, admitRoute, applyRouteDecision, type AdmissionStep } from "./route-admission";

export interface DrainDeps {
  now?: () => number;
  hooks?: DecisionHooks;
  loadStrategy(ctx: Ctx): Strategy;
  computeStatus(ctx: Ctx, s: Strategy, o?: {includePlannerSignIn?: boolean}): Promise<Status>;
  /** Test seam: runs at each admission step before that step's read or write. */
  onAdmissionStep?(step: AdmissionStep): void | Promise<void>;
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
  if (ctx.readOnly || stoppingForUpdate(ctx)) return []; // queued work waits for the desktop update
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
    for (let index = 0; index < waiting.length; index++) {
      if(budgeted&&policyBudget<=0)break;
      let task = waiting[index];
      const s = deps.loadStrategy(ctx);
      const work=getWork(ctx,task.id);
      if(work?.options.expiresAt!==undefined&&work.options.expiresAt<=Date.now()/1000){
        updateTask(ctx,task.id,t=>{t.state="failed";delete t.queue;t.result={status:"failed",executor:null,model:null,files:"",report:"Work dispatch deadline expired",backend:"direct"};});
        continue;
      }
      if(task.queue?.nextAt && task.queue.nextAt>Date.now()/1000)continue;
      if(work&&pendingDependencies(ctx,task.id).length)continue;
      const orchTurn = task.kind === "orchestrate";
      if (orchTurn) task = pinTurnPlanner(ctx, s, task);
      let repo: import("../api/read-model/types").RepoRef;
      try {
        repo = task.repo && !task.repo.identityUnverified ? task.repo : await resolvePolicyRepo(ctx, task.brief.repo);
        if (task.repo?.key !== repo.key) updateTask(ctx, task.id, t => { t.repo = repo; });
      } catch (error) {
        updateTask(ctx, task.id, t => {
          if (t.state !== "queued" || !t.queue) return;
          t.state = "failed"; delete t.queue;
          t.result = { status: "failed", executor: null, model: null, files: "", report: String(error), backend: "direct" };
        });
        continue;
      }
      const req = task.requestedExecutor;
      if (readPause(ctx)) continue;
      const admitted = await admitRoute({
        ctx, taskId: task.id, repoKey: repo.key, fromStates: ["queued"],
        needsOf: current => orchTurn ? [] : current.toolRoute?.needs ?? [],
        loadStrategy: current => deps.loadStrategy(current),
        computeStatus: (current, strategy) => deps.computeStatus({ ...current, now: Date.now() / 1000 }, strategy, { includePlannerSignIn: orchTurn }),
        onStep: deps.onAdmissionStep,
        async decide(gate) {
          const routed = gate.snap.task;
          const strategy = gate.snap.strategy;
          const basis = gate.snap.basis;
          const needs = gate.snap.needs;
          const blocked = readBlocked(ctx), broken = readBroken(ctx);
          const statuses = Object.fromEntries(gate.snap.status.providers.map(p => [p.id, {...p,
            ...(blocked[p.id] ? {blockedReason: blocked[p.id].reason} : {}),
            ...(broken[p.id] ? {brokenReason: broken[p.id].reason} : {}),
          }]));
          // Hooks see the brief revision this attempt read, not the task from before status.
          const kind = await Promise.resolve().then(() => hooks.taskKind(ctx, routed)).catch(() => routed.kind);
          const selection = basis.selection;
          if (!gate.matches()) return ADMISSION_RETRY;
          try { requireProjectExecutor(selection, req); }
          catch (error) {
            const wrote = gate.commit(t => {
              if (t.state !== "queued" || !t.queue) return;
              t.state = "failed"; delete t.queue;
              t.result = { status: "failed", executor: null, model: null, files: "", report: String(error), backend: "direct" };
            });
            if (wrote === "stale") return ADMISSION_RETRY;
            if (wrote === "stopped") return { stopped: true };
            return { spawn: false as const, queue: undefined };
          }
          if (req && !orchTurn && !resolveRunner(strategy, req)) {
            const wrote = gate.commit(t => {
              if (t.state !== "queued" || !t.queue) return;
              t.state = "failed"; delete t.queue;
              t.result = {status: "failed", executor: req, model: null, files: "", report: `${req} was removed while the task waited`, backend: "direct"};
            });
            if (wrote === "stale") return ADMISSION_RETRY;
            if (wrote === "stopped") return { stopped: true };
            return { spawn: false as const, queue: undefined };
          }
          const ranking = orchTurn ? rankTurnPlanner(req!, strategy, statuses) : rankExecutors(kind, strategy, statuses, selection && { executors: selection.executors, order: "configured" }, {includePlanner:getWork(ctx,task.id)?.options.allowDelegation,
            targetTier: fallbackTier(routed.difficulty, (strategy.dispatch ?? dispatchConfigSchema.parse({})).tierTargets)});
          let candidates = ranking.ranked.map(e => e.id);
          const toolDecision = basis.decision;
          let qualified: ReadonlySet<string> | undefined;
          if (needs.length) {
            if (!toolDecision || toolDecision.qualified.length === 0) {
              if (!gate.matches()) return ADMISSION_RETRY;
              const wrote = gate.commit(t => {
                if (t.state !== "queued" || !t.queue || !t.toolRoute) return;
                t.state = "failed";
                t.result = { status: "failed", executor: null, model: null, files: "", report: toolDecision?.why ?? "no executor available", backend: "direct" };
                applyRouteDecision(t, basis, null);
                delete t.queue; delete t.executor; delete t.runnerPid; delete t.attemptStartedAt;
              });
              if (wrote === "stale") return ADMISSION_RETRY;
              if (wrote === "stopped") return { stopped: true };
              return { spawn: false as const, queue: undefined };
            }
            qualified = new Set(toolDecision.qualified);
            candidates = candidates.filter(id => qualified!.has(id));
            ranking.ranked = ranking.ranked.filter(entry => qualified!.has(entry.id));
          }
          const pinRequest = !!req && (!qualified || qualified.has(req));
          if (pinRequest) candidates = candidates.filter(id => id === req);
          else {
            const filtered = await Promise.resolve().then(() => hooks.filterExecutors(ctx, routed, candidates, strategy)).catch(() => candidates);
            if (Array.isArray(filtered)) candidates = candidates.filter(id => filtered.includes(id));
          }
          if (!gate.matches()) return ADMISSION_RETRY;
          const eligible: string[] = [];
          for (const id of candidates) {
            if (resolveRunner(strategy, id)?.host) {
              const git = await gitInfo(ctx.run, routed.brief.repo).catch(() => null);
              const placement = routed.placement?.mode ?? resolvePlacement(routed, validateExecution(strategy.execution).worktree, false, !!git && !("error" in git) && git.dirty).mode;
              const reason = await remoteExclusion(ctx, strategy, id, {repo: routed.brief.repo, placement}, {skipSlots: true});
              if (reason) { ranking.excluded.push({id, reason}); continue; }
            }
            eligible.push(id);
          }
          if (!gate.matches()) return ADMISSION_RETRY;
          // Bind the receipt to the goal the attempt will see. The compare-and-swap
          // advances this attempt's revision, so the receipt is not cancelled by our own write.
          if (needs.length && toolDecision && toolDecision.qualified.length > 0 && eligible.length > 0) {
            const why = toolDecision.why;
            const wrote = gate.commit(t => {
              if (t.state !== "queued" || !t.queue) return;
              const next = goalForToolDecision(t.brief.goal, { missing: [], why });
              if (t.brief.goal !== next) t.brief = { ...t.brief, goal: next };
            });
            if (wrote === "stale") return ADMISSION_RETRY;
            if (wrote === "stopped") return { stopped: true };
          }
          let routeAdmission: Awaited<ReturnType<typeof authorizeRoute>>;
          const policyStarted=budgetNow();
          try {
            routeAdmission=await authorizeRoute({...ctx,now:Date.now()/1000},task.id,eligible,{
              strategy:current=>deps.loadStrategy(current),contextFingerprint:()=>JSON.stringify({repo:basis.repoKey,projectRevision:basis.projectRev}),
            });
          } catch (error) {
            if (!gate.matches()) return ADMISSION_RETRY;
            holdForPolicy(ctx, task.id, error);
            return { spawn: false as const, queue: undefined };
          } finally {
            if(budgeted)policyBudget-=Math.max(0,budgetNow()-policyStarted);
          }
          if (!gate.matches()) return ADMISSION_RETRY;
          for(const [id,plugin] of Object.entries(routeAdmission.excludedBy)) ranking.excluded.push({id,reason:`excluded by plugin ${plugin}`});
          const permitted=routeAdmission.candidates;
          let retry = false, halted: "stopped" | undefined;
          let queue: TaskRecord["queue"];
          try { await withLock(ctx, "slots", async () => {
            await withLock(ctx, PROJECT_STRATEGIES_LOCK, async () => {
            if (!gate.matches()) { retry = true; return; }
            try { routeAdmission.revalidate(); }
            catch (error) {
              if (error instanceof CoreError && error.code === "conflict" && !gate.matches()) { retry = true; return; }
              throw error;
            }
            requirePolicyIdentity(ctx, repo);
            const current = readTask(ctx, task.id);
            if (current?.state !== "queued" || !current.queue || readPause(ctx)) return;
            if (!gate.matches()) { retry = true; return; }
            queue = current.queue;
            if (selection && !permitted.length && routed.interactionMode !== "conversation" && !orchTurn) {
              const wrote = gate.commit(t => {
                routeAdmission.revalidate();
                applyRouteDecision(t, basis, null);
                t.state = "limit"; delete t.queue;
                const reasons = ranking.excluded.map(e => `${e.id}: ${e.reason}`).join(", ") || "no choices passed the routing filter";
                t.result = {status:"limit",executor:null,model:null,files:"",report:`no project executor available (${reasons})`,backend:"direct"};
              });
              if (wrote === "stale") retry = true;
              else if (wrote === "stopped") halted = "stopped";
              return;
            }
            const use = slotUse(listTasksWhere(ctx, { states: SLOT_STATES }),ctx);
            let slotCandidates: readonly string[];
            if (strategy.pacing.balance === "least-loaded") {
              const byId = new Map(ranking.ranked.map(e => [e.id, e] as const));
              const rankedPermitted: RankedExecutor[] = [];
              const rest: string[] = [];
              for (const id of permitted) {
                const e = byId.get(id);
                if (e) rankedPermitted.push(e); else rest.push(id);
              }
              slotCandidates = [...balanceByLoad(rankedPermitted, strategy, use, statuses).map(e => e.id), ...rest];
            } else slotCandidates = permitted;
            const head = ranking.ranked[0];
            const tierHead = !req && !getWork(ctx, task.id) && head?.tierFallback && slotCandidates.includes(head.id) && !executorExclusion(ctx, strategy, head.id) ? head.id : undefined;
            if (tierHead) slotCandidates = [tierHead];
            const executor = slotCandidates.find(id => !executorExclusion(ctx, strategy, id) && !slotBlock(strategy, id, use, {guard: true}));
            if (!executor) {
              if (!gate.matches()) { retry = true; return; }
              if (needs.length && toolDecision) {
                const wrote = gate.commit(t => {
                  if (t.state !== "queued" || !t.queue || !t.toolRoute) return;
                  applyRouteDecision(t, basis, null);
                });
                if (wrote === "stale") { retry = true; return; }
                if (wrote === "stopped") { halted = "stopped"; return; }
              }
              if (orchTurn) {
                const why = ranking.excluded.find(e => e.id === req)?.reason ?? executorExclusion(ctx, strategy, req!);
                holdForPlanner(ctx, task.id, strategy, req!, why !== undefined || !permitted.includes(req!) ? {reason: why} : undefined, use);
              } else refreshCapacityWait(ctx, task.id, strategy, tierHead ?? permitted.find(id => !executorExclusion(ctx, strategy, id)), use);
              return;
            }
            const wrote = gate.commit(t => {
              routeAdmission.revalidate();
              applyRouteDecision(t, basis, executor);
              t.state = "running"; t.executor = executor; delete t.queue; delete t.runnerPid;
            });
            if (wrote === "stale") { retry = true; return; }
            if (wrote === "stopped") { halted = "stopped"; return; }
            routeAdmission.checkpoint(wrote);
            });
          }); } catch (error) {
            if (error instanceof CoreError && error.code === "conflict" && !gate.matches()) return ADMISSION_RETRY;
            if (error instanceof CoreError && error.code === "conflict") return { spawn: false as const, queue: undefined };
            throw error;
          }
          if (halted === "stopped") return { stopped: true as const };
          if (retry) return ADMISSION_RETRY;
          const running = readTask(ctx, task.id);
          return { spawn: running?.state === "running" && !!running.executor, queue };
        },
        async confirm(_gate, value) {
          if (!value.spawn) return value;
          try {
            const pid = launchTaskRunner(ctx, task.id, spawn, launches.get(task.id));
            updateTask(ctx, task.id, t => { if (t.state === "running") t.runnerPid = pid; });
            spawned.push(task.id);
          } catch (error) {
            updateTask(ctx, task.id, t => {
              if (t.state === "stopped") return;
              t.state = "queued"; t.queue = value.queue; delete t.executor; delete t.runnerPid;
            });
            throw error;
          }
          return value;
        },
      });
      if (!admitted.ok) continue;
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
