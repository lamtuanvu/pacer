// One admission for the queue drain and the direct runner.
// Status, runner tools, the project allowlist, the brief and the task are read
// together. The reservation, wait or settlement is written only while that
// revision still matches. Any mismatch retries from the read; a stop is never
// overwritten by a missing-tool settlement.
import type { Strategy } from "../config/strategy";
import { projectSnapshot } from "../core/project-policy";
import type { Status } from "../engine/status";
import type { ProjectSelection } from "../engine/project-routing";
import type { Ctx } from "../types";
import type { EvidenceNeed } from "../workflow/schema";
import { goalForToolDecision, routeByRunnerTools, type ToolRouteDecision } from "../workflow/tool-route";
import { userStopped } from "./held-report";
import { readTask, updateTask } from "./store";
import type { TaskRecord, TaskState } from "./types";

/** Boundaries a test can use to change admission inputs deterministically. */
export const ADMISSION_STEPS = ["read", "status", "hooks", "commit", "prelaunch"] as const;
export type AdmissionStep = typeof ADMISSION_STEPS[number];
/** The decision was computed from inputs that have since changed. Run the read again. */
export const ADMISSION_RETRY = Symbol("pacer.admission.retry");
export const ADMISSION_BOUND = 20;

export function admissionBriefKey(task: TaskRecord): string {
  return JSON.stringify({
    goal: task.brief.goal,
    scope: task.brief.scope ?? null,
    context: task.brief.context ?? null,
    constraints: task.brief.constraints ?? null,
    acceptance: task.brief.acceptance ?? null,
  });
}

export interface AdmissionEpoch {
  taskId: string;
  repoKey: string;
  taskRev: number;
  state: TaskState;
  briefKey: string;
  strategyKey: string;
  projectRev: number;
  selectionKey: string;
  needsKey: string;
}

export interface AdmissionSnapshot {
  task: TaskRecord;
  strategy: Strategy;
  status: Status;
  basis: RouteAdmissionBasis;
  needs: readonly EvidenceNeed[];
  epoch: AdmissionEpoch;
}

export type AdmissionCommitResult = TaskRecord | "stale" | "stopped";
export type AdmissionDecision<T> = T | typeof ADMISSION_RETRY | { stopped: true };

export interface AdmissionGate {
  snap: AdmissionSnapshot;
  /** True when strategy, tools, allowlist, brief, needs and the task revision still match this attempt. */
  matches(): boolean;
  /**
   * Write only while this attempt's revision still matches and the task is still
   * in an expected non-terminal state. A stop wins and writes nothing.
   */
  commit(mutate: (task: TaskRecord) => void): AdmissionCommitResult;
}

function selectionKey(selection: ProjectSelection | undefined): string {
  return JSON.stringify({ executors: selection?.executors ?? null, references: selection?.references ?? null });
}

function stoppedTask(task: TaskRecord | null | undefined): boolean {
  return !!task && (task.state === "stopped" || userStopped(task));
}

export function admissionEpoch(task: TaskRecord, strategy: Strategy, repoKey: string, needs: readonly EvidenceNeed[], ctx: Ctx): AdmissionEpoch {
  const basis = captureRouteAdmission(ctx, strategy, repoKey, needs);
  return {
    taskId: task.id,
    repoKey,
    taskRev: task.rev,
    state: task.state,
    briefKey: admissionBriefKey(task),
    strategyKey: JSON.stringify(strategy),
    projectRev: basis.projectRev,
    selectionKey: selectionKey(basis.selection),
    needsKey: JSON.stringify([...needs]),
  };
}

function epochsMatch(left: AdmissionEpoch, right: AdmissionEpoch): boolean {
  return left.taskRev === right.taskRev && left.state === right.state && left.briefKey === right.briefKey
    && left.strategyKey === right.strategyKey && left.projectRev === right.projectRev
    && left.selectionKey === right.selectionKey && left.needsKey === right.needsKey;
}

