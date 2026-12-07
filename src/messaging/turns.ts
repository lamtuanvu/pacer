import { existsSync } from "node:fs";
import { join } from "node:path";
import { CoreError } from "../core/errors";
import { projectSnapshot, resolvePolicyRepo } from "../core/project-policy";
import type { ProjectSelection } from "../engine/project-routing";
import type { OutboxEvent } from "../link/envelope";
import { publish } from "../link/publish";
import { publishTaskMessages } from "./publish";
import { launchTaskRunner, spawnRunner as defaultSpawn, type SpawnRunner } from "../tasks/api";
import { loadStrategy, type ProviderCfg, type Strategy } from "../config/strategy";
import { appendActivity } from "../activity/log";
import { executorsFor } from "../engine/rank";
import { admissionLifetime } from "../tasks/creation-admission";
import { getWork } from "../dispatch/work";
import { restartWorkForTurn } from "../core/work";
import { headlessTurnPath } from "../exec/launch";
import { withoutPlannerSession } from "../exec/process";
import { readTask, updateTask, withTaskLock } from "../tasks/store";
import type { TaskRecord } from "../tasks/types";
import type { Ctx } from "../types";
import { isClosed, waitsForAnswer } from "./closed";
import { parentOf, participantKind, rootOf, taskOf } from "./participants";
import { effectivePolicy } from "./policy";
import * as store from "./store";
import type { Message } from "./types";
import { rootRunId } from "../workflow/store";
import { budgetAllowsMessage, countMessageTurn } from "../workflow/budget";
import { runIdForParticipant } from "./run-route";
import { turnPlanner } from "../workflow/turn-planner";
import { isPlannerTask } from "../workflow/live-answer";
import { randomBytes } from "node:crypto";
import { dataPreamble } from "../workflow/template";

export { PLANNER_HOLD } from "./planner-hold";
import { PLANNER_HOLD } from "./planner-hold";
export type Delivery = "turn_started" | "queued" | "pull" | "held" | "closed" | "cap" | "live_unavailable" | "no_session" | "live";
const REPORT_BYTES = 64 * 1024;

export { isClosed };
const sessionAgent = (t: TaskRecord) => t.run?.executor ?? t.result?.executor ?? null;
/** Unique per turn: the attempt it will run as, then the task's turn count, so a run that ended before any attempt never reuses an id. */
export const turnKey = (ctx: Ctx, t: TaskRecord, replay = false) => `${t.id}#${t.attempts.length + 1}.${store.turnsForTask(ctx, t.id) + 1}${replay ? "r" : ""}`;

export function notifyMessage(ctx: Ctx, m: Message): Promise<unknown> {
  // Task 7 registers the "message" entity kind in src/link/envelope.ts.
  const event: OutboxEvent = { type: "entity", data: { kind: "message", id: m.id, value: m } };
  // A message to or from the human changes what the task shows them and what needs them.
  return m.to === "human" || m.from === "human" ? publishTaskMessages(ctx, [m.taskId], [event]) : publish(ctx, [event]);
}

/** Marks the recipient's messages read; reading the human's updates their tasks' attention at once. */
export function readMessages(ctx: Ctx, to: string, ids: string[], at = ctx.now): number {
  const read = store.markRead(ctx, to, ids, at);
  if (read && to === "human") void publishTaskMessages(ctx, ids.map(id => store.getMessage(ctx, id)?.taskId ?? null));
  return read;
}

/** The runner config for a turn; an executor that is no longer configured has only its id. */
function turnRunner(ctx: Ctx, executor: string): Pick<ProviderCfg, "id" | "via"> {
  try { return loadStrategy(ctx).providers[executor] ?? { id: executor, via: null }; } catch { return { id: executor, via: null }; }
}

/** A message turn can run for this task: it ran locally through the direct backend with an executor that resumes or replays headless. */
export function turnCapable(ctx: Ctx, t: TaskRecord): boolean {
  const executor = sessionAgent(t);
  return !!executor && !t.run?.host && !(t.result?.backend && t.result.backend !== "direct") && !!headlessTurnPath(turnRunner(ctx, executor));
}

