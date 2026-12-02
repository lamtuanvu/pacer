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
 * A CLI diagnostic is a whole line, or Claude's structured result error, naming this resume.
 * The same words inside ordinary stdout, a test assertion, or an application log are not a refusal.
 */
const BARE_DIAGNOSTIC = /^(?:Error:\s*)?(?:No conversation found|could not resume|no such session|session not found)\.?$/i;
const CLAUDE_DIAGNOSTIC = /^(?:Error:\s*)?No conversation found with session ID(?::?\s+(\S+))?\.?$/i;
const NAMED_DIAGNOSTIC = /^(?:Error:\s*)?(?:could not resume|no such session|session not found):\s+(\S+?)\.?$/i;
const SESSION_UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

/** One physical line that is the CLI's own refusal, not a sentence that quotes it. */
export function resumeDiagnosticLine(line: string, sessionId?: string): boolean {
  const trimmed = line.trim();
  if (BARE_DIAGNOSTIC.test(trimmed)) return true;
  const claude = CLAUDE_DIAGNOSTIC.exec(trimmed);
  if (claude) {
    const named = claude[1]?.replace(/\.$/, "");
    return !sessionId || !named || named === sessionId;
  }
  const named = NAMED_DIAGNOSTIC.exec(trimmed);
  if (!named) return false;
  if (sessionId) return named[1] === sessionId;
  return SESSION_UUID.test(named[1]);
}

/** Claude's stream-json result, when its errors[] entry is the conversation diagnostic. */
function claudeStructuredRefusal(text: string, sessionId?: string): boolean {
  const seen = new Set<string>();
  for (const chunk of [text.trim(), ...text.split(/\r?\n/).map(line => line.trim())]) {
    if (!chunk.startsWith("{") || !chunk.endsWith("}") || seen.has(chunk)) continue;
    seen.add(chunk);
    let value: unknown;
    try { value = JSON.parse(chunk); } catch { continue; }
    if (!value || typeof value !== "object") continue;
    const row = value as { type?: unknown; is_error?: unknown; errors?: unknown };
    if (row.type !== "result" || row.is_error !== true || !Array.isArray(row.errors)) continue;
    if (row.errors.some(error => typeof error === "string" && resumeDiagnosticLine(error, sessionId))) return true;
  }
  return false;
}

export function resumeRejected(text: string, sessionId?: string): boolean {
  if (claudeStructuredRefusal(text, sessionId)) return true;
  return text.split(/\r?\n/).some(line => resumeDiagnosticLine(line, sessionId));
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
  if (!input.resumed || input.limitHit || input.timedOut || input.code === 0) return false;
  // Bare lines are the CLI's stderr. Stdout is model output unless it is Claude's result document.
  if (resumeRejected(input.stderr, input.sessionId)) return true;
  return claudeStructuredRefusal(input.stdout, input.sessionId);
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
 * The only way a discovered id becomes the run's session: the attempt launched
 * for this turn, and the id is not a previous planner's leftover RunRef.
 * A handover that has not launched stays pending and does not take ownership.
 */
export function mayAdoptDiscoveredSession(input: {
  lifecycle: PlannerSessionLifecycle;
  turnPlanner: string;
  attemptLaunched: boolean;
  discoveredId: string;
  discoveredOwner?: string;
  retired: boolean;
}): boolean {
  if (!input.attemptLaunched || input.retired) return false;
  if (!PLANNER_SESSION_ID.test(input.discoveredId)) return false;
  if (input.discoveredOwner && input.discoveredOwner !== input.turnPlanner) return false;
  if (input.lifecycle.state === "refused" && input.lifecycle.sessionId === input.discoveredId) return false;
  if (input.lifecycle.state === "owned" && input.lifecycle.planner !== input.turnPlanner) return false;
  return true;
}

/** The runner refused this resume. Step settlement must wait until the attempt is replaced. */
export function rejectedResumePending(task: {
  state?: string;
  orchestratorSession?: { id?: string; resume?: boolean };
  result?: { resumeRejected?: boolean };
} | null | undefined): boolean {
  return (task?.state === "failed" || task?.state === "partial")
    && task?.orchestratorSession?.resume === true
    && !!task.orchestratorSession.id
    && task.result?.resumeRejected === true;
}