/** Strategy, tools, allowlist, brief and needs still match. Ignores the task revision our own writes advanced. */
export function admissionInputsMatch(ctx: Ctx, epoch: AdmissionEpoch, strategy: Strategy, needs: readonly EvidenceNeed[]): boolean {
  const task = readTask(ctx, epoch.taskId);
  if (!task || stoppedTask(task)) return false;
  const live = admissionEpoch(task, strategy, epoch.repoKey, needs, ctx);
  return live.briefKey === epoch.briefKey && live.strategyKey === epoch.strategyKey
    && live.projectRev === epoch.projectRev && live.selectionKey === epoch.selectionKey && live.needsKey === epoch.needsKey;
}

export interface RouteAdmissionBasis {
  /** Runner id, enablement, agent, account, host and tools. */
  fingerprint: string;
  repoKey: string;
  projectRev: number;
  selection: ProjectSelection | undefined;
  needs: readonly EvidenceNeed[];
  /** Set when the task has tool needs. Absent for ordinary routing. */
  decision?: ToolRouteDecision;
  /** Enabled runners that do not advertise every need. */
  toolExcluded: ReadonlySet<string>;
}

function runnerIdentity(strategy: Strategy) {
  return Object.values(strategy.runners).map(runner => ({
    id: runner.id,
    enabled: runner.enabled !== false,
    agent: runner.agent,
    account: runner.account,
    host: runner.host ?? "local",
    tools: [...(runner.tools ?? [])].sort(),
  })).sort((a, b) => a.id.localeCompare(b.id));
}

/** Resolve tools and the project allowlist against this strategy, not an earlier one. */
export function captureRouteAdmission(ctx: Ctx, strategy: Strategy, repoKey: string, needs: readonly EvidenceNeed[]): RouteAdmissionBasis {
  const snapshot = projectSnapshot(ctx, strategy, repoKey);
  const decision = needs.length
    ? routeByRunnerTools(needs, Object.values(strategy.runners).map(runner => ({
      id: runner.id, enabled: runner.enabled, tools: runner.tools,
    })))
    : undefined;
  const qualified = new Set(decision?.qualified ?? []);
  const toolExcluded = new Set(decision
    ? Object.values(strategy.runners).filter(runner => runner.enabled !== false && !qualified.has(runner.id)).map(runner => runner.id)
    : []);
  return {
    fingerprint: JSON.stringify(runnerIdentity(strategy)),
    repoKey,
    projectRev: snapshot.rev,
    selection: snapshot.selection,
    needs: [...needs],
    ...(decision ? { decision } : {}),
    toolExcluded,
  };
}

/** True when a fresh read still resolves to the same identity, tools and allowlist. */
export function routeAdmissionCurrent(ctx: Ctx, strategy: Strategy, basis: RouteAdmissionBasis): boolean {
  const again = captureRouteAdmission(ctx, strategy, basis.repoKey, basis.needs);
  const sameSelection = JSON.stringify(again.selection?.executors ?? null) === JSON.stringify(basis.selection?.executors ?? null)
    && JSON.stringify(again.selection?.references ?? null) === JSON.stringify(basis.selection?.references ?? null);
  return again.fingerprint === basis.fingerprint && again.projectRev === basis.projectRev && sameSelection;
}

/** Record the decision on a pick, a wait or a closed failure. A wait names who qualifies and drops a stale missing-tool note. */
export function applyRouteDecision(task: TaskRecord, basis: RouteAdmissionBasis, chosen: string | null): void {
  if (!basis.decision || !task.toolRoute) return;
  const missing = basis.decision.qualified.length > 0 ? [] : [...basis.decision.missing];
  task.toolRoute = {
    ...task.toolRoute,
    qualified: [...basis.decision.qualified],
    missing,
    chosen,
    why: basis.decision.why,
  };
  task.brief = { ...task.brief, goal: goalForToolDecision(task.brief.goal, { missing, why: basis.decision.why }) };
}