/** The task worktree a message turn resumes in; the turn fails when it is gone. */
export const turnWorktree = (t: TaskRecord): string | null => t.worktree ?? t.result?.worktree ?? null;

/** Who asks for a turn: `automatic` is the broker or a run end, rather than someone who just sent the task a message. */
export interface TurnSource { automatic?: boolean }

/**
 * Why no turn can start for this task now, or null when one can. Checked again under the task lock.
 * A turn drops the task's open question and takes over its worktree, so an automatic one starts neither for messages that
 * wait for the question's answer (they go out with its turn) nor on a task that a retry replaced.
 */
function turnBlocked(ctx: Ctx, t: TaskRecord | null, o: TurnSource = {}): Delivery | null {
  if (!t || isClosed(t)) return "closed";
  if (t.state === "running" && liveRun(t)) return "live";
  // A planner task runs only as an engine turn, which issues its run grant: no message starts one.
  if (isPlannerTask(ctx, t)) return "queued";
  if (t.interactionMode === "conversation") return t.state === "running" && t.run ? "live" : "live_unavailable";
  if (getWork(ctx, t.id) && ["queued", "running"].includes(t.state)) return "pull";
  if (t.state === "queued" || t.state === "running") return "queued";
  const pending = store.pendingFor(ctx, `task:${t.id}`);
  if (!pending.length) return "queued";
  if (o.automatic && (replacedByRetry(ctx, t) || pending.every(m => waitsForAnswer(t, m)))) return "queued";
  if (!sessionAgent(t) || !turnCapable(ctx, t)) return "no_session";
  const work = getWork(ctx, t.id);
  if (work && t.attempts.length >= (work.options.maxAttempts ?? 3)) return "cap";
  const root = rootOf(ctx, `task:${t.id}`);
  if (store.turnsForRoot(ctx, root) >= effectivePolicy(ctx, { root }).config.tree.max_turns) return "cap";
  return null;
}

/**
 * Begin a resume turn when the task is settled and has pending messages. A turn runs headless through the direct backend;
 * a runner that cannot do that leaves the messages pending. Managed work nodes read theirs with their grant (plan 1).
 * Callers outside tests use beginTurn, which admits the turn through project policy first.
 */
export function startTurnIfIdle(ctx: Ctx, id: string, spawn: SpawnRunner = defaultSpawn, o: TurnSource & { replay?: boolean; executor?: string; guard?: () => void } = {}): Delivery {
  let start = false;
  const result = withTaskLock(ctx, id, (): Delivery => {
    const t = readTask(ctx, id);
    const blocked = turnBlocked(ctx, t, o);
    if (blocked || !t) return blocked ?? "closed";
    // Cross-run messages from a spent sender wait for a natural turn (D2.11 / D3).
    if (onlySpentCrossRunPending(ctx, id)) return "queued";
    const prior = sessionAgent(t)!;
    // Policy admitted another executor: it cannot resume the prior session, so it replays the thread.
    const executor = o.executor ?? prior;
    if (executor !== prior && !headlessTurnPath(turnRunner(ctx, executor))) return "no_session";
    const replay = !!o.replay || executor !== prior;
    o.guard?.();
    const root = rootOf(ctx, `task:${id}`);
    // The runner deletes run when the attempt starts, so the session to resume is captured now.
    const session = !replay && t.run?.executor === executor ? t.run.agentSession : undefined;
    const turn = turnKey(ctx, t, replay);
    if (getWork(ctx, id)) {
      const pending = { id: turn, executor, at: ctx.now, ...(session ? { session } : {}), ...(replay ? { replay: true } : {}) };
      restartWorkForTurn(ctx, id, pending, spawn, { expectRev: t.rev, onReset: () => { store.recordTurn(ctx, { id: turn, taskId: id, rootId: root, at: ctx.now }); } });
      return "turn_started";
    }
    store.recordTurn(ctx, { id: turn, taskId: id, rootId: root, at: ctx.now });
    updateTask(ctx, id, x => {
      x.pendingTurn = { id: turn, executor, at: ctx.now, ...(session ? { session } : {}), ...(replay ? { replay: true } : {}) };
      x.requestedExecutor = executor;
      x.state = "queued";
      x.worktree = x.worktree ?? x.result?.worktree;
      if (!x.worktree) delete x.worktree;
      delete x.result; delete x.settledAt; delete x.queue; delete x.reviewRequest; delete x.progress; delete x.runnerPid;
      if (x.question && x.question.answer === undefined) delete x.question;
    });
    start = true;
    return "turn_started";
  });
  // Same environment scrub as the managed restart in src/core/work.ts:171, and the sender's planner session is not the runner's.
  if (start) launchTaskRunner({ ...ctx, env: { ...withoutPlannerSession(ctx.env), PACER_WORK_GRANT: undefined, PACER_ROLE: undefined } }, id, spawn);
  // Count cross-run message turns when the turn actually starts — including drain/replay (D2.11).
  if (result === "turn_started") countCrossRunMessageBudget(ctx, id);
  return result;
}

