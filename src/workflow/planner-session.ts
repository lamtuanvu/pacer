import { randomUUID } from "node:crypto";
import { chmodSync, closeSync, existsSync, mkdirSync, openSync, renameSync, rmSync, unlinkSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { parseRunnerId } from "../config/runner-id";
import { loadStrategy } from "../config/strategy";
import { headlessTurnPath } from "../exec/launch";
import type { Ctx } from "../types";
import { listDecisions } from "./store";

/** Session ids we will put on a resume argv or a marker filename. */
export const PLANNER_SESSION_ID = /^[A-Za-z0-9_-]{1,128}$/;

export function newPlannerSessionId(): string {
  return randomUUID();
}

/** Private marker that a session we issued has not been reported gone. Under PACER_HOME, never the user's agent config. */
export function plannerSessionPath(ctx: Ctx, sessionId: string): string | null {
  if (!PLANNER_SESSION_ID.test(sessionId)) return null;
  return join(ctx.pacerHome, "planner-sessions", sessionId);
}

/** Exclusive temp file, then rename. Failures are swallowed: marker bookkeeping must not block turn settlement. */
export function markPlannerSession(ctx: Ctx, sessionId: string): void {
  const path = plannerSessionPath(ctx, sessionId);
  if (!path) return;
  const temp = `${path}.${randomUUID()}.tmp`;
  let fd: number | undefined;
  try {
    mkdirSync(dirname(path), { recursive: true, mode: 0o700 });
    chmodSync(dirname(path), 0o700);
    fd = openSync(temp, "wx", 0o600);
    writeFileSync(fd, "resumable\n");
    closeSync(fd);
    fd = undefined;
    chmodSync(temp, 0o600);
    renameSync(temp, path);
  } catch {
    if (fd !== undefined) { try { closeSync(fd); } catch { /* already closed */ } }
    try { unlinkSync(temp); } catch { /* never created, or already renamed */ }
  }
}

export function clearPlannerSession(ctx: Ctx, sessionId: string): void {
  const path = plannerSessionPath(ctx, sessionId);
  if (!path) return;
  try { rmSync(path, { force: true }); } catch { /* settlement still proceeds */ }
}

export function plannerSessionMarked(ctx: Ctx, sessionId: string): boolean {
  const path = plannerSessionPath(ctx, sessionId);
  return !!path && existsSync(path);
}

/** A fallback or gone decision names the session id in `choice`, so a later turn does not resume it. */
export function plannerSessionRetired(ctx: Ctx, runId: string, sessionId: string): boolean {
  return listDecisions(ctx, runId).some(d =>
    (d.kind === "session_fallback" || d.kind === "session_gone") && d.choice === sessionId);
}

/**
 * A fresh launch can be told its session id (`claude --session-id`).
 * Cursor creates a chat first, and Codex and OpenCode report the id the process
 * actually started. Those ids are stored after the launch, not invented here.
 */
export function plannerAssignsFreshSession(ctx: Ctx, planner: string): boolean {
  try {
    const cfg = loadStrategy(ctx).providers[planner];
    if (cfg) return freshLaunchAssignsSession(cfg);
  } catch { /* missing strategy: judge the planner id itself */ }
  return freshLaunchAssignsSession({ id: planner, via: null });
}

function freshLaunchAssignsSession(cfg: { id: string; via: string | null }): boolean {
  if (cfg.via === "opencode") return false;
  return (parseRunnerId(cfg.id)?.agent ?? cfg.id) === "claude-code";
}

/** The runner's headless turn path is resume (claude, codex, cursor, opencode). Replay-only runners are not. */
export function plannerRunnerSupportsResume(ctx: Ctx, planner: string): boolean {
  try {
    const cfg = loadStrategy(ctx).providers[planner];
    if (cfg) return headlessTurnPath(cfg) === "resume";
  } catch { /* missing strategy: judge the planner id itself */ }
  return headlessTurnPath({ id: planner, via: null }) === "resume";
}

/** A stored session is resumable while its marker remains and no decision has retired it. */
export function defaultSessionResumable(ctx: Ctx, runId: string, sessionId: string): boolean {
  if (!PLANNER_SESSION_ID.test(sessionId)) return false;
  if (plannerSessionRetired(ctx, runId, sessionId)) return false;
  return plannerSessionMarked(ctx, sessionId);
}

export interface PlannerSessionChoice {
  sessionId: string;
  /** Ask the runner to resume this id. False for a fresh assign, a switch, or a fallback. */
  resume: boolean;
  /** Use the data-fenced handover prompt. */
  handover: boolean;
  /** Why a stored session was not resumed. Absent for the first turn and for run.set_planner. */
  fallbackReason?: string;
  /** Previous session id whose marker should be cleared. */
  retire?: string;
}

/**
 * First turn: new session. Later turn: resume when the runner can and the session is still
 * resumable. Otherwise a new session with the handover. A planner switch is always a new session.
 */
export function choosePlannerSession(input: {
  switching: boolean;
  stored?: string;
  supportsResume: boolean;
  resumable: boolean;
  freshId: string;
  /** A later turn whose native id was never stored is a fallback, not a first launch. */
  hadPriorTurn?: boolean;
}): PlannerSessionChoice {
  const raw = input.stored?.trim() ?? "";
  const stored = raw && PLANNER_SESSION_ID.test(raw) ? raw : undefined;
  if (raw && !stored) {
    return {
      sessionId: input.freshId,
      resume: false,
      handover: true,
      fallbackReason: "stored planner session id is not usable; started a fresh session",
    };
  }
  if (input.switching) {
    return { sessionId: input.freshId, resume: false, handover: true, retire: stored };
  }
  if (!stored) {
    if (input.hadPriorTurn) {
      return {
        sessionId: input.freshId,
        resume: false,
        handover: true,
        fallbackReason: "no planner session id was stored after the previous turn; started a fresh session",
      };
    }
    return { sessionId: input.freshId, resume: false, handover: false };
  }
  if (input.supportsResume && input.resumable) {
    return { sessionId: stored, resume: true, handover: false };
  }
  const fallbackReason = input.supportsResume
    ? "planner session is not resumable; started a fresh session"
    : "planner runner cannot resume a native session; started a fresh session";
  return {
    sessionId: input.freshId,
    resume: false,
    handover: true,
    fallbackReason,
    retire: stored,
  };
}

/**
 * The agent CLI rejected a resume because that session is gone.
 * A generic `error_during_execution` abort is not enough: that subtype is also
 * an ordinary failure, and retiring the session on it would drop a live resume.
 */
/**
 * A whole CLI diagnostic line, or Claude's exact "No conversation found with session ID" error.
 * The same words inside ordinary agent prose are not a refusal.
 */
const RESUME_DIAGNOSTIC_LINE = /^(?:Error:\s*)?(?:No conversation found(?: with session ID[:\s]+\S+)?|could not resume(?:[:\s]+\S+)?|no such session(?:[:\s]+\S+)?|session not found(?:[:\s]+\S+)?)\.?$/i;

export function resumeRejected(text: string): boolean {
  if (/No conversation found with session ID\b/i.test(text)) return true;
  return text.split(/\r?\n/).some(line => RESUME_DIAGNOSTIC_LINE.test(line.trim()));
}

/**
 * A native resume was refused. This reads the attempt's own stdout and stderr.
 * The human report is lossy (stdout wins, and a last-message file can replace both),
 * so settlement must use this flag rather than scanning that report.
 */
export function nativeResumeRejected(input: {
  resumed: boolean;
  code: number;
  timedOut?: boolean;
  limitHit?: boolean;
  stdout: string;
  stderr: string;
}): boolean {
  if (!input.resumed || input.limitHit || input.timedOut || input.code === 0) return false;
  return resumeRejected(`${input.stdout}\n${input.stderr}`);
}