export interface AdmitRouteOptions<T> {
  ctx: Ctx;
  taskId: string;
  repoKey: string;
  /** States this admission may settle or reserve from. Stop is never one of them. */
  fromStates: readonly TaskState[];
  needsOf(task: TaskRecord): readonly EvidenceNeed[];
  loadStrategy(ctx: Ctx): Strategy;
  computeStatus(ctx: Ctx, strategy: Strategy): Promise<Status>;
  onStep?(step: AdmissionStep): void | Promise<void>;
  /**
   * Rank and commit from `gate.snap`. Status was computed for `gate.snap.strategy`.
   * Write the task only through `gate.commit`. Return `ADMISSION_RETRY` when an
   * input changed, or `{ stopped: true }` when a stop won.
   */
  decide(gate: AdmissionGate): Promise<AdmissionDecision<T>>;
  /** After the decision is stored, confirm a launch. A retry restores this attempt's write. */
  confirm?(gate: AdmissionGate, value: T): Promise<AdmissionDecision<T>>;
}

export type AdmitRouteResult<T> =
  | { ok: true; value: T; task: TaskRecord; epoch: AdmissionEpoch }
  | { ok: false; reason: "stopped"; task: TaskRecord }
  | { ok: false; reason: "pending"; task: TaskRecord | null };

/**
 * Read status, tools, allowlist, brief and task state, decide, and commit that
 * decision in one compare-and-swap. A mismatched revision retries from the read.
 * Nothing is settled from a snapshot that no longer matches, and a stop wins
 * over a missing-tool failure.
 */
