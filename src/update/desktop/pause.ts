import { mkdirSync, readFileSync, renameSync, rmSync, statSync, writeFileSync, existsSync } from "node:fs";
import type { ProcessIdentity } from "./process-identity";
import type { NativeProcess } from "./native-os";
import { join } from "node:path";
import { z } from "zod";
import type { Ctx } from "../../types";
import type { Blocker } from "./types";

/**
 * Desktop updates never wait forever (docs/desktop-updates.md, "Updates never wait forever";
 * docs/decisions/2026-12-06-desktop-updates-never-wait-forever.md). Confirming the restart stops work:
 * - level 1 (at once): running tasks and open terminals are recorded and stopped, then retried or
 *   reopened once the update settles. Leases keep blocking until their processes exit; stored runs of
 *   paused or settled tasks, older attempts and Orca-bound work stop blocking;
 * - level 2 (after FORCE_AFTER_MS): nothing blocks any more.
 */
/** Confirming the restart is the consent to stop work, so there is no grace period. */
export const PAUSE_AFTER_MS = 0;
export const FORCE_AFTER_MS = 120_000;
/** How long a paused task may still be settling its stop before resume gives up on it. */
export const STOP_SETTLE_S = 300;
/** How long a failing resume is retried before the work is given up, with a log line. */
export const RESUME_GIVE_UP_S = 3600;
/** A refusal that waiting cannot change, such as a reached attempt limit. */
const permanent = (error: unknown) => ["not_allowed", "invalid_input", "unknown_task"].includes(String((error as { code?: unknown } | null)?.code));
export type WaitLevel = 0 | 1 | 2;
export function waitLevel(elapsedMs: number): WaitLevel {
  return elapsedMs >= FORCE_AFTER_MS ? 2 : elapsedMs >= PAUSE_AFTER_MS ? 1 : 0;
}

export const RESUME_NOTE = "This task was paused so the pacer desktop app could update. Continue where the previous attempt left off; its changes are still in the worktree.";

type PausedTask = { id: string; at: number };
const pausedSchema = z.object({ tasks: z.array(z.object({ id: z.string().min(1), at: z.number().finite() })).max(1000) });
/** Kept out of `desktop-updates/`: every JSON there is read as an update record (`desktopTransactionOpen`). */
const pausedFile = (ctx: Ctx) => join(ctx.pacerHome, "state", "desktop-update-paused.json");

function readPausedTasks(ctx: Ctx): PausedTask[] {
  try { return pausedSchema.parse(JSON.parse(readFileSync(pausedFile(ctx), "utf8"))).tasks; }
  catch { return []; }
}
export function readPaused(ctx: Ctx): string[] { return readPausedTasks(ctx).map(task => task.id); }
function writePaused(ctx: Ctx, tasks: PausedTask[]): void { writeList(pausedFile(ctx), ctx, tasks); }
function writeList<T extends { id: string }>(file: string, ctx: Ctx, tasks: T[]): void {
  if (!tasks.length) { rmSync(file, { force: true }); return; }
  const tmp = `${file}.${process.pid}.tmp`;
  mkdirSync(join(ctx.pacerHome, "state"), { recursive: true, mode: 0o700 });
  const unique = [...new Map(tasks.map(task => [task.id, task])).values()];
  writeFileSync(tmp, JSON.stringify({ tasks: unique }), { mode: 0o600 });
  renameSync(tmp, file);
}
export function hasPaused(ctx: Ctx): boolean { return existsSync(pausedFile(ctx)) || existsSync(terminalsFile(ctx)); }

/** A live terminal closed for an update. Only a login shell is reopened; an action's command is never run twice. */
export interface PausedTerminal { id: string; kind: "shell" | "action"; title: string; cwd: string; rev: number; at?: number }
export interface TerminalPauseDeps {
  live(ctx: Ctx): Promise<PausedTerminal[]>;
  close(ctx: Ctx, terminal: PausedTerminal): Promise<void>;
  reopen(ctx: Ctx, terminal: PausedTerminal): Promise<void>;
  log(message: string): void;
}
const terminalsSchema = z.object({ tasks: z.array(z.object({ id: z.string().min(1), kind: z.enum(["shell", "action"]), title: z.string(), cwd: z.string(), rev: z.number(), at: z.number().optional() })).max(1000) });
const terminalsFile = (ctx: Ctx) => join(ctx.pacerHome, "state", "desktop-update-terminals.json");
export function readPausedTerminals(ctx: Ctx): PausedTerminal[] {
  try { return terminalsSchema.parse(JSON.parse(readFileSync(terminalsFile(ctx), "utf8"))).tasks; }
  catch { return []; }
}
const message = (error: unknown) => error instanceof Error ? error.message : String(error);

