import { existsSync, readFileSync, rmSync, statSync } from "node:fs";
import { join } from "node:path";
import { parseRunnerId } from "../config/runner-id";
import { loadStrategy } from "../config/strategy";
import { headlessTurnPath } from "../exec/launch";
import { readJson, writeJsonAtomic } from "../fsutil";
import { pidAlive } from "../link/pid";
import { readRun, stopRun } from "../supervisor/run";
import { ownProcessIdentity, processIdentity, sameProcess, signalSameProcess, type ProcessIdentity } from "../update/desktop/process-identity";
import { listTasksWhere, readTask, updateTask, withTaskLock } from "./store";
import type { TaskRecord } from "./types";
import type { Ctx } from "../types";

/**
 * Pause, update, resume (ADR 0034 decision 7). A pause marks the task and stops its agent; the task stays running
 * with its run and agent session. The next service (or the same one, once the hold ends) continues the same attempt
 * with the agent's own session resume.
 */
export const RESUME_NOTE = "pacer was updated; continue where you left off";
/** Resumes after a crash, per attempt, before the attempt fails. Deliberate pauses do not count. */
export const MAX_RESUMES = 2;
export const PAUSE_WAIT_DEFAULT_S = 10;
export const PAUSE_WAIT_MAX_S = 30;
/** How long a pause holds resumes in the pausing service when neither `work.resume` nor a new service comes. */
export const PAUSE_HOLD_S = 300;

// ---------------------------------------------------------------------------------------------------------------
// The hold: while the service that paused work is still the one running, it must not resume that work itself.

interface PauseRecord { identity: ProcessIdentity; at: number; deadline: number }
const recordPath = (ctx: Ctx) => join(ctx.pacerHome, "state", "work-pause.json");

function readRecord(ctx: Ctx): PauseRecord | null {
  const value = readJson<PauseRecord>(recordPath(ctx));
  const id = value?.identity;
  if (!value || typeof value.deadline !== "number" || typeof value.at !== "number" || !id ||
    typeof id.pid !== "number" || typeof id.bootId !== "string" || typeof id.birth !== "string") return null;
  return value;
}

/** Record that this process paused work, so no supervisor resumes it until this process ends or the deadline passes. */
export function writePauseHold(ctx: Ctx, holdS = PAUSE_HOLD_S): boolean {
  const identity = ownProcessIdentity();
  if (!identity) return false;
  const now = Date.now() / 1000;
  writeJsonAtomic(recordPath(ctx), { identity, at: now, deadline: now + holdS } satisfies PauseRecord);
  return true;
}

export function clearPauseHold(ctx: Ctx): boolean {
  const existed = existsSync(recordPath(ctx));
  rmSync(recordPath(ctx), { force: true });
  return existed;
}

/**
 * True while paused work must stay paused: a hold exists, its deadline has not passed and the process that wrote it
 * (the pausing service) is still running. Any process can ask, including a CLI that supervises one task.
 */
export function pauseHeld(ctx: Ctx, now = Date.now() / 1000): boolean {
  const record = readRecord(ctx);
  if (!record) return false;
  if (now >= record.deadline) { clearPauseHold(ctx); return false; }
  const own = ownProcessIdentity();
  if (own && sameProcess(own, record.identity)) return true;
  return sameProcess(processIdentity(record.identity.pid), record.identity);
}

/** At service start: a hold written by another process (the service before an update) no longer applies. */
export function releaseForeignHold(ctx: Ctx): void {
  const record = readRecord(ctx);
  if (record && !sameProcess(ownProcessIdentity(), record.identity)) clearPauseHold(ctx);
}

// ---------------------------------------------------------------------------------------------------------------

/** True while the task's current attempt waits for a resume: marked, not yet recorded, no resumed agent started. */
export function pausedForUpdate(t: Pick<TaskRecord, "pausedForUpdate" | "state" | "run" | "attempts">): boolean {
  const m = t.pausedForUpdate;
  return !!m && m.resumedAt === undefined && t.state === "running" && !!t.run && m.attempt === t.run.attempt &&
    t.attempts.length < m.attempt;
}