/**
 * Charge the sender's workflow run when this task's message turn is cross-run.
 * Spent senders ride along on a turn started for another reason without counting.
 * Participants are resolved from stored step / orchestrator rows (ADR 0011).
 */
function countCrossRunMessageBudget(ctx: Ctx, taskId: string): void {
  const toRun = runIdForParticipant(ctx, `task:${taskId}`);
  if (!toRun) return;
  const pending = store.pendingFor(ctx, `task:${taskId}`);
  for (const m of pending) {
    const fromRun = runIdForParticipant(ctx, m.from);
    if (!fromRun) continue;
    if (rootRunId(ctx, fromRun) === rootRunId(ctx, toRun)) continue;
    if (!budgetAllowsMessage(ctx, fromRun)) continue;
    countMessageTurn(ctx, fromRun);
    return;
  }
}

/** True when every pending inbound message is a cross-run send from a spent budget. */
function onlySpentCrossRunPending(ctx: Ctx, taskId: string): boolean {
  const toRun = runIdForParticipant(ctx, `task:${taskId}`);
  if (!toRun) return false;
  const pending = store.pendingFor(ctx, `task:${taskId}`);
  if (pending.length === 0) return false;
  return pending.every(m => {
    const fromRun = runIdForParticipant(ctx, m.from);
    if (!fromRun) return false;
    if (rootRunId(ctx, fromRun) === rootRunId(ctx, toRun)) return false;
    return !budgetAllowsMessage(ctx, fromRun);
  });
}

/** Why project policy holds a task's next message turn. */
export interface TurnHold { reason: string; plugin?: string }
export interface TurnDelivery { delivery: Delivery; hold?: TurnHold }

/** The task's executors that could run its next turn: the prior one first, then its routing rule's local headless executors. */
function turnCandidates(ctx: Ctx, t: TaskRecord, prior: string, selection: ProjectSelection | undefined): string[] {
  // The runner refuses an executor the repository's project policy forbids, so a turn never picks one.
  const allowed = (id: string) => !selection || selection.executors.includes(id);
  let s: Strategy;
  try { s = loadStrategy(ctx); } catch { return t.kind === "orchestrate" ? [] : [prior].filter(allowed); }
  // An orchestrator's turn runs only on the run's planner (P3, API-5b).
  if (t.kind === "orchestrate") return [turnPlanner(ctx, s, t)].filter(allowed);
  const planner = (id: string) => s.runners[id]?.agent === s.planner.agent && s.runners[id]?.account === s.planner.account;
  const others = executorsFor(t.kind ?? null, s).filter(id => id !== prior && s.runners[id]?.enabled !== false && !planner(id) && !!headlessTurnPath(turnRunner(ctx, id)));
  return [prior, ...new Set(others)].filter(allowed);
}