export async function admitRoute<T>(options: AdmitRouteOptions<T>): Promise<AdmitRouteResult<T>> {
  const { ctx, taskId } = options;
  for (let attempt = 0; attempt < ADMISSION_BOUND; attempt++) {
    await options.onStep?.("read");
    const opened = readTask(ctx, taskId);
    if (!opened) return { ok: false, reason: "pending", task: null };
    if (stoppedTask(opened)) return { ok: false, reason: "stopped", task: opened };
    if (!options.fromStates.includes(opened.state)) return { ok: false, reason: "pending", task: opened };
    const strategy = options.loadStrategy(ctx);
    const needs = options.needsOf(opened);
    let epoch = admissionEpoch(opened, strategy, options.repoKey, needs, ctx);
    const basis = captureRouteAdmission(ctx, strategy, options.repoKey, needs);
    const baseline = structuredClone(opened);
    let committed: { state: TaskState; executor: string | undefined } | undefined;

    const liveEpoch = (task: TaskRecord, currentStrategy: Strategy, currentNeeds: readonly EvidenceNeed[]) =>
      admissionEpoch(task, currentStrategy, options.repoKey, currentNeeds, ctx);
    const stoppedNow = () => stoppedTask(readTask(ctx, taskId));
    const matches = () => {
      const task = readTask(ctx, taskId);
      if (!task || stoppedTask(task)) return false;
      return epochsMatch(epoch, liveEpoch(task, options.loadStrategy(ctx), options.needsOf(task)));
    };
    const restore = () => {
      if (!committed) return;
      updateTask(ctx, taskId, task => {
        if (stoppedTask(task) || task.state !== committed!.state) return;
        if (committed!.executor !== undefined && task.executor !== committed!.executor) return;
        task.state = baseline.state;
        if (baseline.queue) task.queue = structuredClone(baseline.queue); else delete task.queue;
        if (baseline.executor) task.executor = baseline.executor; else delete task.executor;
        if (baseline.runnerPid) task.runnerPid = baseline.runnerPid; else delete task.runnerPid;
        if (baseline.attemptStartedAt !== undefined) task.attemptStartedAt = baseline.attemptStartedAt; else delete task.attemptStartedAt;
        if (baseline.pendingAttempt) task.pendingAttempt = structuredClone(baseline.pendingAttempt); else delete task.pendingAttempt;
        if (baseline.result) task.result = structuredClone(baseline.result); else delete task.result;
        if (baseline.toolRoute) task.toolRoute = structuredClone(baseline.toolRoute); else delete task.toolRoute;
        if (baseline.run) task.run = structuredClone(baseline.run); else delete task.run;
      });
      committed = undefined;
    };

    await options.onStep?.("status");
    if (stoppedNow()) return { ok: false, reason: "stopped", task: readTask(ctx, taskId)! };
    const status = await options.computeStatus(ctx, strategy);
    if (stoppedNow()) return { ok: false, reason: "stopped", task: readTask(ctx, taskId)! };
    if (!matches()) continue;

    await options.onStep?.("hooks");
    if (stoppedNow()) return { ok: false, reason: "stopped", task: readTask(ctx, taskId)! };
    if (!matches()) continue;
    const current = readTask(ctx, taskId);
    if (!current) return { ok: false, reason: "pending", task: null };

    await options.onStep?.("commit");
    if (stoppedNow()) return { ok: false, reason: "stopped", task: readTask(ctx, taskId)! };
    if (!matches()) continue;
    const fresh = readTask(ctx, taskId);
    if (!fresh) return { ok: false, reason: "pending", task: null };

    const snap: AdmissionSnapshot = { task: fresh, strategy, status, basis, needs, epoch };
    const gate: AdmissionGate = {
      snap,
      matches,
      commit(mutate) {
        let kind: "ok" | "stale" | "stopped" = "ok";
        const written = updateTask(ctx, taskId, task => {
          if (stoppedTask(task)) { kind = "stopped"; return; }
          if (!options.fromStates.includes(task.state)) { kind = "stale"; return; }
          const now = liveEpoch(task, options.loadStrategy(ctx), options.needsOf(task));
          if (!epochsMatch(epoch, now)) { kind = "stale"; return; }
          mutate(task);
        });
        if (kind !== "ok") return kind;
        if (written.rev !== epoch.taskRev || written.state !== epoch.state || admissionBriefKey(written) !== epoch.briefKey) {
          committed = { state: written.state, executor: written.executor };
        }
        // Keep the strategy, allowlist and needs this status was computed for.
        // Only the task fields this write changed advance, so a strategy edit
        // during the write still fails the next check.
        epoch = {
          ...epoch,
          taskRev: written.rev,
          state: written.state,
          briefKey: admissionBriefKey(written),
        };
        snap.epoch = epoch;
        snap.task = written;
        return written;
      },
    };

    const decision = await options.decide(gate);
    if (decision === ADMISSION_RETRY) { restore(); continue; }
    if (decision && typeof decision === "object" && "stopped" in decision) {
      const task = readTask(ctx, taskId);
      if (task && stoppedTask(task)) return { ok: false, reason: "stopped", task };
      restore();
      continue;
    }

    // Our own reservation advances the task revision. A mismatch here is an
    // admission input (strategy, tools, allowlist, brief, needs), or a stop.
    const inputsMatch = () => {
      const task = readTask(ctx, taskId);
      if (!task) return false;
      return admissionInputsMatch(ctx, epoch, options.loadStrategy(ctx), options.needsOf(task));
    };
    await options.onStep?.("prelaunch");
    if (stoppedNow()) return { ok: false, reason: "stopped", task: readTask(ctx, taskId)! };
    if (!inputsMatch()) { restore(); continue; }
    const confirmed = options.confirm ? await options.confirm(gate, decision) : decision;
    if (confirmed === ADMISSION_RETRY) { restore(); continue; }
    if (confirmed && typeof confirmed === "object" && "stopped" in confirmed) {
      const task = readTask(ctx, taskId);
      if (task && stoppedTask(task)) return { ok: false, reason: "stopped", task };
      restore();
      continue;
    }
    const task = readTask(ctx, taskId);
    if (!task) return { ok: false, reason: "pending", task: null };
    if (stoppedTask(task)) return { ok: false, reason: "stopped", task };
    return { ok: true, value: confirmed as T, task, epoch };
  }
  return { ok: false, reason: "pending", task: readTask(ctx, taskId) };
}