/** A pause from `work.pause`, as opposed to a resume the sweep requested after a crash. */
export function deliberatelyPaused(t: TaskRecord): boolean {
  return pausedForUpdate(t) && !t.pausedForUpdate!.crash;
}

/**
 * Work that pause and resume handle: a local task attempt. Workflow roots have no process; an orchestrator turn
 * resumes its stored session on the workflow's next turn; a conversation and a human takeover belong to a person.
 */
function eligible(t: TaskRecord): boolean {
  return t.state === "running" && !!t.run && !t.run.host && t.run.attempt > t.attempts.length &&
    t.kind !== "workflow-root" && t.kind !== "orchestrate" && t.interactionMode !== "conversation" &&
    !t.run.takeover && !t.stopPending && t.handover?.state !== "handed-over";
}

/** Seconds since the epoch when a process started, from its identity, or null when the platform does not say. */
function birthEpoch(identity: ProcessIdentity): number | null {
  if (process.platform === "darwin") { const s = Number(identity.birth.split(":")[0]); return Number.isFinite(s) ? s : null; }
  if (process.platform === "linux") {
    try {
      const btime = Number(/^btime (\d+)$/m.exec(readFileSync("/proc/stat", "utf8"))?.[1]);
      const ticks = Number(identity.birth);
      return Number.isFinite(btime) && Number.isFinite(ticks) ? btime + ticks / 100 : null;
    } catch { return null; }
  }
  return null;
}

/**
 * The run's agent process, when it is still this run's: the pid the wrapper recorded in `child`, alive, and started
 * before that file was written. After a reboot or pid reuse the pid belongs to a younger, unrelated process.
 */
export function runChild(dir: string): ProcessIdentity | null {
  let pid: number, written: number;
  try {
    const file = join(dir, "child");
    pid = Number(readFileSync(file, "utf8").trim());
    written = statSync(file).mtimeMs / 1000;
  } catch { return null; }
  if (!Number.isSafeInteger(pid) || pid <= 1 || !pidAlive(pid)) return null;
  const identity = processIdentity(pid);
  // Alive without a readable identity: cannot be told apart, so it counts as the agent (never start a second one).
  if (!identity) return { pid, bootId: "", birth: "" };
  const born = birthEpoch(identity);
  return born === null || born <= written + 5 ? identity : null;
}

/** No agent of this run is alive: neither its wrapper nor the agent the wrapper started. */
export function runAgentGone(dir: string): boolean {
  return !readRun(dir).alive && !runChild(dir);
}

export interface PauseResult { paused: string[]; still_running: string[] }

const runnerAlive = (t: TaskRecord | null) => !!t?.runnerPid && pidAlive(t.runnerPid);

/**
 * Hold resumes in this service, then mark every local running attempt that has a live agent and stop that agent,
 * without recording a stop. A task counts as paused only once its agent is gone and no runner is left that could be
 * preparing a launch; anything else within `waitS` is reported in `still_running`. Idempotent.
 */