/** Close every live terminal, each recorded first so its shell can be reopened after the update. */
export async function pauseTerminals(ctx: Ctx, deps: TerminalPauseDeps): Promise<string[]> {
  const closed: string[] = [];
  for (const terminal of await deps.live(ctx)) {
    const others = readPausedTerminals(ctx).filter(item => item.id !== terminal.id);
    if (terminal.kind === "shell") writeList(terminalsFile(ctx), ctx, [...others, { ...terminal, at: Date.now() / 1000 }]);
    try { await deps.close(ctx, terminal); closed.push(terminal.id); }
    catch (error) {
      if (terminal.kind === "shell") writeList(terminalsFile(ctx), ctx, others);
      deps.log(`pacer: could not close terminal ${terminal.id} for the desktop update: ${message(error)}`);
    }
  }
  if (closed.length) deps.log(`pacer: closed ${closed.length} terminal(s) for the desktop update`);
  return closed;
}

/** Reopen closed shells (idempotent per terminal). One that never closed is forgotten; a failure is retried on a later pass. */
export async function resumeTerminals(ctx: Ctx, deps: TerminalPauseDeps): Promise<string[]> {
  const reopened: string[] = [], recorded = readPausedTerminals(ctx);
  if (!recorded.length) return reopened;
  const live = new Set((await deps.live(ctx)).map(terminal => terminal.id));
  for (const terminal of recorded) {
    if (!live.has(terminal.id)) {
      try { await deps.reopen(ctx, terminal); reopened.push(terminal.id); }
      catch (error) {
        if (Date.now() / 1000 - (terminal.at ?? 0) < RESUME_GIVE_UP_S) continue;
        deps.log(`pacer: could not reopen terminal "${terminal.title}" in ${terminal.cwd} after the desktop update: ${message(error)}`);
      }
    }
    writeList(terminalsFile(ctx), ctx, readPausedTerminals(ctx).filter(item => item.id !== terminal.id));
  }
  return reopened;
}

export const defaultTerminalDeps: TerminalPauseDeps = {
  async live(ctx) {
    const { listTerminals } = await import("../../terminal/workspace");
    return (await listTerminals(ctx)).filter(t => t.live).map(({ id, kind, title, cwd, rev }) => ({ id, kind, title, cwd, rev }));
  },
  async close(ctx, t) { await (await import("../../terminal/workspace")).closeTerminal(ctx, t.id, t.rev); },
  async reopen(ctx, t) { await (await import("../../terminal/workspace")).createTerminal(ctx, { requestId: `reopen-after-update-${t.id}-${Math.floor(Date.now() / 60_000)}`, kind: "shell", title: t.title, cwd: t.cwd }); },
  log(line) { console.error(line); },
};

/** While an update stops work, nothing queued may start. Refreshed every tick and ignored once stale, so a crash frees the queue. */
const STOPPING_FRESH_MS = 15_000;
const stoppingFile = (ctx: Ctx) => join(ctx.pacerHome, "state", "desktop-update-stopping");
export function markStopping(ctx: Ctx): void { mkdirSync(join(ctx.pacerHome, "state"), { recursive: true, mode: 0o700 }); writeFileSync(stoppingFile(ctx), "", { mode: 0o600 }); }
export function clearStopping(ctx: Ctx): void { rmSync(stoppingFile(ctx), { force: true }); }
export function stoppingForUpdate(ctx: Ctx): boolean {
  try { return Math.abs(Date.now() - statSync(stoppingFile(ctx)).mtimeMs) < STOPPING_FRESH_MS; } catch { return false; }
}

/**
 * Programs running from the app bundle that the update itself does not stop: agent sessions, and CLI
 * clients such as `pacer mcp`. Left running, their files are deleted under them, and a process without
 * a file makes the native process inventory, and so every later update, fail. `keep` are the
 * desktop and the service; what the service started ends with it unless it was enrolled as work.
 */