/** The repository's project executor selection, resolved as the runner resolves it; undefined when the project is unrestricted. */
async function turnSelection(ctx: Ctx, t: TaskRecord): Promise<{ repoKey: string; selection: ProjectSelection | undefined } | null> {
  let s: Strategy;
  try { s = loadStrategy(ctx); } catch { return null; }
  const repo = t.repo && !t.repo.identityUnverified ? t.repo : await resolvePolicyRepo(ctx, t.brief.repo);
  return { repoKey: repo.key, selection: projectSnapshot(ctx, s, repo.key).selection };
}

/** At queue commit: the project policy still allows the chosen executor, or the turn is admitted again. */
function revalidateSelection(ctx: Ctx, repoKey: string, executor: string): void {
  let s: Strategy;
  try { s = loadStrategy(ctx); } catch { return; }
  const selection = projectSnapshot(ctx, s, repoKey).selection;
  if (selection && !selection.executors.includes(executor)) throw new CoreError("conflict", "Project policy changed while the turn was admitted");
}

const policyHold = (e: CoreError): TurnHold => ({ reason: e.message, ...(e.hint?.startsWith("plugin ") ? { plugin: e.hint.slice(7) } : {}) });

/**
 * A continuation turn is a new attempt, so it passes the same project policy as one: the delegate decision for the task's
 * brief and executor, then the route decision over the executors that can run the turn. The prior executor resumes its session
 * while policy still admits it; otherwise the first admitted executor replays the thread. A veto, or no admitted executor, holds it.
 */
async function admitTurn(ctx: Ctx, t: TaskRecord, live = false): Promise<{ executor: string; guard: () => void } | TurnHold> {
  const prior = sessionAgent(t)!;
  const { applyPolicy } = await import("../plugins/policy");
  const context = () => { const x = readTask(ctx, t.id); return JSON.stringify(x && { executor: sessionAgent(x), state: x.state, attempts: x.attempts.length, kind: x.kind, repo: x.brief.repo, repoKey: x.repo?.key, identityUnverified: x.repo?.identityUnverified, worktree: turnWorktree(x) }); };
  const placement = t.placement?.mode ?? (t.placement?.requested === "current" || t.placement?.requested === "new" ? t.placement.requested : "auto");
  try {
    const delegate = await applyPolicy(ctx, "delegate", { goal: t.brief.goal, repo: t.brief.repo, kind: t.kind ?? null, requestedExecutor: prior, placement },
      { contextFingerprint: context, eligibleRunnerIds: [prior], allowedPlacements: [placement], validateDelegate: () => false, ...admissionLifetime(ctx) });
    // A repository identity that project policy cannot establish holds the turn rather than failing it in the runner.
    const project = await turnSelection(ctx, t).catch((e: unknown) => { if (e instanceof CoreError && e.code === "invalid_input") return { hold: { reason: e.message } }; throw e; });
    if (project && "hold" in project) return project.hold;
    // A live delivery types into the prior executor's running session, so only that executor can take it.
    const candidates = turnCandidates(ctx, t, prior, project?.selection);
    if (!candidates.length || (live && !candidates.includes(prior))) return { reason: `No executor that project policy allows for ${project?.repoKey ?? "this repository"} can run this task's next turn` };
    const route = await applyPolicy(ctx, "route", { taskId: t.id, candidates: live ? [prior] : candidates }, { contextFingerprint: context, ...admissionLifetime(ctx) });
    if (route.params.decision !== "route") throw new CoreError("invalid_input", "Invalid route policy receipt");
    const admitted = route.params.input.candidates;
    const executor = admitted.includes(prior) ? prior : admitted[0];
    if (!executor) {
      const plugins = [...new Set(Object.values(route.excludedBy))];
      return { reason: `No executor is admitted for this task's next turn${plugins.length ? ` (excluded by plugin ${plugins.join(", ")})` : ""}`, ...(plugins.length === 1 ? { plugin: plugins[0] } : {}) };
    }
    return { executor, guard: () => { delegate.revalidate(); route.revalidate(); if (project) revalidateSelection(ctx, project.repoKey, executor); } };
  } catch (e) {
    if (e instanceof CoreError && (e.code === "not_allowed" || e.code === "plugin_timeout")) return policyHold(e);
    throw e;
  }
}