export async function pauseRunningWork(ctx: Ctx, waitS = PAUSE_WAIT_DEFAULT_S, holdS = PAUSE_HOLD_S): Promise<PauseResult> {
  // First, so no sweep starts a resume once the marks below exist.
  writePauseHold(ctx, Math.max(holdS, waitS + 60));
  const deadline = Date.now() + waitS * 1000;
  const candidates: { id: string; dir: string }[] = [];
  for (const t of listTasksWhere(ctx, { states: ["running"] })) {
    if (!eligible(t)) continue;
    const dir = t.run!.dir;
    const live = !runAgentGone(dir);
    if (!live && !pausedForUpdate(t)) continue;
    const marked = withTaskLock(ctx, t.id, () => {
      const latest = readTask(ctx, t.id);
      if (!latest || !eligible(latest) || latest.run!.dir !== dir) return false;
      updateTask(ctx, t.id, x => {
        const attempt = x.run!.attempt, prior = x.pausedForUpdate?.attempt === attempt ? x.pausedForUpdate.resumes : 0;
        x.pausedForUpdate = { at: Date.now() / 1000, attempt, resumes: prior };
      });
      return true;
    });
    if (marked) candidates.push({ id: t.id, dir });
  }
  await Promise.all(candidates.map(async ({ dir }) => {
    // stopRun checks the wrapper's command line before it signals, so a reused pid is never signalled.
    if (readRun(dir).alive) await stopRun(dir, { graceMs: waitS * 1000 }).catch(() => undefined);
    const orphan = runChild(dir);
    if (orphan?.birth && signalSameProcess(orphan, "SIGTERM")) {
      while (Date.now() < deadline && runChild(dir)) await Bun.sleep(50);
      const left = runChild(dir);
      if (left?.birth) signalSameProcess(left, "SIGKILL");
    }
  }));
  const settled = (id: string, dir: string) => runAgentGone(dir) && !runnerAlive(readTask(ctx, id));
  // The runner that supervised a stopped agent leaves on its own; give it the rest of the wait.
  while (Date.now() < deadline && candidates.some(c => !settled(c.id, c.dir))) await Bun.sleep(50);
  const paused: string[] = [], stillRunning: string[] = [];
  for (const c of candidates) (settled(c.id, c.dir) ? paused : stillRunning).push(c.id);
  return { paused, still_running: stillRunning };
}

/** Whether pacer can continue this run's agent session in a new process: the agent resumes natively and the run recorded it. */
export function sessionResumable(ctx: Ctx, t: TaskRecord): boolean {
  const run = t.run;
  if (!run?.agentSession || run.host) return false;
  let via: "opencode" | null = null;
  try { via = loadStrategy(ctx).providers[run.executor]?.via ?? null; } catch { /* no strategy: by executor id alone */ }
  const cfg = { id: run.executor, via };
  const interactive = run.session === "interactive" || existsSync(join(run.dir, "interactive.json"));
  if (!interactive) return headlessTurnPath(cfg) === "resume";
  const agent = cfg.via === "opencode" ? "opencode" : parseRunnerId(run.executor)?.agent ?? run.executor;
  return ["codex", "claude-code", "grok", "cursor", "opencode"].includes(agent);
}

export type ResumePlan = "hold" | "wait" | "resume" | "retry" | "exhausted";

/**
 * What the sweep does with a running task whose runner is dead, given its run's wrapper liveness:
 * - "hold": deliberately paused while the pausing service still holds the pause; touch nothing;
 * - "wait": paused, and its agent outlived its wrapper; touch nothing until it is gone;
 * - "resume": continue the same attempt in the same session (paused, or a crash that left no exit record);
 * - "retry": paused, but the agent cannot resume a session, so the existing retry path runs it again once;
 * - "exhausted": crash resumes of this attempt reached MAX_RESUMES; the attempt fails;
 * - null: not this mechanism's, including a crash whose agent may still be alive (relaunch reattaches to it)
 *   and a crashed run that recorded its exit (relaunch records that real outcome).
 */
export function resumePlan(ctx: Ctx, t: TaskRecord, liveness: { alive: boolean; exit: number | null }): ResumePlan | null {
  if (!eligible(t)) return null;
  const paused = pausedForUpdate(t), deliberate = deliberatelyPaused(t);
  if (deliberate && pauseHeld(ctx)) return "hold";
  // A live wrapper is reattached by relaunch(); an agent that outlived its wrapper is waited for, never resumed over.
  if (liveness.alive) return null;
  if (runChild(t.run!.dir)) return paused ? "wait" : null;
  const run = t.run!, m = t.pausedForUpdate?.attempt === run.attempt ? t.pausedForUpdate : undefined;
  if (!paused && (liveness.exit !== null || !run.agentSession)) return null;
  if (!sessionResumable(ctx, t)) return deliberate ? "retry" : null;
  return !deliberate && (m?.resumes ?? 0) >= MAX_RESUMES ? "exhausted" : "resume";
}