export function bundleStrays(processes: readonly NativeProcess[], appPath: string, keep: readonly ProcessIdentity[], enrolled: readonly ProcessIdentity[], own: number): ProcessIdentity[] {
  const same = (a: ProcessIdentity, b: ProcessIdentity) => a.pid === b.pid && a.birth === b.birth && a.bootId === b.bootId;
  const byPid = new Map(processes.map(p => [p.process.pid, p]));
  const kept = (p: NativeProcess) => p.process.pid === own || keep.some(k => same(k, p.process));
  const underKept = (p: NativeProcess) => {
    for (let at: NativeProcess | undefined = p, n = 0; at && n < 64; at = byPid.get(at.parentPid), n++) if (kept(at)) return true;
    return false;
  };
  // A pacer program whose file is already gone was left behind by an earlier update.
  const ofBundle = (p: NativeProcess) => p.executable === null ? /^pacer(-core)?$/.test(p.name) : p.executable.startsWith(`${appPath}/`);
  return processes.filter(p => ofBundle(p) && !kept(p)
    && (enrolled.some(e => same(e, p.process)) || !underKept(p))).map(p => p.process);
}

export interface PauseDeps {
  /** Current state of a stored task, or null when there is no such task. */
  state(ctx: Ctx, id: string): string | null;
  /** The attempt number of the task's current run, or null. */
  currentAttempt(ctx: Ctx, id: string): number | null;
  /** Every task that stopping `id` also stops (managed children); defaults to none. */
  related?(ctx: Ctx, id: string): string[] | Promise<string[]>;
  /** True when the task must not be resumed: already retried, dismissed or archived. */
  superseded?(ctx: Ctx, id: string): boolean | Promise<boolean>;
  /** True while a stopped task's processes are still exiting. */
  exiting?(ctx: Ctx, id: string): boolean | Promise<boolean>;
  stop(ctx: Ctx, id: string): void | Promise<void>;
  resume(ctx: Ctx, id: string): Promise<void>;
  log(message: string): void;
  now(): number;
}

const ACTIVE = new Set(["running", "queued", "needs_input"]);

/** A run blocker `task/attempt`, split; null for other blockers. */
function runOf(blocker: Blocker): { task: string; attempt: number } | null {
  if (blocker.kind !== "session") return null;
  const match = /^(t-[\w-]+)\/(\d+)$/.exec(blocker.id);
  return match ? { task: match[1]!, attempt: Number(match[2]) } : null;
}

/** The task to pause for a blocker: a task lease or record, or a run of the task's current attempt. */
export function blockerTask(ctx: Ctx, blocker: Blocker, deps: Pick<PauseDeps, "currentAttempt">): string | null {
  if (blocker.kind === "task") return blocker.id;
  const run = runOf(blocker);
  return run && deps.currentAttempt(ctx, run.task) === run.attempt ? run.task : null;
}

/** Stop every active task behind `blockers`, recording it first so a stopped task is never lost. Returns the paused ids. */
export async function pauseForUpdate(ctx: Ctx, blockers: readonly Blocker[], deps: PauseDeps): Promise<string[]> {
  const recorded = readPausedTasks(ctx), known = new Set(recorded.map(task => task.id));
  const targets = [...new Set(blockers.map(blocker => blockerTask(ctx, blocker, deps)).filter((id): id is string => !!id))]
    .filter(id => !known.has(id) && ACTIVE.has(deps.state(ctx, id) ?? ""));
  if (!targets.length) return [];
  // Parents come first, so a later resume reaches them before the children that depend on them.
  const all = new Set(targets);
  for (const id of targets) for (const child of await deps.related?.(ctx, id) ?? []) if (!known.has(child) && ACTIVE.has(deps.state(ctx, child) ?? "")) all.add(child);
  writePaused(ctx, [...recorded, ...[...all].map(id => ({ id, at: deps.now() }))]);
  const paused: string[] = [], failed = new Set<string>();
  for (const id of targets) {
    try { await deps.stop(ctx, id); paused.push(id); }
    catch (error) { failed.add(id); deps.log(`pacer: could not pause ${id} for the desktop update: ${error instanceof Error ? error.message : String(error)}`); }
  }
  if (failed.size) writePaused(ctx, readPausedTasks(ctx).filter(task => !failed.has(task.id)));
  if (paused.length) deps.log(`pacer: paused ${paused.length} task(s) for the desktop update: ${paused.join(", ")}`);
  return paused;
}

/**
 * Stored records that stop blocking: at level 1 a record or run of a paused task, a run of a
 * settled task (its executor ended without a completion receipt) and a run of an older attempt;
 * at level 2 everything. Leases are not judged here (see `reserveIdle`).
 */
export function ignorableBlocker(ctx: Ctx, blocker: Blocker, level: WaitLevel, deps: Pick<PauseDeps, "state" | "currentAttempt">): boolean {
  if (level >= 2) return true;
  if (level < 1) return false;
  if (blocker.kind === "task") return readPaused(ctx).includes(blocker.id);
  const run = runOf(blocker);
  if (!run) return false;
  if (readPaused(ctx).includes(run.task)) return true;
  const state = deps.state(ctx, run.task);
  return state === null || !ACTIVE.has(state) || deps.currentAttempt(ctx, run.task) !== run.attempt;
}

