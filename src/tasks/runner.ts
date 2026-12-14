import { authorizeRoute } from "./policy-route";
import { requireAgentWorkspaceBackend } from '../session/agents-state';
import { agentChecksPending } from "../session/agents-checks";
import { autoCleanTask } from "./cleanup";
import { autoSettleTask } from "./settle";
import { getWork, pendingChildren, issueWorkGrant, revokeWorkGrants } from "../dispatch/work";
import { issueEnforcementToken, revokeEnforcementTokens } from "../dispatch/enforcement-token";
import { certificateEvidence, enforcementExclusion, resolveEnforcementTarget, STRICT_INTERACTIVE_REASON } from "../dispatch/enforcement";
import { appendWorkEvent, dispatchDatabase, updateWorkDecision } from "../dispatch/store";
import { extractAttemptTokens } from "../tokens/extract";
import { attemptUsageText, recordAttemptUsage } from "../tokens/store";
import { resolveTaskDispatch, reserveDispatch, releaseDispatch, selectedDispatchModel, selectedDispatchTier } from "../dispatch/runtime";
import { goalForToolDecision } from "../workflow/tool-route";
import { ADMISSION_RETRY, admissionInputsMatch, admitRoute, applyRouteDecision, type AdmissionEpoch, type AdmissionStep, type RouteAdmissionBasis } from "./route-admission";
import {dispatchSettingsHash} from "../dispatch/learning";
import { dispatchConfigSchema, type Candidate, type DispatchPreview } from "../dispatch/types";
import { buildModelInventory } from "../dispatch/inventory";
import { selectModel } from "../dispatch/tier-select";
import { fallbackTier } from "../dispatch/tier-fallback";
import { storedObservations } from "../dispatch/refresh";
import { ensureRunnerIntegration } from "../core/integrations";
import { beginWorkSync, claimWorkSync, finishWorkSync } from "./admission";
import { installHandoverHandler, registerRunnerLease } from "./handover";
import { pausedForUpdate } from "./pause";
import { readRun } from "../supervisor/run";
import { appendActivity } from "../activity/log";
import { currentVersion } from "../update/version";
import { processIdentity } from "./process-identity";
import { restrictEligibility } from "../engine/eligibility";
import { accountEvidenceScope, recordExecutionEvidence } from "../core/evidence";
import { prepareLaunch, launchEvidenceCurrent } from "./eligibility";
import { CoreError } from "../core/errors";
import { executorExclusion, REQUESTED_EXECUTOR_BUDGET_REFUSAL } from "../executors/availability";

import { PROJECT_STRATEGIES_LOCK, projectRevision, readProjectStrategies } from "../config/project-strategies";
import { projectSnapshot, requireProjectExecutor } from "../core/project-policy";
import { resolvePolicyRepo, requirePolicyIdentity } from "../core/project-policy";
import { projectPolicy, type ProjectSelection } from "../engine/project-routing";
import { queueCapacity } from "./capacity";
import { persistTaskDiff } from "./diff";
import { slotLimit, SLOT_STATES, localMachineGuard, slotBlock, slotUse } from "../engine/slots";
import { readPause } from "../core/pause";
import { drainQueue } from "./drain";
import { onRunEnded } from "../messaging/turns";
import { heldOpenForHuman } from "../messaging/participants";
import { heldSettlement, userStopped } from "./held-report";
import { type SpawnRunner } from "./api";
import { createHash } from "node:crypto";
import { appendFileSync, existsSync, mkdirSync, readFileSync, realpathSync, rmSync } from "node:fs";
import { join } from "node:path";
import { gitInfo, realpathSafe } from "../core/git";
import { removeTaskWorktree, taskWorktreePath, worktreeUnchanged } from "../supervisor/worktree";
import { withLock } from "../core/lock";
import { pidAlive } from "../link/pid";
import { readBlocked } from "../executors/blocked";
import { activeHooks } from "../classify/active";
import type { DecisionHooks } from "../classify/hooks";
import { type ProviderCfg, type Strategy, loadStrategy } from "../config/strategy";
import { conversationFallback, type Excluded, rankExecutors, ruleFor } from "../engine/rank";
import { balanceByLoad } from "../engine/balance";
import { type Status, computeStatus } from "../engine/status";
import { terminalEnv } from "../exec/login-env";
import { isCursorCliRefusal } from "../exec/cursor-cli";
import { brokenReason, isProviderRetrying, markBroken, readBroken, repoFingerprint } from "../exec/broken";
import { directBackend, selectBackend } from "../exec/backend";
import { type AttemptOutcome, resumeAttempt } from "../exec/direct";
import { killTree } from "../exec/process";
import { resumeOwnedDirect, runOwnedDirectCurrent, runOwnedDirectNew,
  runOwnedDirectRemote } from "../plugins/executor-production";
import { exhaustUntil } from "../exec/limits";
import { verifyRepo } from "../exec/verify";
import type { Ctx } from "../types";
import { validateExecution } from "../config/execution";
import { remoteExclusion } from "../remote/eligibility";
import { resolveRunner } from "../config/runner-id";
import { markAuthFailed, attemptAuthError } from "../usage/auth";
import { markExhausted } from "../usage/reactive";
import { usageRefreshCapability } from "../usage";
import { listTasksWhere, readTask, updateTask, withTaskLock, withTaskLockAsync } from "./store";
import { resolvePlacement, reuseWorktreePlacement, TERMINAL_STATES, type AttemptUsage, type RoutingNote, type TaskRecord, type TaskResult, type Verification } from "./types";
import { liveTurnForTask } from "../workflow/wakeups";
import { issueRunGrant } from "../workflow/run-grant";
import { orchestratorRootRun, pinTurnPlanner, plannerWaitDetail, rankTurnPlanner, turnPlanner } from "../workflow/turn-planner";
import { isWorkflowExecutorTask } from "../workflow/step-task";
import { taskLaunchChoice } from "../exec/launch";

export const MAX_ATTEMPTS = 3;
/** Only a structured executor identity is evidence of the model actually used. */
export function observedAttemptModel(runner:string,stdout:string):string|null {
  if(!runner.startsWith("claude-code"))return null;
  for(const line of stdout.split("\n").slice(0,64)){
    try{const event=JSON.parse(line) as Record<string,unknown>;if(event.type==="system"&&event.subtype==="init"&&typeof event.model==="string"&&event.model.length<=256)return event.model;}catch{}
  }
  return null;
}
const safe = <T>(f: () => Promise<T>, fb: T) => Promise.resolve().then(f).catch(() => fb);

export interface RunnerDeps {
  loadStrategy: (ctx: Ctx) => Strategy;
  computeStatus: (ctx: Ctx, s: Strategy, opts?: Parameters<typeof computeStatus>[2]) => Promise<Status>;
  runAttempt?: (ctx: Ctx, cfg: ProviderCfg, task: TaskRecord, onSpawn?: (pid: number) => void) => Promise<AttemptOutcome>;
  verifyRepo: (repo: string, acceptance: string | undefined, env: Ctx["env"], timeoutMs?: number, pipefail?: boolean) => Promise<Verification>;
  hooks?: DecisionHooks;
  spawnRunner?: SpawnRunner;
  /** Test seam: runs at each admission step before that step's read or write. */
  onAdmissionStep?(step: AdmissionStep): void | Promise<void>;
}

const DEFAULTS: RunnerDeps = {
  loadStrategy,
  computeStatus,
  verifyRepo,
};

/**
 * An interactive lane (delegate --interactive) runs on any backend; Orca keeps its worker live for answers and
 * `task.send`. A chat from session.create stays on the direct backend, because session.io streams only that PTY.
 * Strict enforcement forces direct for both.
 */
export function needsDirectBackend(task: TaskRecord, strict: boolean): boolean {
  // A pending message turn resumes the native session headlessly in the task's own worktree.
  return strict || !!task.pendingTurn || (task.interactionMode === "conversation" && !task.interactive);
}

async function finish(ctx: Ctx, id: string, result: TaskResult): Promise<TaskRecord> {
  if (getWork(ctx,id) && result.status === "done" && pendingChildren(ctx,id).length) result = {...result,status:"needs_input",report:result.report+"\nRequired child work needs review before this task can complete."};
  // ctx.now is when this runner started; a question is settled now, so every message sent before it is told from a reply to it.
  const settling = () => result.status === "needs_input" ? { ...ctx, now: Math.max(ctx.now, Date.now() / 1000) } : ctx;
  const finished = await withTaskLockAsync(ctx, id, () => updateTask(settling(), id, (t) => {
    const stoppedByUser = userStopped(t);
    if (t.executorProvider && t.stopPending) {
      const receipt = t.executorExitReceipt, run = t.run, pending = t.stopPending;
      if (!run || !receipt || receipt.attempt !== pending.attempt ||
        receipt.providerId !== pending.providerId || receipt.dir !== run.dir ||
        receipt.startedAt !== run.startedAt) {
        delete t.runnerPid;
        return;
      }
      const deadline = pending.reason === "deadline";
      result = { ...result, status: deadline ? "failed" : "stopped",
        report: deadline ? "Executor deadline reached; wrapper exit verified" :
          result.report || "Executor exited after stop was requested" };
      delete t.stopPending;
    }
    if(t.placement?.mode && !t.run?.host) {
      const p=t.placement;
      const line=p.mode==="new"?`ran in new worktree ${t.worktree??result.worktree??"(unknown)"} (${p.why})`:`ran in current worktree (${p.why})`;
      result={...result,report:`${line}\n\n${result.report}`};
    }
    // A held interactive root keeps its terminal after `pacer report done|failed`. When the user
    // ends it, honour that report instead of downgrading it to a bare stop so the outcome stays
    // visible for review. Without a report the recorded stop stands.
    const preserved = heldSettlement(ctx, t, result, stoppedByUser);
    if (preserved) result = preserved;
    t.result = stoppedByUser && !preserved ? { ...result, status: "stopped" } : result;
    t.state = t.result.status;
    if (t.interactionMode === "conversation") t.conversation = {
      ...t.conversation, activity: "ended",
      endReason: preserved || stoppedByUser ? "user" : t.state === "done" ? "agent_exit" : "failure",
    };
    if (t.takeover) t.takeover.state = "ended";
    delete t.childPid;
    delete t.childIdentity;
    delete t.runnerPid;
    delete t.handover;
    delete t.pausedForUpdate;
  }));
  if (finished.state === "done") {
    const seen = new Set<string>([id]);
    let parent = finished.retryOf;
    while (parent && !seen.has(parent)) {
      seen.add(parent);
      const previous = readTask(ctx, parent);
      if (!previous) break;
      await withTaskLockAsync(ctx, parent, () => updateTask(ctx, parent!, t => { t.dismissed = true; }));
      parent = previous.retryOf;
    }
  }
  return finished;
}