/** Tell each sender of a held turn's messages why they wait, once per set of pending messages. */
export async function reportHold(ctx: Ctx, id: string, hold: TurnHold, spawn?: SpawnRunner): Promise<void> {
  const pending = store.pendingFor(ctx, `task:${id}`);
  const last = pending.at(-1);
  if (!last) return;
  const senders = [...new Set(pending.map(m => m.from).filter(f => f !== `task:${id}`))];
  if (senders.some(from => !store.byRequest(ctx, `task:${id}`, `held:${last.id}:${from}`)))
    appendActivity(ctx, { kind: "message", level: "warn", text: `Messages to task ${id} are held: ${hold.reason}`, taskId: id });
  const body = `Messages to task ${id} are held by project policy and stay pending: ${hold.reason}. They are delivered with the next message once policy admits a turn.`;
  for (const from of senders) await report(ctx, id, from, "[held]", body, `held:${last.id}:${from}`, spawn);
}

/**
 * Start the task's next message turn after fresh policy admission (ADR 0015), retrying when the policy context changed meanwhile.
 * A held turn leaves its messages pending, records why in the task's activity, and reports it to their senders unless quiet.
 * Policy that still changes on the third admission holds the turn too.
 */
export async function beginTurn(ctx: Ctx, id: string, spawn: SpawnRunner = defaultSpawn, o: TurnSource & { replay?: boolean; quiet?: boolean } = {}): Promise<TurnDelivery> {
  for (let attempt = 0; ; attempt++) {
    const t = readTask(ctx, id);
    const blocked = turnBlocked(ctx, t, o);
    if (blocked && blocked !== "live" || !t) return { delivery: blocked ?? "closed" };
    if (blocked === "live" && !sessionAgent(t)) return { delivery: "live_unavailable" };
    const admitted = await admitTurn(ctx, t, blocked === "live");
    if (!("executor" in admitted)) {
      if (!o.quiet) await reportHold(ctx, id, admitted, spawn);
      return { delivery: "held", hold: admitted };
    }
    let hold: TurnHold;
    try {
      if (blocked === "live") { admitted.guard(); return { delivery: "live" }; }
      return { delivery: startTurnIfIdle(ctx, id, spawn, { automatic: o.automatic, replay: o.replay, executor: admitted.executor, guard: admitted.guard }) };
    } catch (e) {
      if (!(e instanceof CoreError && e.code === "conflict")) throw e;
      if (attempt < 2) continue;
      // Policy kept changing under admission: the messages wait for the next send rather than failing it.
      hold = { reason: `Project policy changed while this task's next turn was admitted (${e.message})` };
    }
    if (!o.quiet) await reportHold(ctx, id, hold, spawn);
    return { delivery: "held", hold };
  }
}

/** A local interactive run whose terminal remains under pacer control. */
export const liveRun = (t: TaskRecord) => !!t.run && !t.run.host && !t.run.takeover && t.takeover?.state !== "driving" && existsSync(join(t.run.dir, "interactive.json"));

/** The last task in this task's chain of retries, or null when it was not retried. */
function lastRetry(ctx: Ctx, id: string): TaskRecord | null {
  const seen = new Set([id]);
  let last: TaskRecord | null = null;
  for (let next = readTask(ctx, id)?.retriedBy; next && !seen.has(next); next = last?.retriedBy) {
    seen.add(next);
    last = readTask(ctx, next);
  }
  return last;
}

/** A retry took the task's place. A task that was sent back or messaged since the retry, and so ran again, has it back once the retry ends. */
function replacedByRetry(ctx: Ctx, t: TaskRecord): boolean {
  if (!t.retriedBy) return false;
  if (["queued", "running"].includes(lastRetry(ctx, t.id)?.state ?? "")) return true;
  const retry = readTask(ctx, t.retriedBy);
  return !retry || (store.lastTurnStartedAt(ctx, t.id) ?? 0) <= retry.createdAt;
}

