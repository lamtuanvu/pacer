import { randomUUID } from "node:crypto";
import { chmodSync, closeSync, existsSync, mkdirSync, openSync, renameSync, rmSync, unlinkSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { parseRunnerId } from "../config/runner-id";
import { loadStrategy } from "../config/strategy";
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
 * Claude Code headless is given `--session-id` on a fresh launch.
 * Resume for every other runner is a follow-up: those turns do not assign an id.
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

/**
 * Proven resume is Claude Code headless only: the same runner that can be given
 * an id, and the only one whose CLI reports a structured refusal. Codex, Cursor,
 * OpenCode and interactive launches are follow-ups and do not resume.
 */
export function plannerRunnerSupportsResume(ctx: Ctx, planner: string): boolean {
  return plannerAssignsFreshSession(ctx, planner);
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
  /** Interactive launches do not continue a native session. */
  interactive?: boolean;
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
  // Unproven runners never resume, including on the first turn. Leave any stored
  // id in place: this turn does not own it and must not retire it.
  if (!input.supportsResume) {
    return {
      sessionId: input.freshId,
      resume: false,
      handover: true,
      fallbackReason: input.interactive
        ? "interactive turn starts a fresh session because this launch does not continue the native session"
        : "planner runner cannot resume a native session; started a fresh session",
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
  if (input.resumable) {
    return { sessionId: stored, resume: true, handover: false };
  }
  const fallbackReason = "planner session is not resumable; started a fresh session";
  return {
    sessionId: input.freshId,
    resume: false,
    handover: true,
    fallbackReason,
    retire: stored,
  };
}

/**
 * Claude's stream-json result is the refusal signal. The errors[] entry must name
 * the session this attempt asked to resume. A bare line, a launcher exception, or
 * the same words inside ordinary output are not a refusal.
 */
const CLAUDE_DIAGNOSTIC = /^(?:Error:\s*)?No conversation found with session ID:?\s+(\S+?)\.?$/i;

function claudeNamesRequestedSession(line: string, sessionId: string): boolean {
  const named = CLAUDE_DIAGNOSTIC.exec(line.trim())?.[1]?.replace(/\.$/, "");
  return named === sessionId;
}

/** Claude's stream-json result, when its errors[] entry names this resume. */
function claudeStructuredRefusal(text: string, sessionId: string): boolean {
  const seen = new Set<string>();
  for (const chunk of [text.trim(), ...text.split(/\r?\n/).map(line => line.trim())]) {
    if (!chunk.startsWith("{") || !chunk.endsWith("}") || seen.has(chunk)) continue;
    seen.add(chunk);
    let value: unknown;
    try { value = JSON.parse(chunk); } catch { continue; }
    if (!value || typeof value !== "object") continue;
    const row = value as { type?: unknown; is_error?: unknown; errors?: unknown };
    if (row.type !== "result" || row.is_error !== true || !Array.isArray(row.errors)) continue;
    if (row.errors.some(error => typeof error === "string" && claudeNamesRequestedSession(error, sessionId))) return true;
  }
  return false;
}

export function resumeRejected(text: string, sessionId?: string): boolean {
  if (!sessionId) return false;
  return claudeStructuredRefusal(text, sessionId);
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
  /** The id this attempt asked to resume. A diagnostic that names a different id is not this refusal. */
  sessionId?: string;
}): boolean {
  if (!input.resumed || input.limitHit || input.timedOut || input.code === 0 || !input.sessionId) return false;
  return resumeRejected(input.stdout, input.sessionId) || resumeRejected(input.stderr, input.sessionId);
}

/**
 * Where a run's planner session is.
 * `none` — no id is stored.
 * `owned` — planner X created this id and a later turn of X may resume it.
 * `pending-handover` — a switch or fallback is in flight; only an attempt that
 * actually launches may become the owner.
 * `refused` — this id was retired and must not be resumed.
 */
export type PlannerSessionLifecycle =
  | { state: "none" }
  | { state: "owned"; planner: string; sessionId: string }
  | { state: "pending-handover"; planner: string }
  | { state: "refused"; sessionId: string };

export function plannerSessionLifecycle(input: {
  planner?: string;
  sessionId?: string;
  owner?: string;
  retired?: boolean;
  handoverPending?: boolean;
}): PlannerSessionLifecycle {
  const planner = input.planner ?? "";
  const sessionId = input.sessionId?.trim() || undefined;
  if (sessionId && input.retired) return { state: "refused", sessionId };
  if (sessionId && input.owner && input.owner !== planner) return { state: "pending-handover", planner };
  if (sessionId) return { state: "owned", planner: input.owner || planner, sessionId };
  if (input.handoverPending) return { state: "pending-handover", planner };
  return { state: "none" };
}

/**
 * Ownership is the id this turn assigned, recorded by the attempt that actually
 * launched. A discovered id, an unlaunched assignment, and any non-Claude runner
 * stay unowned.
 */
export function mayAdoptDiscoveredSession(input: {
  proven: boolean;
  interactive: boolean;
  assignedId?: string;
  assignedResume: boolean;
  recordedId?: string;
  attemptLaunched: boolean;
  retired: boolean;
}): boolean {
  if (!input.proven || input.interactive || input.assignedResume) return false;
  if (!input.attemptLaunched || input.retired) return false;
  if (!input.assignedId || !input.recordedId || input.assignedId !== input.recordedId) return false;
  return PLANNER_SESSION_ID.test(input.assignedId);
}

type ResumeTask = {
  state?: string;
  orchestratorSession?: { id?: string; resume?: boolean };
  result?: { resumeRejected?: boolean; resumeClaim?: string };
} | null | undefined;

/** The runner refused this resume. The same-turn handover still owes a launch. */
export function rejectedResumeOwed(task: ResumeTask): boolean {
  return (task?.state === "failed" || task?.state === "partial")
    && task?.orchestratorSession?.resume === true
    && !!task.orchestratorSession.id
    && task.result?.resumeRejected === true;
}

/** The runner refused this resume and no caller has claimed the handover yet. */
export function rejectedResumePending(task: ResumeTask): boolean {
  return rejectedResumeOwed(task) && !task?.result?.resumeClaim;
}

/**
 * Any agent refused to resume `sessionId`: Claude's structured refusal, or an error line that names the id and says
 * the session is missing. A line that does not name the requested id is never this refusal.
 */
export function sessionResumeRejected(input: { code: number; timedOut?: boolean; limitHit?: boolean;
  stdout: string; stderr: string; sessionId: string }): boolean {
  if (nativeResumeRejected({ ...input, resumed: true })) return true;
  if (input.code === 0 || input.timedOut || input.limitHit || !input.sessionId) return false;
  const missing = /not found|no (?:such |matching )?(?:session|conversation|chat|thread)|does(?: not|n't) exist|unknown (?:session|conversation|chat|thread)|could not (?:find|load|resume)|cannot (?:find|load|resume)|invalid (?:session|conversation|chat)/i;
  return `${input.stdout}\n${input.stderr}`.split("\n").some(line => line.includes(input.sessionId) && missing.test(line));
}