const stopped = (ctx: Ctx, id: string) => readTask(ctx, id)?.state === "stopped";

/** The runner whose explicit `session: interactive` alone blocks strict work: the requested one, or every runner. */
function strictInteractiveRefusal(decision: DispatchPreview, requested: string | null): string | undefined {
  if (requested) return decision.excluded.find(e => e.id === requested && e.reason === STRICT_INTERACTIVE_REASON)?.id;
  const blocking = decision.excluded.filter(e => e.reason !== "planner");
  return blocking.length && !decision.request.candidates.length && blocking.every(e => e.reason === STRICT_INTERACTIVE_REASON) ? blocking[0].id : undefined;
}

/** Run a delegated task to completion: pick executors, fall back on limits, verify, record the result. */
export async function runTask(ctx: Ctx, id: string, deps: RunnerDeps = DEFAULTS): Promise<TaskRecord> {
  const {operation:_requestLifetime,...taskCtx}=ctx;ctx=taskCtx;
  const inherited = ctx.env.PACER_ADMISSION_TASK === id ? ctx.env.PACER_ADMISSION_LEASE : undefined;
  const lease = inherited ?? beginWorkSync(ctx, { kind: "task", id, label: `Task ${id}` });
  const newlyClaimedLease=claimWorkSync(ctx, lease);
  installHandoverHandler();
  registerRunnerLease(lease);
  const env = { ...ctx.env }; delete env.PACER_ADMISSION_LEASE; delete env.PACER_ADMISSION_TASK;
  ctx = { ...ctx, env };
  const startedAt = Date.now();
  const ownership={claimed:false};
  try {
    return await runTaskOnce(ctx, id, deps, ownership);
  } finally {
    if(!inherited||newlyClaimedLease||ownership.claimed) finishWorkSync(ctx, lease);
    const current=readTask(ctx,id);
    if (ownership.claimed && getWork(ctx,id) && (current?.runnerPid===process.pid || TERMINAL_STATES.includes(current?.state??"queued"))) {
      releaseDispatch(ctx,id); revokeWorkGrants(ctx,id); revokeEnforcementTokens(ctx,id);
    }
    try { await onRunEnded({...ctx, now: Date.now()/1000}, id, deps.spawnRunner); }
    catch (error) { console.warn(`pacer: message delivery after ${id} failed: ${error instanceof Error ? error.message : String(error)}`); }
    if (TERMINAL_STATES.includes(readTask(ctx, id)?.state ?? "queued")) {
      await autoCleanTask(ctx, id);
      await drainQueue({...ctx, now: ctx.now + (Date.now() - startedAt)/1000}, deps.spawnRunner, {
        loadStrategy: deps.loadStrategy, computeStatus: deps.computeStatus, hooks: deps.hooks,
      }).catch(() => {});
      // Build output and a clean worktree go now, before any review (src/tasks/settle.ts); after the drain so the
      // next queued task does not wait for a large target/ to be deleted.
      await autoSettleTask(ctx, id);
    }
  }
}

/** Queue an orchestrator turn until its planner is eligible; the drain relaunches it. The turn deadline bounds the wait. */
function holdForPlanner(ctx: Ctx, id: string, planner: string, reason: string | undefined, since: number | undefined): TaskRecord {
  const now = Date.now() / 1000;
  return updateTask(ctx, id, t => {
    if (TERMINAL_STATES.includes(t.state)) return;
    t.state = "queued";
    t.queue = {reason: "waiting_retry", detail: plannerWaitDetail(planner, reason), since: since ?? now, position: 1, nextAt: now + 30};
    delete t.runnerPid; delete t.executor; delete t.attemptStartedAt; delete t.run; delete t.pendingAttempt;
  });
}

/** A human-managed root with no strict-ready route can run unmanaged before any child exists. */
async function unmanageUnreachableRoot(ctx: Ctx, strategy: Strategy, task: TaskRecord, routable: string[]): Promise<boolean> {
  const work = getWork(ctx, task.id);
  if (!work || work.parentId || work.options.delegationEnforcement !== "strict" || task.origin !== "human" || task.interactionMode === "conversation" || !routable.length) return false;
  const db = dispatchDatabase(ctx);
  const hasChildren = () => !!db.query<{n:number},[string]>("SELECT 1 AS n FROM work_nodes WHERE parent_id=? LIMIT 1").get(task.id);
  if (hasChildren()) return false;
  const repo = task.repo?.path ?? task.brief.repo, reasons: string[] = [];
  for (const runner of new Set(routable)) {
    const reason = await enforcementExclusion({...ctx, now: Date.now()/1000}, strategy, runner, repo, false, {headless: isWorkflowExecutorTask(ctx, task.id)});
    if (!reason) return false;
    reasons.push(`${runner}: ${reason}`);
  }
  const removed = db.transaction(() => {
    if (hasChildren()) return false;
    for (const table of ["work_reservations", "work_decisions", "work_waits", "work_grants", "enforcement_tokens", "work_nodes"]) db.query(`DELETE FROM ${table} WHERE task_id=?`).run(task.id);
    db.query("DELETE FROM work_events WHERE root_id=?").run(task.id);
    return true;
  }).immediate();
  if (removed) updateTask(ctx, task.id, t => { t.managedSkip = {reason:"refused",detail:reasons.join("; "),at:Date.now()/1000}; });
  return removed;
}