/** A retry replaced the task: its undelivered messages now wait for the retry. Returns the retry, or null when none takes them. */
export function moveMessagesToRetry(ctx: Ctx, id: string): string | null {
  const next = lastRetry(ctx, id);
  if (!next || isClosed(next)) return null;
  for (const m of store.moveUndelivered(ctx, id, next.id, rootOf(ctx, `task:${next.id}`))) void notifyMessage(ctx, m);
  return next.id;
}

export function deliver(ctx: Ctx, to: string, spawn?: SpawnRunner, o: TurnSource = {}): Promise<TurnDelivery> {
  const id = taskOf(to);
  if (!id) return Promise.resolve({ delivery: "pull" });
  const t = readTask(ctx, id);
  if (o.automatic && t?.retriedBy) {
    // Under the lock, so a turn that someone starts on this task meanwhile keeps its messages.
    let moved: { to: string | null } | undefined;
    try {
      moved = withTaskLock(ctx, id, () => {
        const now = readTask(ctx, id);
        if (!now || ["queued", "running"].includes(now.state) || !replacedByRetry(ctx, now)) return undefined;
        return { to: moveMessagesToRetry(ctx, id) };
      });
    } catch (e) {
      // Another change holds the task: the broker tries again.
      if (e instanceof CoreError && e.code === "conflict") return Promise.resolve({ delivery: "queued" });
      throw e;
    }
    if (moved) return moved.to ? deliver(ctx, `task:${moved.to}`, spawn, o) : Promise.resolve({ delivery: "closed" });
  }
  const blocked = turnBlocked(ctx, t, o);
  if (t && blocked !== "closed" && isPlannerTask(ctx, t)) return Promise.resolve({ delivery: "held", hold: { reason: PLANNER_HOLD } });
  if (blocked && blocked !== "live") return Promise.resolve({ delivery: blocked });
  return beginTurn(ctx, id, spawn, o);
}

const label = (p: string) => p === "human" ? "the user" : p === "broker" ? "pacer" : p.startsWith("external:") ? `planner ${p.slice(9)}` : `task ${p.slice(5)}`;

export function renderTurnPrompt(ctx: Ctx, task: TaskRecord, messages: Message[], o: { live?: boolean } = {}): string {
  // A planner is typed only its engine-created answers (`liveTick`), fenced as data.
  if (o.live && isPlannerTask(ctx, task)) {
    const nonce = randomBytes(8).toString("hex");
    return [
      dataPreamble(nonce),
      `The person answered questions you asked in this orchestrator turn of pacer task ${task.id}:`,
      ...messages.map(m => `--- data ${nonce} answer ---\n${m.body}\n--- end data ${nonce} ---`),
      "Continue the turn with the operations in your prompt.",
    ].join("\n\n");
  }
  const parent = parentOf(ctx, `task:${task.id}`) ?? "human";
  const blocks = messages.map(m => `--- ${m.kind} ${m.id} from ${label(m.from)} (${m.from}) ---\n${m.body}`);
  return [
    `You are continuing pacer task ${task.id} in the same workspace. New messages:`,
    ...blocks,
    "---",
    o.live ? `Your final response in this turn is sent to ${label(parent)} (${parent}) as your report.` : `Your final response in this turn is sent to ${label(parent)} (${parent}) as your report. This turn runs headless: do not run \`pacer report\`.`,
    `To message another participant or ask a question, run: pacer msg send --to <participant> "<text>" [--question]`,
    task.brief.commitWork ? "Commit your work on the current task branch before you finish; do not push or switch branches." : "Do not commit.",
  ].join("\n\n");
}

