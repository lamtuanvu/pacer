import { existsSync, mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { z } from "zod";
import type { Ctx } from "../../types";
import type { Blocker } from "./types";

/**
 * Desktop updates never wait forever (see docs/desktop-updates.md, "Updates never wait forever").
 * Survivors keep running through the swap. Work that cannot survive gets a grace period, then:
 * - level 1 (after PAUSE_AFTER_MS): running tasks are paused (stopped and recorded here), then
 *   resumed by retry with a note once the update settles; Orca-bound work and stored records of
 *   paused or settled tasks stop blocking;
 * - level 2 (after FORCE_AFTER_MS): nothing blocks any more.
 */
export const PAUSE_AFTER_MS = 120_000;
export const FORCE_AFTER_MS = 600_000;
export type WaitLevel = 0 | 1 | 2;
export function waitLevel(elapsedMs: number): WaitLevel {
  return elapsedMs >= FORCE_AFTER_MS ? 2 : elapsedMs >= PAUSE_AFTER_MS ? 1 : 0;
}

export const RESUME_NOTE = "This task was paused so the pacer desktop app could update. Continue where the previous attempt left off; its changes are still in the worktree.";

const pausedSchema = z.object({ tasks: z.array(z.string().min(1)).max(1000) });
const pausedFile = (ctx: Ctx) => join(ctx.pacerHome, "desktop-updates", "paused-tasks.json");

export function readPaused(ctx: Ctx): string[] {
  try { return pausedSchema.parse(JSON.parse(readFileSync(pausedFile(ctx), "utf8"))).tasks; }
  catch { return []; }
}
function writePaused(ctx: Ctx, tasks: string[]): void {
  const file = pausedFile(ctx), tmp = `${file}.${process.pid}.tmp`;
  mkdirSync(join(ctx.pacerHome, "desktop-updates"), { recursive: true, mode: 0o700 });
  writeFileSync(tmp, JSON.stringify({ tasks: [...new Set(tasks)] }), { mode: 0o600 });
  renameSync(tmp, file);
}
export function hasPaused(ctx: Ctx): boolean { return existsSync(pausedFile(ctx)); }

/** The task a blocker stands for: a task lease or record, or a run dir `task/attempt`. */
export function blockerTask(blocker: Blocker): string | null {
  if (blocker.kind === "task") return blocker.id;
  if (blocker.kind === "session" && /^t-[\w-]+\/\d+$/.test(blocker.id)) return blocker.id.split("/")[0]!;
  return null;
}

export interface PauseDeps {
  /** Current state of a stored task, or null when there is no such task. */
  state(ctx: Ctx, id: string): string | null;
  stop(ctx: Ctx, id: string): void | Promise<void>;
  resume(ctx: Ctx, id: string): Promise<void>;
  log(message: string): void;
}

const ACTIVE = new Set(["running", "queued", "needs_input"]);

/** Stop every active task behind `blockers` and remember it for resume. Returns the paused ids. */
export async function pauseForUpdate(ctx: Ctx, blockers: readonly Blocker[], deps: PauseDeps): Promise<string[]> {
  const paused = new Set(readPaused(ctx)), now: string[] = [];
  for (const id of new Set(blockers.map(blockerTask).filter((id): id is string => !!id))) {
    if (paused.has(id) || !ACTIVE.has(deps.state(ctx, id) ?? "")) continue;
    try { await deps.stop(ctx, id); paused.add(id); now.push(id); }
    catch (error) { deps.log(`pacer: could not pause ${id} for the desktop update: ${error instanceof Error ? error.message : String(error)}`); }
  }
  if (now.length) { writePaused(ctx, [...paused]); deps.log(`pacer: paused ${now.length} task(s) for the desktop update: ${now.join(", ")}`); }
  return now;
}

/**
 * At level 1 a record or lease stops blocking when its task is paused for this update, or a stored
 * run when its task already settled (its executor ended without a completion receipt). Orca-bound
 * work is handled by `reserveIdle` itself. At level 2 nothing blocks.
 */
export function ignorableBlocker(ctx: Ctx, blocker: Blocker, level: WaitLevel, deps: Pick<PauseDeps, "state">): boolean {
  if (level >= 2) return true;
  if (level < 1) return false;
  const task = blockerTask(blocker);
  if (!task) return false;
  if (readPaused(ctx).includes(task)) return true;
  if (blocker.kind !== "session") return false;
  const state = deps.state(ctx, task);
  return state === null || !ACTIVE.has(state);
}

/** Resume paused tasks once no update is in flight. Each task is attempted once; failures are logged. */
export async function resumePaused(ctx: Ctx, deps: PauseDeps): Promise<string[]> {
  const tasks = readPaused(ctx);
  rmSync(pausedFile(ctx), { force: true });
  const resumed: string[] = [];
  for (const id of tasks) {
    if (deps.state(ctx, id) !== "stopped") continue;
    try { await deps.resume(ctx, id); resumed.push(id); }
    catch (error) { deps.log(`pacer: could not resume ${id} after the desktop update: ${error instanceof Error ? error.message : String(error)}`); }
  }
  if (resumed.length) deps.log(`pacer: resumed ${resumed.length} task(s) paused for the desktop update: ${resumed.join(", ")}`);
  return resumed;
}

/** Production wiring, loaded lazily so the desktop update module keeps no static task-engine dependency. */
export const defaultPauseDeps: PauseDeps = {
  state(ctx, id) {
    try {
      const raw = JSON.parse(readFileSync(join(ctx.pacerHome, "tasks", `${id}.json`), "utf8")) as { state?: unknown };
      return typeof raw.state === "string" ? raw.state : null;
    } catch { return null; }
  },
  async stop(ctx, id) {
    const [{ getWork }, { stopWork }, core] = await Promise.all([import("../../dispatch/work"), import("../../core/work"), import("../../core")]);
    if (getWork(ctx, id)) stopWork(ctx, id); else core.tasks.stop(ctx, id);
  },
  async resume(ctx, id) {
    const [{ getWork }, { retryWork }, core, { readTask }] = await Promise.all([import("../../dispatch/work"), import("../../core/work"), import("../../core"), import("../../tasks/store")]);
    const task = readTask(ctx, id);
    if (!task) return;
    if (getWork(ctx, id)) await retryWork(ctx, id, { expectRev: task.rev, requestId: `resume-after-update-${id}-${task.rev}`, feedback: RESUME_NOTE });
    else await core.tasks.retry(ctx, id, { expectRev: task.rev, feedback: RESUME_NOTE }, { delegate: (c, input) => core.tasks.delegate(c, input) });
  },
  log(message) { console.error(message); },
};