async function runTaskOnce(ctx: Ctx, id: string, deps: RunnerDeps, ownership:{claimed:boolean}): Promise<TaskRecord> {
  let started = false;
  const initial=readTask(ctx,id);
  if(!initial)throw Error(`unknown task ${id}`);
  const key=(t:TaskRecord)=>{
    let repo=t.brief.repo;try{repo=realpathSync(repo);}catch{}
    return JSON.stringify([repo,t.brief.goal.trim(),t.brief.acceptance?.trim()??""]);
  };
  let duplicate:string|undefined;
  // A workflow's executor task launches headless, whatever the strategy or runner default says.
  const headless=isWorkflowExecutorTask(ctx,id);
  let task=await withLock(ctx,`brief-${createHash("sha256").update(key(initial)).digest("hex")}`,async()=>{
    return withLock(ctx, "slots", async () => withTaskLock(ctx,id,()=>{
      const current=readTask(ctx,id);
      if(!current) throw new Error(`unknown task ${id}`);
      const resumable = (current.state === "running" || (current.state === "stopped" && current.handover?.state === "handed-over")) && !!current.run && current.run.attempt > current.attempts.length && !(!!current.runnerPid && pidAlive(current.runnerPid));
      const prepared = current.state === "running" && current.executorProvider === "pacer-exec-direct" &&
        !current.run && !current.stopPending &&
        (!!current.worktreeIntent || !!current.runClaim || !!current.baseFetchIntent?.sha ||
          !!current.remotePrepareIntent);
      const dispatched = current.state === "running" && !current.run &&
        (!current.runnerPid || current.runnerPid === process.pid || !pidAlive(current.runnerPid)) &&
        (!current.attemptStartedAt || prepared);
      if(current.state!=="queued" && !resumable && !dispatched) return current;
      if(current.state === "queued" && current.runnerPid && pidAlive(current.runnerPid) && !current.queue) return current;
      if(!current.force && current.state==="queued") duplicate=listTasksWhere(ctx,{states:["queued","running"]}).find(other=>other.id!==id&&(other.state==="running"||(other.state==="queued"&&!other.queue))&&!!other.runnerPid&&pidAlive(other.runnerPid)&&key(other)===key(current))?.id;
      if(duplicate) return current;
      started=true;
      return updateTask(ctx,id,t=>{
        t.runnerPid=process.pid;t.runnerPacer=currentVersion();delete t.queue;
        // A new attempt of a step task stored without the headless mark (an older version's, or a retry of one) gains it.
        if(!resumable && headless) t.interactive=false;
        if(dispatched) t.attemptStartedAt=Date.now()/1000;
      });
    }));
  });
  ownership.claimed=started;
  const handedOver = started && task.handover?.state === "handed-over" && !!task.run && task.run.attempt > task.attempts.length ? task.handover : undefined;
  if (handedOver) appendActivity({ ...ctx, now: Date.now() / 1000 }, { kind: "update", level: "info", text: `Reattached on v${currentVersion()}`, taskId: id });
  if(duplicate)return finish(ctx,id,{status:"failed",executor:null,model:null,files:"",report:`same brief is already active in ${duplicate}; use --force only when concurrent work is intended`,backend:"direct"});
  if (!started) {
    return TERMINAL_STATES.includes(task.state)
      ? finish(ctx, id, { status: "stopped", executor: null, model: null, files: "", report: "stopped before an executor ran", backend: "direct" })
      : task;
  }
  let attemptedExecutor: string | null = null;
  let attemptedModel: string | null = null;
  let attemptedBackend = "direct";
  try {
    let s = deps.loadStrategy(ctx);
    const hooks = deps.hooks ?? activeHooks;
    let kind = await safe(() => hooks.taskKind(ctx, task), task.kind);
    const tried = new Set<string>();
    const triedCandidates = new Set<string>();
    const policyExcluded = new Map<string,string>();
    let toolExcluded = new Set<string>();
    let toolRouteWhy: string | undefined;
    let excluded: Excluded[] = [];
    const remoteSkipped = new Map<string, string>();
    let lastLimitReport: string | undefined;
    let requestedUnavailable: string | undefined;
    let policyChanges = 0;
    let lastBroken: { brokenExecutor: string; brokenReason: string } | undefined;
    let lastUnresponsive: { executor: string; pings: number } | undefined;

    const managedWork = getWork(ctx, id);
    const attemptBudget = managedWork
      ? Math.max(0, (managedWork.options.maxAttempts ?? MAX_ATTEMPTS) - task.attempts.length)
      : MAX_ATTEMPTS;
    if (managedWork && attemptBudget === 0) {
      return finish(ctx, id, { status: "limit", executor: task.attempts.at(-1)?.executor ?? null, model: task.attempts.at(-1)?.model ?? null, files: "", report: "Managed work attempt limit reached", backend: attemptedBackend });
    }
    for (let i = 0; i < attemptBudget; i++) {
      const resuming = i === 0 && task.run && task.run.attempt > task.attempts.length ? task.run : null;
      // A paused owned attempt continues its agent session through the direct launcher, as a takeover does:
      // the provider's run claim covers only the run it started.
      if (resuming && task.executorProvider === "pacer-exec-direct" && pausedForUpdate(task) && !resuming.host &&
        !task.stopPending && !readRun(resuming.dir).alive) task = updateTask(ctx, id, current => {
        delete current.executorProvider; delete current.startIntent; delete current.runClaim;
        delete current.executorExitReceipt; delete current.executorReportReceipt;
      });
      if (resuming && task.executorProvider && task.stopPending)
        return updateTask(ctx, id, current => { if (current.runnerPid === process.pid) delete current.runnerPid; });
      if (resuming && task.executorProvider && task.executorProvider !== "pacer-exec-direct")
        return updateTask(ctx, id, current => { if (current.runnerPid === process.pid) delete current.runnerPid; });
      // The first attempt is a start, even when the drain reserved it; retries keep running.
      const freshStart = i === 0 && !resuming;
      let selection: ProjectSelection | undefined;
      let policySnapshot: ReturnType<typeof projectSnapshot> | undefined;
      let pick: string | undefined;
      let routing: RoutingNote | undefined;
      let pickReason: string | undefined;
      let policyFirst: string | undefined;
      let pickNote: string | undefined;
      let startStatus: Status | undefined;
      let applicableIds: string[] = [];
      let decision: DispatchPreview | undefined;
      let dispatchCandidates: Candidate[] = [];
      let routeAdmission: Awaited<ReturnType<typeof authorizeRoute>> | undefined;
      let basis: RouteAdmissionBasis | undefined;
      let directEpoch: AdmissionEpoch | undefined;
      const admissionLive = () => {
        if (!directEpoch) return true;
        const needs = task.kind === "orchestrate" ? [] : readTask(ctx, id)?.toolRoute?.needs ?? [];
        return admissionInputsMatch(ctx, directEpoch, deps.loadStrategy(ctx), needs);
      };
      let routableCandidates: string[] = [];
      const work = getWork(ctx,id);
      let byId: Record<string, Status["providers"][number]> = {};
      if (resuming) {
        pick = resuming.executor;
      } else {
        const repo = task.repo && !task.repo.identityUnverified ? task.repo : await resolvePolicyRepo(ctx, task.brief.repo);
        if (task.repo?.key !== repo.key) task = updateTask(ctx, id, t => { t.repo = repo; });
        const orchTurn = task.kind === "orchestrate";
        if (orchTurn) task = pinTurnPlanner(ctx, deps.loadStrategy(ctx), task);
        const now = Date.now() / 1000;
        // The installed check uses the PATH the attempt will: strict work runs with the service's environment;
        // other work reads the login environment first.
        const servicePath = work?.options.delegationEnforcement === "strict";
        if (!servicePath) await terminalEnv(ctx.env, {cwd: ctx.home}).catch(() => undefined);
        const outcome = await admitRoute({
          ctx, taskId: id, repoKey: repo.key, fromStates: ["queued", "running"],
          needsOf: current => current.kind === "orchestrate" ? [] : current.toolRoute?.needs ?? [],
          loadStrategy: current => deps.loadStrategy(current),
          computeStatus: (current, strategy) => deps.computeStatus({ ...current, now }, strategy, {
            includePlannerSignIn: task.interactionMode === "conversation" || orchTurn,
            servicePath,
          }),
          onStep: deps.onAdmissionStep,
          decide: async (gate) => {
        s = gate.snap.strategy;
        const st = startStatus = gate.snap.status;
        task = gate.snap.task;
        kind = await safe(() => hooks.taskKind(ctx, task), task.kind);
        const admission = basis = gate.snap.basis;
        directEpoch = gate.snap.epoch;
        policySnapshot = { repoKey: admission.repoKey, rev: admission.projectRev, selection: admission.selection };
        selection = admission.selection;
        toolExcluded = new Set(admission.toolExcluded);
        toolRouteWhy = admission.decision?.why;
        const blocked = readBlocked({ ...ctx, now });
        const broken = readBroken({ ...ctx, now });
        byId = Object.fromEntries(st.providers.map((p) => [p.id, { ...p, ...(blocked[p.id] ? {blockedReason:blocked[p.id].reason,blockedUntil:blocked[p.id].until} : {}), ...(broken[p.id] ? { brokenReason: broken[p.id].reason } : {}) }]));
        for (const p of Object.values(byId)) {
          const reason = executorExclusion({ ...ctx, now }, s, p.id);
          if (reason === "Blocked by you") p.blockedReason = reason;
          if (reason === "exhausted") { p.verdict = "EXHAUSTED"; p.eligibility = restrictEligibility(p.eligibility, "budget_exhausted"); }
        }
        if (admission.decision && admission.decision.qualified.length === 0) {
          if (!gate.matches()) return ADMISSION_RETRY;
          const wrote = gate.commit(t => {
            t.state = "failed";
            t.result = { status: "failed", executor: null, model: null, files: "", report: admission.decision!.why, backend: "direct" };
            applyRouteDecision(t, admission, null);
            delete t.queue; delete t.runnerPid; delete t.executor; delete t.attemptStartedAt;
          });
          if (wrote === "stale") return ADMISSION_RETRY;
          if (wrote === "stopped") return { stopped: true };
          task = wrote;
          return { leave: true };
        }
        if (!tried.has(task.requestedExecutor ?? "")) requireProjectExecutor(selection, task.requestedExecutor);
        // A conversation's requested executor is a preference the ranked list still validates and can
        // fall back from (the `req`/`full` handling below), exactly like a delegated task's requestedExecutor;
        // it is never a narrower candidate set, so an explicit request is excluded (and explained) by the
        // same decision as any other candidate rather than by a conversation-only restriction. Passing
        // `undefined` (not an explicit selection) here, same as a delegated task with no project policy,
        // keeps rankExecutors' own pacing-policy ordering in effect; conversationFallback below only
        // appends the requested executor afterward, when a routing rule left it out of the pool entirely.
        // Orchestrator turns rank only the run's planner (P3, API-5b).
        const ranking = orchTurn ? rankTurnPlanner(task.requestedExecutor!, s, byId) : rankExecutors(kind, s, byId, selection && {executors: selection.executors, order: "configured"},
          {includePlanner: !!work?.options.allowDelegation || task.interactionMode === "conversation",
            targetTier: fallbackTier(task.difficulty, (s.dispatch ?? dispatchConfigSchema.parse({})).tierTargets)});
        if (task.interactionMode === "conversation" && !selection) conversationFallback(ranking, kind, s, byId, task.requestedExecutor);
        routableCandidates = ranking.ranked.map(e => e.id);
        if (work) {
          decision = await resolveTaskDispatch({...ctx,now},task,s,st,triedCandidates,new Set([...policyExcluded.keys(), ...toolExcluded]));
          if (decision.proposal?.state === "ranked") {
            const ids = decision.proposal.choices.map(c=>c.id);
            dispatchCandidates = ids.flatMap(candidateId=>{const c=decision!.request.candidates.find(c=>c.id===candidateId);return c?[c]:[];});
            const seen = new Set<string>();
            ranking.ranked = dispatchCandidates.flatMap((c,index)=>{if(seen.has(c.runner))return [];seen.add(c.runner);return [{id:c.runner,account:c.account,score:dispatchCandidates.length-index,verdict:byId[c.runner]?.verdict??"UNKNOWN",reason:`dispatch ${decision!.engine.id}: ${decision!.proposal!.state === "ranked" ? decision!.proposal!.step : "selected"}`}];});
          } else ranking.ranked=[];
        }
        // Resolve placement only for a remote candidate; local routing remains
        // unchanged and the backend still owns worktree creation and safety.
        if (ranking.ranked.some(e => resolveRunner(s, e.id)?.host)) {
          const git = await gitInfo(ctx.run, task.brief.repo).catch(() => ({ error: "git unavailable" }));
          const top = realpathSafe("error" in git ? task.brief.repo : git.top);
          const busy = listTasksWhere(ctx, { states: ["running"] }).some(t => {
            const path = realpathSafe(t.worktree ?? t.result?.worktree ?? t.brief.repo);
            return t.id !== task.id && t.state === "running" && !!t.runnerPid && pidAlive(t.runnerPid)
              && t.placement?.mode === "current" && (path === top || path.startsWith(top + "/"));
          });
          const placement = task.placement?.mode ?? resolvePlacement(task, validateExecution(s.execution).worktree, busy, !("error" in git) && git.dirty).mode;
          const eligible = [];
          for (const candidate of ranking.ranked) {
            const reason = await remoteExclusion({ ...ctx, now }, s, candidate.id, { repo: task.brief.repo, placement }, {skipSlots: true});
            if (reason) {
              ranking.excluded.push({ id: candidate.id, ...(candidate.account ? { account: candidate.account } : {}), reason });
              remoteSkipped.set(candidate.id, reason);
            } else eligible.push(candidate);
          }
          ranking.ranked = eligible;
        }
        excluded = ranking.excluded;
        ranking.ranked=ranking.ranked.filter(candidate=>!policyExcluded.has(candidate.id));
        for(const [id,plugin] of policyExcluded) excluded.push({id,reason:`excluded by plugin ${plugin}`});
        if (toolExcluded.size) {
          const kept = [];
          for (const candidate of ranking.ranked) {
            if (!toolExcluded.has(candidate.id)) { kept.push(candidate); continue; }
            const gap = gate.snap.needs.filter(need => !(s.runners[candidate.id]?.tools ?? []).includes(need));
            excluded.push({ id: candidate.id, ...(candidate.account ? { account: candidate.account } : {}), reason: `does not advertise ${gap.join(", ")}` });
          }
          ranking.ranked = kept;
          dispatchCandidates = dispatchCandidates.filter(candidate => !toolExcluded.has(candidate.runner));
        }
        const rankedIds = ranking.ranked.map(e => e.id);
        const req = task.requestedExecutor;
        const requested = req && !tried.has(req) && rankedIds.includes(req);
        const f = requested ? rankedIds : await safe(() => hooks.filterExecutors(ctx, task, rankedIds, s), rankedIds);
        const routable = Array.isArray(f) ? rankedIds.filter(x => f.includes(x)) : rankedIds;
        // Managed work may retry a tried runner that still has an untried dispatch candidate
        // (another model or account), as on main; plain tasks never retry a tried executor.
        const untried=(runner:string)=>work?dispatchCandidates.some(c=>c.runner===runner&&!triedCandidates.has(c.id)):!tried.has(runner);
        const admitting = routable.filter(untried);
        if (!gate.matches()) return ADMISSION_RETRY;
        // The host note is not the requested work. Bind the receipt to the goal the attempt will
        // see. This write advances the attempt's revision, so the receipt is not cancelled by it.
        if (toolRouteWhy && admitting.length > 0) {
          const why = toolRouteWhy;
          const wrote = gate.commit(t => {
            if (t.state !== "queued" && t.state !== "running") return;
            const next = goalForToolDecision(t.brief.goal, { missing: [], why });
            if (t.brief.goal !== next) t.brief = { ...t.brief, goal: next };
          });
          if (wrote === "stale") return ADMISSION_RETRY;
          if (wrote === "stopped") return { stopped: true };
          task = wrote;
        }
        routeAdmission=await authorizeRoute({...ctx,now:Date.now()/1000},id,admitting,{
          strategy:current=>deps.loadStrategy(current),contextFingerprint:()=>JSON.stringify({tried:[...tried],triedCandidates:[...triedCandidates]}),
        });
        const authorized=routeAdmission.candidates;
        // Tried executors are never picked again, but stay visible so a conversation whose requested
        // executor hit its limit falls back to the next ranked one instead of queueing (#484).
        const allowed=[...authorized,...routable.filter(id=>tried.has(id)&&!authorized.includes(id))];
        for(const [candidate,plugin] of Object.entries(routeAdmission.excludedBy)) {
          policyExcluded.set(candidate,plugin);excluded.push({id:candidate,reason:`excluded by plugin ${plugin}`});
        }
        dispatchCandidates=dispatchCandidates.filter(candidate=>authorized.includes(candidate.runner)&&!policyExcluded.has(candidate.runner));
        if(req&&!tried.has(req)&&!authorized.includes(req)&&policyExcluded.has(req)) requestedUnavailable=`excluded by plugin ${policyExcluded.get(req)}`;
        // A model engine may offer only its next choice. Re-run normal routing
        // with the cumulative runner exclusions before reserving anything.
        // Every repeat removes at least one current candidate; no policy-count cap.
        if(work&&Object.keys(routeAdmission.excludedBy).length) return { retryAttempt: true };
        let policyChanged = false, unmanaged = false;
        await withLock(ctx, "slots", () => withLock(ctx, PROJECT_STRATEGIES_LOCK, async () => {
          if (!gate.matches()) { policyChanged = true; return; }
          try { routeAdmission!.revalidate(); }
          catch (error) {
            if (error instanceof CoreError && error.code === "conflict" && !gate.matches()) { policyChanged = true; return; }
            throw error;
          }
          requirePolicyIdentity(ctx, repo);
          if (stopped(ctx, id)) return;
          const use = slotUse(listTasksWhere(ctx, { states: SLOT_STATES }).filter(t => t.id !== id),ctx);
          const full = new Set<string>();
          const tierHead = ranking.ranked[0]?.tierFallback ? ranking.ranked[0].id : undefined;
          ranking.ranked = ranking.ranked.filter(candidate => {
            if (!allowed.includes(candidate.id)) return false;
            const declared = s.runners[candidate.id]?.models;
            if (!work && task.model !== undefined && declared?.length && !declared.some(model => model.id === task.model)) {
              excluded.push({id: candidate.id, reason: `pinned model ${task.model} is not declared by ${candidate.id}`});
              return false;
            }
            const guard = executorExclusion({ ...ctx, now: Date.now() / 1000 }, s, candidate.id);
            if (guard) { excluded.push({ id: candidate.id, reason: guard }); return false; }
            // The machine guard holds only a start, never a retry of a running task.
            const reason = slotBlock(s, candidate.id, use, {guard: freshStart});
            if (!reason) return true;
            full.add(candidate.id);
            excluded.push({id: candidate.id, reason});
            remoteSkipped.set(candidate.id, reason);
            return false;
          });
          // A complex task picked by the planner tier fallback waits for a planner slot instead of
          // running on an executor below its tier.
          if (tierHead && full.has(tierHead) && !tried.has(tierHead) && !req) ranking.ranked = [];
          // Dispatch engines own their own ranking; everything else may be rebalanced
          // within its budget band by how many tasks each executor already runs.
          const dispatchRanked = work && decision?.proposal?.state === "ranked";
          if (!dispatchRanked) {
            // The policy's first candidate is the first untried one before balancing, so a
            // retry after a failure is not described as "least loaded (… X ahead in order)"
            // when load did not actually change the pick among the untried candidates.
            policyFirst = ranking.ranked.find(e => untried(e.id))?.id;
            ranking.ranked = balanceByLoad(ranking.ranked, s, use, byId);
          }
          const ids = ranking.ranked.map(e => e.id);
          applicableIds = ids;
          const paused = readPause(ctx);
          if (task.interactionMode === "conversation" && req && !tried.has(req) && !ids.includes(req) && !full.has(req)) {
            task = updateTask(ctx, id, t => {
              routeAdmission!.revalidate();
              applyRouteDecision(t, admission, null);
              t.state = "queued";
              t.queue = {reason: "waiting_retry", detail: excluded.find(e => e.id === req)?.reason ?? "Selected executor is unavailable", since: initial.queue?.since ?? now, position: 1};
              delete t.runnerPid; delete t.executor; delete t.attemptStartedAt;
            });
            return;
          }
          const refusal = req && !tried.has(req) && excluded.find(e => e.id === req && REQUESTED_EXECUTOR_BUDGET_REFUSAL.test(e.reason));
          if (refusal) throw new Error(`requested executor "${req}" is unavailable (${refusal.reason})`);
          // An explicit interactive runner can never be certified, so refuse at once rather than wait or swap it.
          const refused = work && decision ? strictInteractiveRefusal(decision, req) : undefined;
          if (refused) {
            task = updateTask(ctx, id, t => {
              t.state = "failed"; t.result = {status: "failed", executor: null, model: null, files: "", report: `${refused}: ${STRICT_INTERACTIVE_REASON}`, backend: "direct"};
              applyRouteDecision(t, admission, null);
              delete t.queue; delete t.runnerPid; delete t.executor; delete t.attemptStartedAt;
            });
            return;
          }
          // A drain reservation (executor set before the first attempt) is still admissible:
          // balance keeps it instead of rebalancing away from the executor it reserved. Managed
          // work dispatched by an engine is not kept: the engine's choice (with its own
          // dispatchCandidates/triedCandidates logic) decides there, exactly as with balance off.
          const reservedFirst = s.pacing.balance === "least-loaded" && i === 0 && !task.attempts.length && !task.run && !tried.size
            && !dispatchRanked
            && task.executor && ids.includes(task.executor) ? task.executor : undefined;
          pick = requested && ids.includes(req!) ? req! : reservedFirst ?? ids.find(e => work ? dispatchCandidates.some(c=>c.runner===e&&!triedCandidates.has(c.id)) : !tried.has(e));
          pickReason = ranking.ranked.find(e => e.id === pick)?.reason;
          const balanced = s.pacing.balance === "least-loaded" && !dispatchRanked && policyFirst && pick && pick !== policyFirst
            && !requested && !reservedFirst;
          if (balanced && policyFirst && pick) {
            const ahead = ranking.ranked.find(e => e.id === policyFirst);
            if (ahead) pickNote = pickReason = `least loaded (${pick} ${use.byExecutor[pick] ?? 0}/${slotLimit(s, pick).executor}; ${policyFirst} ${use.byExecutor[policyFirst] ?? 0}/${slotLimit(s, policyFirst).executor} ahead in order)`;
          }
          if (work && pick && decision) {
            const c = dispatchCandidates.find(c=>c.runner===pick);
            if (!c || !reserveDispatch({...ctx,now},id,c,decision)) pick=undefined;
          }
          const machineHeld = freshStart && [...full].some(e => !tried.has(e) && !!localMachineGuard(s, e));
          if (work && !pick && !paused && !machineHeld) {
            const expired=work.options.expiresAt!==undefined&&work.options.expiresAt<=now;
            if(!expired && await unmanageUnreachableRoot(ctx,s,task,routableCandidates)){unmanaged=true;return;}
            const exclusion=decision?.excluded.find(e=>e.id===task.requestedExecutor)
              ??decision?.excluded.find(e=>e.reason.includes("Native subagent control")&&e.reason!==STRICT_INTERACTIVE_REASON)
              ??decision?.excluded.find(e=>e.reason.includes("Native subagent control"))
              ??decision?.excluded[0];
            task=updateTask(ctx,id,t=>{
              routeAdmission!.revalidate();
              applyRouteDecision(t, admission, null);
              if(expired||decision?.recommendedAction==="fail"){t.state="failed";t.result={status:"failed",executor:null,model:null,files:"",report:expired?"Work expired in queue":"No dispatch candidate satisfies policy",backend:"direct"};delete t.queue;}
              else {t.state="queued";t.queue={reason:"waiting_retry",detail:exclusion?`${exclusion.id}: ${exclusion.reason}`:"Waiting for dispatch capacity or dependencies",since:initial.queue?.since??now,position:1,nextAt:now+30};}
              delete t.runnerPid;delete t.executor;delete t.attemptStartedAt;
            });return;
          }
          if (orchTurn && !pick && !paused && req && !tried.has(req) && !full.has(req)) {
            task = holdForPlanner(ctx, id, req, excluded.find(e => e.id === req)?.reason, initial.queue?.since ?? now);
            return;
          }
          if (paused || (req && !tried.has(req) && full.has(req)) || (!pick && [...full].some(e => !tried.has(e)))) {
            task = updateTask(ctx, id, t => {
              routeAdmission!.revalidate();
              applyRouteDecision(t, admission, null);
              const waiting = listTasksWhere(ctx, { states: ["queued"] }).filter(x => x.id !== id && x.queue && x.createdAt <= t.createdAt);
              t.state = "queued";
              const blockedExecutor = req && full.has(req) ? req : [...full].find(e => !tried.has(e));
              const capacity = !paused && blockedExecutor ? queueCapacity(s, blockedExecutor, use) : undefined;
              t.queue = {...capacity, reason: paused ? "paused" : capacity?.reason ?? "no_slot", since: initial.queue?.since ?? now, position: waiting.length + 1};
              delete t.runnerPid;
              delete t.executor;
              delete t.run;
              delete t.attemptStartedAt;
            });
            pick = undefined;
            return;
          }
          if (req && !requested && !requestedUnavailable) requestedUnavailable = excluded.find(e => e.id === req)?.reason ?? "not in the routing list";
          const fallback = req && pick && pick !== req && requestedUnavailable ? { requested: req, reason: requestedUnavailable, executor: pick } : undefined;
          if (pick) {
            const wrote = gate.commit(t => {
              routeAdmission!.revalidate();
              t.state = "running"; t.executor = pick; t.attemptStartedAt = now; delete t.queue; delete t.run;
              if (fallback) t.executorFallback = fallback;
              applyRouteDecision(t, admission, pick!);
            });
            if (wrote === "stale") { policyChanged = true; return; }
            if (wrote === "stopped") return;
            task = wrote;
            routeAdmission!.checkpoint(task);
          }
        }));
        if (policyChanged) return ADMISSION_RETRY;
        if (unmanaged) return { retryAttempt: true };
        const settled = readTask(ctx, id);
        if (settled?.state === "stopped") return { stopped: true };
        if (settled?.queue || settled?.state === "failed" || settled?.state === "limit") {
          task = settled;
          return { leave: true };
        }
        return { leave: false };
          },
        });
        if (!outcome.ok) {
          if (outcome.reason === "stopped") {
            return finish(ctx, id, { status: "stopped", executor: null, model: null, files: "", report: "stopped before an executor ran", backend: "direct" });
          }
          task = updateTask(ctx, id, t => {
            if (t.state === "stopped" || userStopped(t)) return;
            if (t.state !== "queued" && t.state !== "running") return;
            t.state = "queued";
            t.queue = { reason: "waiting_retry", detail: "Admission inputs kept changing", since: initial.queue?.since ?? Date.now() / 1000, position: 1 };
            delete t.runnerPid; delete t.executor; delete t.attemptStartedAt; delete t.pendingAttempt;
          });
          return task;
        }
        directEpoch = outcome.epoch;
        if (outcome.value.retryAttempt) { i--; continue; }
        if (outcome.value.leave) return readTask(ctx, id)!;
      }
      if (!pick) {
        if (!admissionLive()) {
          if (++policyChanges > 20) throw new CoreError("conflict", "Executor policy keeps changing; retry once editing is complete");
          i--; continue;
        }
        if (basis?.decision) task = updateTask(ctx, id, t => {
          if (t.state === "stopped" || userStopped(t)) return;
          applyRouteDecision(t, basis!, null);
        });
        break;
      }
      if (!resuming) {
        const skipped = new Map(excluded.map(e => [e.id, e.reason]));
        for (const [executor, reason] of remoteSkipped) if (!skipped.has(executor)) skipped.set(executor, reason);
        if (task.requestedExecutor && requestedUnavailable && !skipped.has(task.requestedExecutor)) skipped.set(task.requestedExecutor, requestedUnavailable);
        const paceWhy = [pickReason ?? "available", ...new Set([...remoteSkipped.keys(), ...tried])].map((value, index) => index ? `${value} busy` : value).join("; ");
        routing = {
          ...(selection ? { policy: projectPolicy(selection) } : {}),
          kind, kindSource: initial.kind === null ? "classifier" : "brief",
          rule: selection ? "project order" : ruleFor(kind, s).kinds?.join(", ") ?? "everything else", chosen: pick,
          why: toolRouteWhy ? `${toolRouteWhy}; ${paceWhy}` : paceWhy,
          skipped: [...skipped].map(([executor, reason]) => ({ executor, reason })),
        };
      }
      if (!resuming) {
        const guard = executorExclusion({ ...ctx, now: Date.now() / 1000 }, s, pick);
        if (guard) {
          excluded.push({ id: pick, reason: guard });
          // A budget refusal below is the planner hold; any other guard keeps the turn waiting.
          if (task.kind === "orchestrate" && !REQUESTED_EXECUTOR_BUDGET_REFUSAL.test(guard)) return holdForPlanner(ctx, id, pick, guard, initial.queue?.since);
          if (pick === task.requestedExecutor) throw new Error(`requested executor "${pick}" is unavailable (${guard})`);
          tried.add(pick); continue;
        }
      }

      let selectedModel = resuming && task.pendingAttempt?.model !== undefined
        ? task.pendingAttempt.model : work ? selectedDispatchModel(ctx,id) : undefined;
      let tier = resuming ? task.pendingAttempt?.tier : undefined;
      const runner = s.runners[pick];
      if (!work && !resuming && (runner?.models?.length || task.model !== undefined)) {
        const effectiveDifficulty = task.difficulty ?? "standard";
        const config = s.dispatch ?? dispatchConfigSchema.parse({});
        const now = ctx.now;
        const records = buildModelInventory(s, storedObservations({ ...ctx, now }), now).filter(record => record.runner === pick);
        if (task.model !== undefined && !runner?.models?.length) {
          // Legacy executors accept arbitrary model IDs without a declared inventory.
          records.splice(0, records.length, {
            runner: pick, account: runner?.account ?? pick, executor: pick,
            binding: {kind: "exact", id: task.model}, actualModel: null,
            tier: "unknown", strengths: [], provenance: "declared",
          });
        }
        const choice = selectModel(records, {
          difficulty: effectiveDifficulty, targets: config.tierTargets, pin: task.model,
          fixedExecutor: true, defaultModel: runner?.model ?? undefined,
        });
        if (choice.record?.binding.kind === "exact") selectedModel = choice.record.binding.id;
        tier = {
          requestedDifficulty: task.difficultySource === "unspecified" ? "unspecified" : task.difficulty ?? "unspecified",
          difficultySource: task.difficultySource === "brief" ? "explicit" : task.difficultySource === "unspecified" ? "unspecified" : "legacy",
          effectiveDifficulty, targetTier: choice.targetTier, selectedTier: choice.selectedTier, reason: choice.reason,
        };
      }
      if (work && !resuming) {
        const selectedTier = selectedDispatchTier(ctx, id);
        if (selectedTier) tier = {
          ...selectedTier,
          requestedDifficulty: task.difficultySource === "unspecified" ? "unspecified" : task.difficulty ?? "unspecified",
          difficultySource: task.difficultySource === "brief" ? "explicit" : task.difficultySource === "unspecified" ? "unspecified" : "legacy",
          effectiveDifficulty: task.difficulty ?? work.options.difficulty ?? "standard",
        };
      }
      const provider = s.providers[pick];
      const cfg = selectedModel === undefined || !provider ? provider : {...provider,model:selectedModel};
      if (!resuming && task.executorProvider && task.executor && task.executor !== pick)
        return updateTask(ctx, id, current => {
          if (current.runnerPid === process.pid) delete current.runnerPid;
        });
      attemptedExecutor = pick;
      if (resuming && !cfg) {
        if (task.executorProvider) return updateTask(ctx, id, current => {
          if (current.runnerPid === process.pid) delete current.runnerPid;
        });
        return finish(ctx, id, { status: "failed", executor: pick, model: null, files: "", report: `cannot resume: executor ${pick} is no longer configured`, backend: "direct" });
      }
      attemptedModel = cfg.model ?? null;

      if (!resuming && stopped(ctx, id)) {
        return finish(ctx, id, { status: "stopped", executor: null, model: null, files: "", report: "stopped before an executor ran", backend: "direct" });
      }
      const onSpawn = (pid: number) => {
        const identity = processIdentity(pid);
        updateTask(ctx, id, (t) => { t.childPid = pid; if (identity) t.childIdentity = identity; else delete t.childIdentity; });
        if (stopped(ctx, id) && !resolveRunner(s, pick!)?.host) killTree(pid, "SIGTERM");
      };
      if (!resuming) {
        const selectedRunner = resolveRunner(s, pick);
        if (selectedRunner) await ensureRunnerIntegration(ctx, selectedRunner);
      }
      const backend = resuming || deps.runAttempt ? null : needsDirectBackend(task, work?.options.delegationEnforcement === "strict") ? directBackend : await selectBackend(ctx, s, undefined, pick, headless ? taskLaunchChoice(task) : undefined);
      attemptedBackend = backend?.id ?? "direct";
      const localOwnerCandidate = !resuming && !deps.runAttempt && backend?.id === "direct" &&
        ctx.env.PACER_BACKEND !== "orca" && task.interactionMode !== "conversation" &&
        !heldOpenForHuman(ctx, task) &&
        !resolveRunner(s, pick)?.host &&
        (!task.worktree || !!task.retryOf || task.attempts.length > 0) &&
        // A task whose earlier attempt ran on the built-in owner continues there: its receipts predate the provider.
        (task.attempts.length === 0 || !!task.retryOf ||
          task.executorExitReceipt?.providerId === "pacer-exec-direct" &&
            task.executorExitReceipt.attempt === task.attempts.length);
      const localGit = localOwnerCandidate ? await gitInfo(ctx.run, task.brief.repo).catch(() => ({ error: "git unavailable" })) : null;
      const localTop = localGit && !("error" in localGit) ? realpathSafe(localGit.top) : realpathSafe(task.brief.repo);
      const localBusy = localOwnerCandidate && listTasksWhere(ctx, { states: ["running"] }).some(other => {
        const path = realpathSafe(other.worktree ?? other.result?.worktree ?? other.brief.repo);
        return other.id !== task.id && (!!other.runnerPid && pidAlive(other.runnerPid) || pausedForUpdate(other)) &&
          other.placement?.mode === "current" && (path === localTop || path.startsWith(`${localTop}/`));
      });
      const localPlacement = localOwnerCandidate && task.worktree ?
        reuseWorktreePlacement(task.worktree, task.brief.repo) : localOwnerCandidate ? resolvePlacement(task,
        validateExecution(s.execution).worktree, !!localBusy,
        !!localGit && !("error" in localGit) && localGit.dirty) : null;
      const ownedCurrent = localOwnerCandidate && localPlacement?.mode === "current";
      const ownedNew = localOwnerCandidate && localPlacement?.mode === "new" &&
        !!localGit && !("error" in localGit);
      const remoteRunner = resolveRunner(s, pick);
      const ownedRemote = !deps.runAttempt && !work && task.interactionMode !== "conversation" &&
        !heldOpenForHuman(ctx, task) &&
        ctx.env.PACER_BACKEND !== "orca" && !!remoteRunner?.host &&
        !!s.hosts[remoteRunner.host] && s.hosts[remoteRunner.host]!.session !== "full" &&
        validateExecution(s.execution).session !== "pty" && cfg.session !== "interactive" &&
        (!resuming || !!resuming.host);
      const ownedResume = !!resuming && task.executorProvider === "pacer-exec-direct";
      const owned = ownedCurrent || ownedNew || ownedRemote || ownedResume;
      const account = resolveRunner(s, pick)?.account ?? pick;
      const usage = (st: Status | undefined): AttemptUsage => {
        const reading = st?.accounts?.find(a => a.name === account);
        const window=reading?.window??null,resetEpoch=reading?.resetsAt??null,capturedAt=reading?.capturedAt??null;
        const observationId=capturedAt!==null&&window!==null&&resetEpoch!==null?createHash("sha256").update(JSON.stringify([account,window,resetEpoch,capturedAt,reading?.usedPct??null])).digest("hex"):null;
        return { account, usedPct: reading?.usedPct ?? null, window, at: Date.now() / 1000,
          poolId:window!==null?`${account}:${window}`:null,resetEpoch,capturedAt,observationId,stale:reading?.stale??true };
      };
      const usageAtStart = resuming ? task.pendingAttempt?.usageAtStart : usage(startStatus);
      if (resuming) routing = task.pendingAttempt?.routing;
      // Synchronous body: withLock then releases before yielding (session-create is also taken by withLockSync).
      let admissionMoved = false;
      task = await withLock(ctx,'session-create',()=>{
       if (!resuming && !admissionLive()) { admissionMoved = true; return readTask(ctx, id)!; }
       requireAgentWorkspaceBackend(ctx,id,attemptedBackend,!!resolveRunner(s,pick!)?.host);
       return updateTask(ctx, id, t => {
        if(!resuming) routeAdmission!.revalidate();
        t.pendingAttempt = { routing, usageAtStart, model: selectedModel, ...(tier ? { tier } : {}) };
        t.executor = pick; t.backend = attemptedBackend; t.attemptStartedAt = resuming ? t.attemptStartedAt ?? resuming.startedAt : Date.now() / 1000;
       });
      },{staleMs:600000});
      if (admissionMoved) {
        if (++policyChanges > 20) throw new CoreError("conflict", "Executor policy keeps changing; retry once editing is complete");
        i--; continue;
      }
      if(!resuming) routeAdmission!.checkpoint(task);
      const before = resuming ? null : await repoFingerprint(ctx, task.brief.repo);
      if (!resuming) {
        const launchCtx = { ...ctx, now: Date.now() / 1000 };
        const currentStrategy = deps.loadStrategy(launchCtx);
        if (JSON.stringify([currentStrategy.runners[pick], currentStrategy.accounts[account]]) !== JSON.stringify([s.runners[pick], s.accounts[account]])) {
          if (++policyChanges > 20) throw new CoreError("conflict", "Executor policy keeps changing; retry once editing is complete");
          i--; continue;
        }
        const prepared = await prepareLaunch(launchCtx, currentStrategy, pick, deps.computeStatus, startStatus);
        // A strategy, tool, allowlist or brief edit during this status read retries
        // admission. Revalidate would otherwise abort the step on the discarded receipt.
        if (!admissionLive()) {
          if (++policyChanges > 20) throw new CoreError("conflict", "Executor policy keeps changing; retry once editing is complete");
          i--; continue;
        }
        const refreshedById = Object.fromEntries(prepared.status.providers.map(p => [p.id, p]));
        const refreshedRanking = task.kind === "orchestrate" ? rankTurnPlanner(pick, currentStrategy, refreshedById) : rankExecutors(kind, currentStrategy, refreshedById, selection && {executors: selection.executors, order: "configured"},
          {includePlanner: !!work?.options.allowDelegation || task.interactionMode === "conversation", targetTier: fallbackTier(task.difficulty, (currentStrategy.dispatch ?? dispatchConfigSchema.parse({})).tierTargets)});
        if (task.interactionMode === "conversation" && !selection) conversationFallback(refreshedRanking, kind, currentStrategy, refreshedById, task.requestedExecutor);
        const candidate = refreshedRanking.ranked.find(e => e.id === pick);
        if (!candidate || prepared.decision.state === "ineligible") {
          const refusal = refreshedRanking.excluded.find(e => e.id === pick && REQUESTED_EXECUTOR_BUDGET_REFUSAL.test(e.reason));
          if (pick === task.requestedExecutor && refusal) throw new Error(`requested executor "${pick}" is unavailable (${refusal.reason})`);
          if (task.kind === "orchestrate") return holdForPlanner(ctx, id, pick, refreshedRanking.excluded.find(e => e.id === pick)?.reason, initial.queue?.since);
          excluded.push(...refreshedRanking.excluded);
          tried.add(pick); continue;
        }
        // The planner tier fallback ranks an uncertain planner above eligible but under-qualified executors on purpose.
        if (!task.requestedExecutor && !candidate.tierFallback && prepared.decision.state === "uncertain" && refreshedRanking.ranked.some(e => e.eligibility?.state === "eligible" && applicableIds.includes(e.id) && !tried.has(e.id))) {
          if (++policyChanges > 20) throw new CoreError("conflict", "Executor eligibility keeps changing; retry the task");
          i--; continue;
        }
        const refreshedDispatch=work?await resolveTaskDispatch(launchCtx,task,currentStrategy,prepared.status,triedCandidates,new Set([...policyExcluded.keys(), ...toolExcluded])):undefined;
        const valid = await withLock(ctx, "slots", () => withLock(ctx, PROJECT_STRATEGIES_LOCK, async () => {
          if (!admissionLive()) return false;
          routeAdmission!.revalidate();
          if (policySnapshot && projectRevision(readProjectStrategies(ctx), policySnapshot.repoKey) !== policySnapshot.rev) return false;
          const latest = deps.loadStrategy(ctx);
          if (JSON.stringify(latest) !== JSON.stringify(currentStrategy)) return false;
          if(work){
            const fresh=refreshedDispatch!;
            const original=dispatchCandidates.find(c=>c.runner===pick);
            const selected=fresh.request.candidates.find(c=>!policyExcluded.has(c.runner)&&!toolExcluded.has(c.runner)&&routeAdmission!.candidates.includes(c.runner)&&c.id===original?.id&&fresh.proposal?.state==="ranked"&&fresh.proposal.choices.some(choice=>choice.id===c.id));
            const stillEligible=!!selected;
            if(!selected||!stillEligible||!reserveDispatch(launchCtx,id,selected,fresh))return false;
          }
          return launchEvidenceCurrent({ ...ctx, now: Date.now() / 1000 }, prepared)
            && !executorExclusion({ ...ctx, now: Date.now() / 1000 }, currentStrategy, pick!);
        }));
        if (!valid) {
          if (++policyChanges > 20) throw new CoreError("conflict", "Executor evidence changed before dispatch; retry the task");
          i--; continue;
        }
        const refreshedWhy = pickNote ?? candidate.reason;
        routing = { ...routing!, eligibility: prepared.decision,
          ...(prepared.decision.state === "uncertain" ? { fallback: "uncertain" as const } : {}),
          why: toolRouteWhy ? `${toolRouteWhy}; ${refreshedWhy}` : refreshedWhy };
        if (!admissionLive()) {
          if (++policyChanges > 20) throw new CoreError("conflict", "Executor policy keeps changing; retry once editing is complete");
          i--; continue;
        }
        task = await withLock(ctx, "slots", () => withLock(ctx, PROJECT_STRATEGIES_LOCK, async () => {
          if (!admissionLive()) throw new CoreError("conflict", "Executor policy keeps changing; retry once editing is complete");
          routeAdmission!.revalidate();
          if(policySnapshot && projectRevision(readProjectStrategies(ctx),policySnapshot.repoKey)!==policySnapshot.rev)
            throw new CoreError("conflict","Project policy changed before route commit");
          if(JSON.stringify(deps.loadStrategy(ctx))!==JSON.stringify(currentStrategy))
            throw new CoreError("conflict","Strategy changed before route commit");
          return updateTask(ctx,id,t=>{
            routeAdmission!.revalidate();
            t.pendingAttempt={routing,usageAtStart,model:selectedModel,...(tier ? {tier} : {})};
          });
        }));
        routeAdmission!.checkpoint(task);
      }
      if(work?.options.delegationEnforcement==="strict"&&!(resuming&&handedOver)){
        const checkedCtx={...ctx,now:Date.now()/1000};
        const checkedRepo=task.repo?.path??task.brief.repo;
        let reason=await enforcementExclusion(checkedCtx,s,pick,checkedRepo,task.interactionMode==="conversation",{headless});
        let evidence:ReturnType<typeof certificateEvidence>|undefined;
        if(!reason)try{evidence=certificateEvidence(checkedCtx,await resolveEnforcementTarget(checkedCtx,s,pick,checkedRepo,{headless}));}
        catch(error){reason=error instanceof Error?error.message:"Native subagent control is unverified";}
        if(reason===STRICT_INTERACTIVE_REASON&&pick===task.requestedExecutor){
          releaseDispatch(ctx,id);
          updateTask(ctx,id,t=>{delete t.pendingAttempt;delete t.attemptStartedAt;delete t.executor;});
          return finish(ctx,id,{status:"failed",executor:pick,model:null,files:"",report:`${pick}: ${reason}`,backend:"direct"});
        }
        if(reason && await unmanageUnreachableRoot(ctx,s,task,routableCandidates)){
          task=updateTask(ctx,id,t=>{delete t.pendingAttempt;delete t.attemptStartedAt;delete t.executor;});
          i--;continue;
        }
        if(reason){
          releaseDispatch(ctx,id);
          task=updateTask(ctx,id,t=>{t.state="queued";t.queue={reason:"waiting_retry",detail:`Native subagent control unverified for ${pick}: ${reason}`,since:t.queue?.since??Date.now()/1000,position:1,nextAt:Date.now()/1000+30};delete t.runnerPid;delete t.executor;delete t.attemptStartedAt;delete t.run;});
          return task;
        }
        const attempt=task.attempts.length+1;
        updateWorkDecision(checkedCtx,id,attempt,{enforcement:evidence});
        appendWorkEvent(checkedCtx,id,"enforcement.checked",{attempt,runner:pick,state:"certified",certificate:evidence});
      }
      tried.add(pick);
      const selectedCandidate = dispatchCandidates.find(c=>c.runner===pick);
      if(selectedCandidate)triedCandidates.add(selectedCandidate.id);
      let executionCtx=ctx;
      if(work?.options.delegationEnforcement==="strict"){
        const markerDir=join(ctx.pacerHome,"guard-failures"),marker=join(markerDir,`${id}-${task.attempts.length+1}`);
        if(resuming&&handedOver){
          mkdirSync(markerDir,{recursive:true,mode:0o700});
          executionCtx={...executionCtx,env:{...executionCtx.env,PACER_ENFORCEMENT_MODE:"strict",PACER_GUARD_FAILURE_MARKER:marker}};
        } else {
          const token=issueEnforcementToken({...ctx,now:Date.now()/1000},id,task.attempts.length+1);
          mkdirSync(markerDir,{recursive:true,mode:0o700});
          rmSync(marker,{force:true});
          executionCtx={...executionCtx,env:{...executionCtx.env,PACER_ENFORCEMENT_MODE:"strict",PACER_ENFORCEMENT_TOKEN:token,PACER_GUARD_FAILURE_MARKER:marker}};
        }
      }
      if(work?.options.allowDelegation&&!(resuming&&handedOver)){const token=issueWorkGrant({...ctx,now:Date.now()/1000},id,task.attempts.length+1);executionCtx={...executionCtx,env:{...executionCtx.env,PACER_WORK_GRANT:token}};}
      // Orchestrator turns: issue the prg_ into the AGENT execution env only (not the
      // `_run` child). Mirrors work-grant issuance above (round-2 B1). Only the run's planner
      // gets it, also when an attempt is resumed.
      if (task.kind === "orchestrate" && pick === turnPlanner(ctx, s, task)) {
        // Shared orch task can bind turns on child runs; prefer the root run from requestId.
        const turn = liveTurnForTask(ctx, id, orchestratorRootRun(task));
        if (turn) {
          // Use the runner ctx clock: turn.deadline is on that clock (tests freeze now).
          const token = issueRunGrant(ctx, {
            runId: turn.runId, turnId: turn.id,
            deadline: Math.max(turn.deadline, ctx.now + 1),
          });
          executionCtx = {
            ...executionCtx,
            env: {
              ...executionCtx.env,
              PACER_RUN_GRANT: token,
              PACER_ROLE: "orchestrator",
              PACER_RUN_ID: turn.runId,
              PACER_TURN_ID: turn.id,
              PACER_TASK_ID: id,
            },
          };
        }
      }

      let out: AttemptOutcome;
      try {
        if (owned) {
          if (!ownedResume) task = updateTask(ctx, id, current => {
            current.executorProvider = "pacer-exec-direct";
            if (localPlacement) {
              // Distinct reused checkout must take the owned-new route; align requested so
              // executor-production does not reject a leftover placement.requested of "current"
              // (e.g. brief.repo was a sibling worktree while the retained path is elsewhere).
              const alignRequested = !!current.worktree && localPlacement.mode === "new" &&
                current.placement?.requested === "current";
              current.placement = { requested: current.placement?.requested ?? "auto",
                ...current.placement, mode: localPlacement.mode, why: localPlacement.why,
                ...(alignRequested ? { requested: "new" as const } : {}) };
            }
          });
          // A reattached owner starts a new monitor; the lost-contact mark the lost owner left must not outlive it.
          else task = updateTask(ctx, id, current => {
            if (current.progress?.phase === "lost-contact") delete current.progress;
          });
          out = await (ownedRemote ? runOwnedDirectRemote(executionCtx, cfg, task)
            : ownedResume ? resumeOwnedDirect(executionCtx, cfg, task)
              : ownedNew ? runOwnedDirectNew(executionCtx, cfg, task)
              : runOwnedDirectCurrent(executionCtx, cfg, task));
          // The routing reason (for example, why Orca was not used) belongs in the attempt log whichever direct owner ran.
          if (backend?.note && out.attempt.log) try { appendFileSync(out.attempt.log, `direct backend: ${backend.note}\n`); }
          catch { /* the attempt result stands */ }
        } else out = resuming ? await resumeAttempt(executionCtx, cfg, task) : await (deps.runAttempt ?? backend!.runAttempt)(executionCtx, cfg, task, onSpawn);
      } catch (error) {
        // The runner's own log is the only place this failure is recorded before the task is lost.
        console.error(`pacer: ${id} attempt failed: ${error instanceof Error ? error.stack ?? error.message : String(error)}`);
        const latest = readTask(ctx, id);
        if (owned && latest && TERMINAL_STATES.includes(latest.state)) return latest;
        if (owned && latest?.executorProvider === "pacer-exec-direct" &&
          !latest.startIntent && !latest.remotePrepareIntent && !latest.baseFetchIntent &&
          error instanceof CoreError &&
          (error.code === "capability_denied" || error.code === "invalid_input")) {
          const intent = latest.worktreeIntent;
          if (intent) {
            const info = await gitInfo(ctx.run, intent.workdir);
            const branch = await ctx.run(["git", "-C", intent.path, "symbolic-ref", "--quiet", "--short", "HEAD"], 10_000);
            if (intent.providerId !== "pacer-exec-direct" || intent.attempt !== latest.attempts.length + 1 ||
              intent.path !== taskWorktreePath(ctx, intent.repoTop, id) || "error" in info ||
              realpathSafe(info.top) !== realpathSafe(intent.path) || realpathSafe(info.main) !== realpathSafe(intent.repoMain) ||
              branch.code !== 0 || branch.stdout.trim() !== intent.branch || intent.branch !== `pacer/${id}` ||
              await worktreeUnchanged(ctx, intent.path, intent.baseSha) !== true) throw error;
            const removed = await removeTaskWorktree(ctx, intent.repoTop, intent.path);
            if ("error" in removed) throw new Error(removed.error);
          }
          const message = error.message, endedAt = Date.now() / 1000;
          updateTask(ctx, id, current => {
            if (current.state !== "running" || current.startIntent || current.stopPending)
              throw new CoreError("conflict", "executor state changed before refusal settlement");
            current.attempts.push({ ...(tier ? { tier } : {}), executor: cfg.id, model: cfg.model ?? null, startedAt: task.attemptStartedAt!,
              endedAt, exitCode: 1, timedOut: false, limitHit: false, log: "" });
            delete current.runClaim; delete current.pendingAttempt; delete current.worktreeIntent;
          });
          releaseDispatch(ctx, id);
          return finish(ctx, id, { status: "failed", executor: pick, model: cfg.model,
            files: "", report: message, backend: "direct" });
        }
        if (owned && latest?.executorProvider === "pacer-exec-direct" &&
          (latest.run || latest.runClaim || latest.worktreeIntent || latest.baseFetchIntent ||
            latest.remotePrepareIntent || latest.startIntent)) {
          return updateTask(ctx, id, current => {
            if (error instanceof CoreError && error.code === "plugin_timeout" &&
              current.run && current.startIntent && !current.stopPending)
              current.stopPending = { attempt: current.run.attempt, requestedAt: Date.now() / 1000,
                providerId: "pacer-exec-direct", graceMs: 5000, reason: "deadline" };
            if (current.runnerPid === process.pid) delete current.runnerPid;
            current.progress = { lastOutputAt: null, lastChangeAt: null, files: 0, commits: 0,
              logBytes: 0, host: current.run?.host ?? current.remotePrepareIntent?.alias ?? "local",
              ...current.progress, phase: "lost-contact", updatedAt: Date.now() / 1000 };
          });
        }
        if (!/ENOENT|EACCES|command not found/.test(String(error))) throw error;
        const code = /EACCES/.test(String(error)) ? 126 : 127;
        out = {
          backend: attemptedBackend, report: String(error),
          exec: { code, stdout: "", stderr: String(error), timedOut: false },
          attempt: { executor: pick, model: cfg.model, startedAt: task.attemptStartedAt!, endedAt: Date.now()/1000, exitCode: code, timedOut: false, limitHit: false, log: "" },
        };
      }
      if (owned) {
        const latest = readTask(ctx, id);
        if (latest && TERMINAL_STATES.includes(latest.state)) return latest;
      }
      if (tier) out.attempt.tier = tier;
      if (owned && readTask(ctx, id)?.stopPending) {
        const deadline = readTask(ctx, id)?.stopPending?.reason === "deadline";
        task = updateTask(ctx, id, current => {
          current.attempts.push(out.attempt);
          delete current.pendingAttempt;
          delete current.childPid;
        });
        return finish(ctx, id, { status: deadline ? "failed" : "stopped", executor: pick, model: cfg.model,
          files: "", report: out.report, backend: "direct" });
      }
      const paused = readTask(ctx, id);
      // Paused for an update: the agent was stopped, not finished. Leave the attempt open for the resume.
      if (paused && pausedForUpdate(paused)) {
        return updateTask(ctx, id, current => {
          if (current.runnerPid === process.pid) delete current.runnerPid;
          delete current.childPid; delete current.childIdentity;
        });
      }
      if (out.sessionLost) {
        task = updateTask(ctx, id, current => {
          current.attempts.push(out.attempt);
          delete current.pendingAttempt; delete current.childPid; delete current.childIdentity; delete current.pausedForUpdate;
        });
        if (work) { releaseDispatch(ctx, id); revokeWorkGrants(ctx, id); revokeEnforcementTokens(ctx, id); }
        return finish(ctx, id, { status: "failed", executor: pick, model: cfg.model, files: "", report: out.sessionLost,
          backend: out.backend ?? attemptedBackend, ...(out.worktree ? { worktree: out.worktree } : {}) });
      }
      const marked = readTask(ctx, id);
      if (marked?.unresponsive) {
        // The broker stopped this run for pings that went unanswered; consume the mark and carry it on the attempt.
        if (marked.unresponsive.attempt === (marked.run?.attempt ?? marked.attempts.length + 1))
          out.attempt.unresponsive = { pings: marked.unresponsive.pings };
        updateTask(ctx, id, current => { delete current.unresponsive; });
      }
      const failureMarker=executionCtx.env.PACER_GUARD_FAILURE_MARKER;
      if(work?.options.delegationEnforcement==="strict"&&failureMarker&&existsSync(failureMarker)){
        rmSync(failureMarker,{force:true});
        const attempt=task.attempts.length+1,loss={at:Date.now()/1000,reason:"Native guard could not report its denial to the service"};
        const row=dispatchDatabase(ctx).query<{data:string},[string,number]>("SELECT data FROM work_decisions WHERE task_id=? AND attempt=?").get(id,attempt);
        const enforcement=row?(JSON.parse(row.data) as {enforcement?:Record<string,unknown>}).enforcement:undefined;
        updateWorkDecision(ctx,id,attempt,{enforcement:{...enforcement,loss}});
        appendWorkEvent({...ctx,now:loss.at},id,"enforcement.lost",{attempt,runner:pick,reason:loss.reason});
      }
      if (remoteSkipped.size) {
        const note = [...remoteSkipped].map(([id, reason]) => `skipped ${id}: ${reason}`).join("\n");
        out.report = `${note}\n\n${out.report}`;
        if (existsSync(out.attempt.log)) appendFileSync(out.attempt.log, `\n--- routing\n${note}\n`);
      }
      out.attempt.actualModel=observedAttemptModel(pick,out.exec.stdout);
      const executedRunner = resolveRunner(s, pick);
      const authAccount = executedRunner?.account;
      const outcomeScope = authAccount && s.accounts[authAccount] ? { ...accountEvidenceScope(s.accounts[authAccount], s.hosts), runner: pick, model: out.attempt.model ?? cfg.model ?? "default", host: executedRunner?.host ?? "local" } : undefined;
      const takeover = out.takeover || !!readTask(ctx,id)?.takeover;
      // Only a failed attempt can mean a signed-out CLI; check where the CLI prints, not the agent's report.
      if (!takeover && authAccount && out.attempt.exitCode !== 0 && !out.attempt.timedOut) {
        let log = "";
        try { log = readFileSync(out.attempt.log, "utf8").slice(-4096); } catch { /* Some backends only return output. */ }
        markAuthFailed({...ctx, now: out.attempt.endedAt}, authAccount, `${out.exec.stderr}\n${out.exec.stdout.slice(-2048)}\n${log}`, {attempt: true, scope: outcomeScope});
      }
      if (!takeover && authAccount && s.accounts[authAccount]) {
        const text = `${out.exec.stderr}\n${out.exec.stdout.slice(-2048)}`;
        const classification = out.exec.code === 0 ? "success" : out.attempt.limitHit ? "quota"
          : attemptAuthError.test(text) ? "authentication"
          : /no active (?:subscription|coding.plan)|subscription (?:expired|required|inactive)/i.test(text) ? "subscription" : "task";
        await recordExecutionEvidence({ ...ctx, now: out.attempt.endedAt }, outcomeScope!, {
          endedAt: out.attempt.endedAt, exitCode: out.exec.code, timedOut: out.exec.timedOut, classification,
          ...(classification === "quota" ? { until: exhaustUntil(byId[pick], cfg, out.attempt.endedAt, text) } : {}),
        });
      }
      if (takeover) { delete out.attempt.brokenReason; out.attempt.limitHit = false; delete out.attempt.unresponsive; }
      const duration = out.attempt.endedAt - out.attempt.startedAt;
      if (!takeover && out.backend !== "orca" && out.exec.code !== 0 && !out.exec.timedOut && duration <= 10) {
        const isolated = !!out.worktree && realpathSafe(out.worktree) !== realpathSafe(task.brief.repo);
        let unchanged: boolean | null;
        if (resuming) unchanged = null;
        else if (isolated) unchanged = await worktreeUnchanged(ctx, out.worktree!, readTask(ctx, id)?.baseSha ?? readTask(ctx, id)?.baseBranch);
        else { const after = await repoFingerprint(ctx, out.worktree ?? task.brief.repo); unchanged = before === null && after === null ? null : before !== null && before === after; }
        const reason = brokenReason(out.exec, duration, unchanged);
        if (reason) out.attempt.brokenReason = reason;
      }
      if(work){releaseDispatch(ctx,id);revokeWorkGrants(ctx,id);revokeEnforcementTokens(ctx,id);}
      if(work)out.attempt.dispatchSettingsHash=dispatchSettingsHash(s,pick);
      out.attempt.routing = routing;
      out.attempt.usageAtStart = usageAtStart;
      const refreshAccounts = s.accounts[account] && usageRefreshCapability(s.accounts[account]) !== "unavailable" ? [account] : [];
      out.attempt.usageAtEnd = usage(await safe(() => deps.computeStatus({ ...ctx, now: Date.now() / 1000 }, s, {refreshAccounts}), undefined));
      attemptedBackend = out.backend ?? attemptedBackend;
      out.attempt.tokens = extractAttemptTokens({ executor: pick, log: attemptUsageText(ctx, id, task.attempts.length + 1, pick, out.attempt.log),
        exitCode: out.attempt.exitCode, timedOut: out.attempt.timedOut, takeover, now: out.attempt.endedAt });
      task = await withTaskLockAsync(ctx, id, () => updateTask(ctx, id, (t) => {
        t.attempts.push(out.attempt);
        // Same transaction as the attempt; an index failure must not lose the attempt itself.
        try { recordAttemptUsage(ctx, t, t.attempts.length, out.attempt.tokens!, authAccount); } catch (error) { console.warn(`pacer: token usage index not updated for ${id}: ${error instanceof Error ? error.message : String(error)}`); }
        delete t.pendingAttempt;
        t.backend = attemptedBackend;
        delete t.childPid;
        delete t.childIdentity;
      }));
      try {
        const result: TaskResult | undefined = out.worktree ? {
          status: "done", executor: pick, model: cfg.model, files: "", report: "",
          backend: attemptedBackend, worktree: out.worktree,
        } : task.result;
        await persistTaskDiff(ctx, { ...task, state: "done", result });
      } catch (error) {
        out.report += `\n\nCould not save review diff: ${error instanceof Error ? error.message : String(error)}`;
      }
      if (task.state === "stopped") {
        return finish(ctx, id, { status: "stopped", executor: pick, model: cfg.model, files: "", report: out.report, backend: out.backend ?? "direct" });
      }
      // A conversation ending (or escalating with a question) now takes the same path as a
      // delegated task: a real diff, an optional acceptance check, and eligibility for
      // needs_input/review/retry, rather than a done/failed verdict with no verification.
      if (task.question && task.question.answer === undefined) {
        const v = out.partial ? {files:"(kept on host)"} : await deps.verifyRepo(out.worktree ?? task.brief.repo, undefined, ctx.env);
        return finish(ctx,id,{status:"needs_input", executor:pick, model:cfg.model, ...v, report:out.report, backend:attemptedBackend, ...(out.worktree ? {worktree:out.worktree} : {})});
      }
      if (out.attempt.brokenReason) {
        // Cursor identity is scoped to the executable and is rechecked as soon as it changes.
        if (!isCursorCliRefusal(out.attempt.brokenReason)) markBroken({ ...ctx, now: Date.now()/1000 }, pick, out.attempt.brokenReason);
        lastBroken = { brokenExecutor: pick, brokenReason: out.attempt.brokenReason };
        if (pick === task.requestedExecutor) requestedUnavailable = `broken: ${out.attempt.brokenReason}`;
        // An owned launch failure settles here; an owned run stopped for a provider retry loop moves on like a limit.
        if (owned && !isProviderRetrying(out.attempt.brokenReason)) return finish(ctx, id, { status: "failed", executor: pick,
          model: cfg.model, files: "", report: `executor not working: ${out.attempt.brokenReason}`,
          backend: attemptedBackend, ...lastBroken, ...(out.resumeRejected ? { resumeRejected: true } : {}) });
        if (owned) task = updateTask(ctx, id, current => {
          delete current.run; delete current.executorProvider; delete current.executor;
          delete current.attemptStartedAt;
        });
        continue;
      }
      lastBroken = undefined;
      lastUnresponsive = undefined;
      if (out.attempt.unresponsive) {
        // One unresponsive attempt moves the task to another executor; a second one ends it.
        const pings = out.attempt.unresponsive.pings;
        if (task.attempts.slice(0, -1).some(a => a.unresponsive)) {
          updateTask(ctx, id, current => { delete current.unresponsive; });
          return finish(ctx, id, { status: "failed", executor: pick, model: cfg.model, files: "",
            report: `executor unresponsive: no progress after ${pings} pings`, backend: attemptedBackend });
        }
        task = updateTask(ctx, id, current => {
          delete current.unresponsive;
          if (owned) { delete current.run; delete current.executorProvider; delete current.executor; delete current.attemptStartedAt; }
        });
        lastUnresponsive = { executor: pick, pings };
        continue;
      }
      if (out.attempt.limitHit) {
        lastLimitReport = out.report;
        markExhausted({ ...ctx, now: out.attempt.endedAt }, resolveRunner(s, pick)?.account ?? pick, exhaustUntil(byId[pick], cfg, Date.now() / 1000, `${out.exec.stderr}\n${out.exec.stdout}\n${out.report}`), { scope: outcomeScope });
        if (pick === task.requestedExecutor) requestedUnavailable = "limit";
        if (owned) task = updateTask(ctx, id, current => {
          delete current.run; delete current.executorProvider; delete current.executor;
          delete current.attemptStartedAt;
        });
        continue;
      }
      if (!out.partial) task = updateTask(ctx, id, t => {
        const now = Date.now() / 1000;
        t.progress = {
          lastOutputAt: null, lastChangeAt: null, files: 0, commits: 0, logBytes: 0,
          host: task.run?.host ?? "local",
          ...t.progress, phase: "testing", updatedAt: now,
        };
      });
      const v: Verification = out.partial ? { files: "(kept on host)" } : await deps.verifyRepo(out.worktree ?? task.brief.repo, agentChecksPending(ctx,id)?undefined:task.brief.acceptance, ctx.env, (task.brief.acceptanceTimeoutMin ?? 10) * 60_000, task.brief.pipefail);
      const ok = out.exec.code === 0 && !out.exec.timedOut;
      const changed = !!v.files.trim() && !["(no changes)", "(not a git repository)"].includes(v.files.trim());
      const review = changed && !out.exec.timedOut && out.exec.code > 0 && out.exec.code < 126;
      const status = out.partial ? "partial" : !ok ? review ? "partial" : "failed" : v.acceptance && !v.acceptance.passed ? "partial" : "done";
      const report = requestedUnavailable ? `requested ${task.requestedExecutor} unavailable (${requestedUnavailable}); ran on ${pick}\n\n${out.report}` : out.report;
      const result: TaskResult = { status, executor: pick, model: cfg.model, ...v, report, backend: out.backend ?? "direct", ...(out.worktree ? { worktree: out.worktree } : {}), ...(out.resumeRejected ? { resumeRejected: true } : {}) };
      const check = await safe(() => hooks.resultCheck(ctx, task, result), undefined);
      return finish(ctx, id, check ? { ...result, check } : result);
    }

    const req = task.requestedExecutor;
    const why = req && !tried.has(req)
      ? `requested executor "${req}" is unavailable (${excluded.find((e) => e.id === req)?.reason ?? "not in the routing list"})`
      : tried.size >= MAX_ATTEMPTS
        ? `attempt limit reached (${MAX_ATTEMPTS}); every executor tried hit a limit (${[...tried].join(", ")})`
      : tried.size
        ? `every executor tried hit a limit (${[...tried].join(", ")})`
        : `no executor available (${excluded.map((e) => `${e.id}: ${e.reason}`).join(", ") || "none configured"})`;
    const unavailableBroken = Object.entries(readBroken({ ...ctx, now: Date.now()/1000 })).find(([id]) => (!req || id === req) && excluded.some(e => e.id === id));
    // An unresponsive last attempt with no executor left ends the task for that reason, not as a limit.
    if (lastUnresponsive && !lastBroken) return finish(ctx, id, { status: "failed", executor: lastUnresponsive.executor, model: attemptedModel,
      files: "", report: `executor unresponsive: no progress after ${lastUnresponsive.pings} pings`, backend: attemptedBackend });
    const failure = lastBroken ?? (unavailableBroken && (tried.size === 0 || req === unavailableBroken[0]) ? { brokenExecutor: unavailableBroken[0], brokenReason: unavailableBroken[1].reason } : undefined);
    return finish(ctx, id, { status: failure || !excluded.some(e => e.reason === "exhausted" || e.eligibility?.budget === "exhausted") && !lastLimitReport ? "failed" : "limit", executor: failure?.brokenExecutor ?? attemptedExecutor, model: attemptedModel, files: "", report: failure ? `executor not working: ${failure.brokenReason}` : [why, lastLimitReport].filter(Boolean).join("\n\n"), backend: attemptedBackend, ...failure });
  } catch (error) {
    const message = error instanceof CoreError ? [error.message, error.hint].filter(Boolean).join(". ") : error instanceof Error ? error.message : String(error);
    const latest = readTask(ctx, id);
    // A runner error while its attempt is paused leaves the task to the resume, not to a failure.
    if (latest && pausedForUpdate(latest)) {
      console.error(`pacer: ${id} runner error while paused: ${message}`);
      return updateTask(ctx, id, current => { if (current.runnerPid === process.pid) delete current.runnerPid; });
    }
    return finish(ctx, id, { status: "failed", executor: attemptedExecutor, model: attemptedModel, files: "", report: `pacer runner error: ${message}`, backend: attemptedBackend });
  }
}