const REPLAY_BYTES = 64 * 1024;
/** For a fresh launch of a turn: the task's earlier thread, newest kept when it is long. */
export function renderReplayThread(ctx: Ctx, task: TaskRecord, current: Message[]): string {
  const skip = new Set(current.map(m => m.id));
  const blocks = store.thread(ctx, task.id, { limit: 1000 }).filter(m => !skip.has(m.id) && m.status !== "held")
    .map(m => `--- ${m.kind} ${m.id} from ${label(m.from)} (${m.from}) to ${label(m.to)} (${m.to}) ---\n${m.body}`);
  const kept: string[] = [];
  let bytes = 0;
  for (const b of blocks.reverse()) { bytes += Buffer.byteLength(b); if (bytes > REPLAY_BYTES) break; kept.unshift(b); }
  if (!kept.length) return "";
  return [`Your earlier session for this task is unavailable. The conversation so far${kept.length < blocks.length ? " (most recent part)" : ""}:`, ...kept].join("\n\n");
}

/** Called at launch: claim pending messages for this attempt. The turn was recorded when it started. */
export function claimTurnMessages(ctx: Ctx, task: TaskRecord): { turnId: string; messages: Message[] } | null {
  if (!task.pendingTurn) return null;
  const turnId = task.pendingTurn.id;
  const messages = store.claimPending(ctx, `task:${task.id}`, turnId);
  for (const m of messages) void notifyMessage(ctx, m);
  return { turnId, messages };
}

export async function report(ctx: Ctx, id: string, parent: string, head: string, body: string, requestId: string, spawn?: SpawnRunner): Promise<void> {
  const r = store.insertMessage(ctx, { taskId: id, rootId: rootOf(ctx, `task:${id}`), from: `task:${id}`, to: parent, kind: "report",
    body: `${head} ${readable(body).slice(-REPORT_BYTES)}`.trim(), replyTo: null, requestId });
  if (!r.duplicate) { void notifyMessage(ctx, r.message); await deliver(ctx, parent, spawn, { automatic: true }); }
}

