import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { parseRunnerId } from "../config/runner-id";
import { loadStrategy } from "../config/strategy";
import { headlessTurnPath } from "../exec/launch";
import { pidAlive } from "../link/pid";
import { readRun, stopRun } from "../supervisor/run";
import { listTasksWhere, readTask, updateTask, withTaskLock } from "./store";
import type { TaskRecord } from "./types";
import type { Ctx } from "../types";

/**
 * Pause, update, resume (ADR 0034 decision 7). A pause marks the task and stops its agent; the task stays running
 * with its run and agent session. The next runner continues the same attempt with the agent's own session resume.
 */
export const RESUME_NOTE = "pacer was updated; continue where you left off";
/** Session resumes of one attempt before a dead run fails as it did before this mechanism. */
export const MAX_RESUMES = 2;
export const PAUSE_WAIT_DEFAULT_S = 10;
export const PAUSE_WAIT_MAX_S = 30;

/** True while the task's current attempt is paused and no resumed agent has started for it. */
export function pausedForUpdate(t: Pick<TaskRecord, "pausedForUpdate" | "state" | "run" | "attempts">): boolean {
  const m = t.pausedForUpdate;
  return !!m && m.resumedAt === undefined && t.state === "running" && !!t.run && m.attempt === t.run.attempt &&
    t.attempts.length < m.attempt;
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

/** The agent's own process, recorded beside its wrapper, can outlive a wrapper that was killed. */
function childAlive(dir: string): boolean {
  try {
    const pid = Number(readFileSync(join(dir, "child"), "utf8").trim());
    return Number.isSafeInteger(pid) && pid > 1 && pidAlive(pid);
  } catch { return false; }
}

export interface PauseResult { paused: string[]; still_running: string[] }

/**
 * Mark every local running attempt that has a live agent and stop that agent, without recording a stop.
 * Waits up to `waitS` for the agents to exit; any still alive then is killed and reported in `still_running`.
 * Idempotent: a task already paused whose agent is gone is reported as paused again.
 */
export async function pauseRunningWork(ctx: Ctx, waitS = PAUSE_WAIT_DEFAULT_S): Promise<PauseResult> {
  const targets: { id: string; dir: string }[] = [], already: string[] = [];
  for (const t of listTasksWhere(ctx, { states: ["running"] })) {
    if (!eligible(t)) continue;
    const dir = t.run!.dir;
    if (!readRun(dir).alive) { if (pausedForUpdate(t)) already.push(t.id); continue; }
    const marked = withTaskLock(ctx, t.id, () => {
      const latest = readTask(ctx, t.id);
      if (!latest || !eligible(latest) || latest.run!.dir !== dir) return false;
      updateTask(ctx, t.id, x => {
        const attempt = x.run!.attempt, prior = x.pausedForUpdate?.attempt === attempt ? x.pausedForUpdate.resumes : 0;
        x.pausedForUpdate = { at: Date.now() / 1000, attempt, resumes: prior };
      });
      return true;
    });
    if (marked) targets.push({ id: t.id, dir });
  }
  // stopRun checks the wrapper's command line before it signals, so a reused pid is never signalled.
  await Promise.all(targets.map(t => stopRun(t.dir, { graceMs: waitS * 1000 }).catch(() => undefined)));
  const paused = [...already], stillRunning: string[] = [];
  for (const t of targets) (readRun(t.dir).alive || childAlive(t.dir) ? stillRunning : paused).push(t.id);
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

export type ResumePlan = "resume" | "retry" | "exhausted";

/**
 * What the sweep does with a running task whose runner is dead, given its run's liveness:
 * - "resume": continue the same attempt in the same session (paused, or a crash that left no exit record);
 * - "retry": paused, but the agent cannot resume a session, so the existing retry path runs it again once;
 * - "exhausted": the attempt was resumed MAX_RESUMES times already; it fails as a dead run did before;
 * - null: not this mechanism's, including any run whose agent may still be alive (relaunch reattaches to it)
 *   and a crashed run that recorded its exit (relaunch records that real outcome).
 */
export function resumePlan(ctx: Ctx, t: TaskRecord, liveness: { alive: boolean; exit: number | null }): ResumePlan | null {
  if (!eligible(t) || liveness.alive || childAlive(t.run!.dir)) return null;
  const run = t.run!, m = t.pausedForUpdate?.attempt === run.attempt ? t.pausedForUpdate : undefined;
  const paused = pausedForUpdate(t);
  if (!paused && (liveness.exit !== null || !run.agentSession)) return null;
  if (!sessionResumable(ctx, t)) return paused ? "retry" : null;
  return (m?.resumes ?? 0) >= MAX_RESUMES ? "exhausted" : "resume";
}