/**
 * Resume paused tasks once no update is in flight. A stopped task is retried once; a task still
 * settling its stop stays recorded for a later pass; anything else (restarted by the user, settled
 * another way) is dropped. The record shrinks after each task, so a crash loses no pending id.
 */
export async function resumePaused(ctx: Ctx, deps: PauseDeps): Promise<string[]> {
  const resumed: string[] = [];
  for (const task of readPausedTasks(ctx)) {
    const state = deps.state(ctx, task.id);
    if (state && ACTIVE.has(state) && deps.now() - task.at < STOP_SETTLE_S) continue; // stop still settling
    if (state === "stopped" && !await deps.superseded?.(ctx, task.id)) {
      if (await deps.exiting?.(ctx, task.id)) { // a second agent must never join the worktree
        if (deps.now() - task.at < RESUME_GIVE_UP_S) continue;
        deps.log(`pacer: did not resume ${task.id} after the desktop update: its previous process never exited`);
        writePaused(ctx, readPausedTasks(ctx).filter(item => item.id !== task.id));
        continue;
      }
      try { await deps.resume(ctx, task.id); resumed.push(task.id); }
      catch (error) {
        if (!permanent(error) && deps.now() - task.at < RESUME_GIVE_UP_S) continue; // retried on a later pass
        deps.log(`pacer: could not resume ${task.id} after the desktop update: ${message(error)}`);
      }
    }
    writePaused(ctx, readPausedTasks(ctx).filter(item => item.id !== task.id));
  }
  if (resumed.length) deps.log(`pacer: resumed ${resumed.length} task(s) paused for the desktop update: ${resumed.join(", ")}`);
  return resumed;
}

function storedTask(ctx: Ctx, id: string): { state?: unknown; run?: { attempt?: unknown } | null } | null {
  try { return JSON.parse(readFileSync(join(ctx.pacerHome, "tasks", `${id}.json`), "utf8")); }
  catch { return null; }
}

/** Production wiring, loaded lazily so the desktop update module keeps no static task-engine dependency. */
export const defaultPauseDeps: PauseDeps = {
  state(ctx, id) { const state = storedTask(ctx, id)?.state; return typeof state === "string" ? state : null; },
  currentAttempt(ctx, id) { const attempt = storedTask(ctx, id)?.run?.attempt; return typeof attempt === "number" ? attempt : null; },
  async related(ctx, id) {
    const [{ getWork }, { scopedWorkTree }] = await Promise.all([import("../../dispatch/work"), import("../../core/work")]);
    return getWork(ctx, id) ? scopedWorkTree(ctx, id).nodes.map(node => node.taskId).filter(child => child !== id) : [];
  },
  async superseded(ctx, id) {
    const task = (await import("../../tasks/store")).readTask(ctx, id);
    return !task || !!task.retriedBy || !!task.dismissed || !!task.archived;
  },
  async exiting(ctx, id) {
    const [{ readTask }, { pidAlive }] = await Promise.all([import("../../tasks/store"), import("../../link/pid")]);
    const task = readTask(ctx, id);
    return !!task && (!!task.stopPending || [task.runnerPid, task.childPid].some(pid => !!pid && pidAlive(pid)));
  },
  async stop(ctx, id) {
    const [{ getWork }, { stopWork }, core] = await Promise.all([import("../../dispatch/work"), import("../../core/work"), import("../../core")]);
    if (getWork(ctx, id)) stopWork(ctx, id); else core.tasks.stop(ctx, id);
  },
  async resume(ctx, id) {
    const [{ getWork }, { retryWork }, core, { readTask }] = await Promise.all([import("../../dispatch/work"), import("../../core/work"), import("../../core"), import("../../tasks/store")]);
    const task = readTask(ctx, id);
    if (!task) return;
    if (task.kind === "orchestrate") return; // the workflow engine starts its next turn itself
    if (getWork(ctx, id)) await retryWork(ctx, id, { expectRev: task.rev, requestId: `resume-after-update-${id}-${task.rev}`, feedback: RESUME_NOTE });
    else await core.tasks.retry(ctx, id, { expectRev: task.rev, feedback: RESUME_NOTE }, { delegate: (c, input) => core.tasks.delegate(c, input) });
  },
  log(message) { console.error(message); },
  now: () => Date.now() / 1000,
};