/** An agent CLI's JSON error result (Claude's stream-json) as one readable line; other text is kept. */
function readable(text: string): string {
  return text.split("\n").map(line => {
    if (!/^\s*\{.*"type"\s*:\s*"result"/.test(line)) return line;
    try {
      const r = JSON.parse(line) as { is_error?: boolean; subtype?: string; errors?: unknown; result?: unknown };
      if (!r.is_error && !String(r.subtype ?? "").startsWith("error")) return typeof r.result === "string" ? r.result : line;
      const errors = Array.isArray(r.errors) ? r.errors.filter((e): e is string => typeof e === "string") : [];
      return `Agent error (${r.subtype ?? "error"}): ${errors.join("; ") || (typeof r.result === "string" ? r.result : "no details")}`;
    } catch { return line; }
  }).join("\n");
}

/** Who reads this task's run-end report: its origin. Work children report through dispatch.review; legacy tasks have no reader. */
export function reportReader(ctx: Ctx, t: TaskRecord): string | null {
  const work = getWork(ctx, t.id);
  if (work?.parentId) return null;
  return t.origin ?? null;
}

const REJECTED_RESUME = /No conversation found|error_during_execution/;
/** The turn's attempt resumed a native session and the agent CLI rejected it: a nonzero exit or a resume error in its output. */
function rejectedResume(t: TaskRecord): boolean {
  const attempt = t.attempts.at(-1);
  if (!attempt || !t.run || t.run.attempt !== t.attempts.length || t.run.turnResume === "replayed") return false;
  if (attempt.timedOut || attempt.limitHit || ["stopped", "needs_input", "limit"].includes(t.state)) return false;
  return attempt.exitCode !== 0 || REJECTED_RESUME.test(t.result?.report ?? "");
}

/** A report the agent itself sent, as opposed to a run-end report pacer wrote for an earlier run. */
export const agentReport = (m: Message) => m.kind === "report" && !/^(report|undelivered):/.test(m.requestId ?? "");

/**
 * After a run settles: report to the parent once per attempt, then deliver anything that arrived meanwhile.
 * A turn whose run never claimed its messages is not restarted; a rejected resume is retried once as a replay.
 */
export async function onRunEnded(ctx: Ctx, id: string, spawn?: SpawnRunner): Promise<void> {
  const t = readTask(ctx, id);
  if (!t || t.interactionMode === "conversation" || ["queued", "running"].includes(t.state)) return;
  // Called again for a run whose turn already ended: that call reported it.
  const ended = t.pendingTurn ? null : store.lastTurnEndedAt(ctx, id);
  if (ended !== null && ended >= (t.attempts.at(-1)?.endedAt ?? 0)) return;
  const turnId = t.pendingTurn?.id ?? `${id}#${t.attempts.length}`;
  const limited = t.state === "limit" || !!t.attempts.at(-1)?.limitHit;
  const parent = reportReader(ctx, t);
  // Messages a run never picked up wait for the next send instead of relaunching on their own.
  let restart = !limited && store.lastTurnOutcome(ctx, id) !== "undelivered";
  let turnMessages: Message[] = [];
  let rejected = false;
  if (t.pendingTurn) {
    turnMessages = store.claimedMessages(ctx, turnId);
    const claimed = turnMessages.length > 0;
    store.endTurn(ctx, turnId, claimed ? t.state : "undelivered", ctx.now);
    updateTask(ctx, id, x => { delete x.pendingTurn; });
    restart = !limited && claimed;
    if (limited) store.releaseTurn(ctx, turnId);
    else if (!claimed) {
      // The run ended before it picked up the messages: they stay pending, and the sender learns why.
      const why = (t.result?.report ?? "").trim().split("\n").filter(Boolean).slice(-5).join("\n");
      if (parent) await report(ctx, id, parent, `[not delivered] The run for task ${id} ended (${t.state}) before it received your messages; they are still pending.`, why ? `\n\n${why}` : "", `undelivered:${turnId}`, spawn);
      return;
    } else if (!t.pendingTurn.replay && rejectedResume(t)) {
      // A rejected resume (unknown session, missing history): put the messages back and replay the thread once.
      rejected = true;
      store.releaseTurn(ctx, turnId);
      if ((await beginTurn(ctx, id, spawn, { automatic: true, replay: true })).delivery === "turn_started") return;
      restart = false;
    }
  }
  const since = t.pendingTurn?.at ?? t.attempts[0]?.startedAt ?? t.createdAt;
  // Only a report the agent already sent replaces the run-end report; progress messages and questions do not.
  const reported = store.sentSince(ctx, `task:${id}`, since).some(m => m.to === parent && agentReport(m));
  if (!limited && t.state !== "needs_input") {
    const body = rejected ? `The agent could not resume its session, and a replay could not start; your messages are still pending.\n\n${t.result?.report ?? ""}`
      : t.result?.report ?? `Run ended: ${t.state}`;
    if (parent && !reported) await report(ctx, id, parent, `[${t.state}]`, body, `report:${turnId}`, spawn);
    // Senders other than the parent wait for a reply too, even when the task has no report reader (legacy tasks);
    // a report is never echoed back to the task that sent one.
    const others = new Set(turnMessages.filter(m => m.from !== parent && m.from !== `task:${id}` && m.from !== "broker" && m.kind !== "report").map(m => m.from));
    for (const to of others) await report(ctx, id, to, `[${t.state}]`, body, `report:${turnId}:${to}`, spawn);
  }
  if (restart) await deliver(ctx, `task:${id}`, spawn, { automatic: true });
}

export function assertOpen(ctx: Ctx, to: string): void {
  const id = taskOf(to);
  if (!id) return;
  const t = readTask(ctx, id);
  if (!t) throw new CoreError("not_found", `Unknown task ${id}`);
  if (isClosed(t)) throw new CoreError("conflict", `Task ${id} is closed for messages`, undefined, { reason: "msg_node_closed" });
  // A settled task's next turn resumes in its worktree; once cleanup removed it, the message could never be delivered.
  const wt = turnWorktree(t);
  if (wt && !["queued", "running"].includes(t.state) && t.interactionMode !== "conversation" && !getWork(ctx, id) && turnCapable(ctx, t) && !existsSync(wt)) {
    throw new CoreError("conflict", `Task ${id}'s worktree was cleaned up, so it cannot take another message turn`,
      "Start a new task, or retry this one to restore its worktree from its branch.", { reason: "msg_worktree_unavailable" });
  }

}
