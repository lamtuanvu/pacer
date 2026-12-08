import { CoreError } from "../core/errors";
import { authorizeWorkGrant, getWork, type WorkNode } from "../dispatch/work";
import { isExecutorSession, isOrchestratorSession } from "../install/role";
import { readTask } from "../tasks/store";
import type { TaskRecord } from "../tasks/types";
import type { Ctx } from "../types";
import type { ParticipantKind, Relation } from "./types";
import { plannerSessionId, type PlannerKind } from "./identity";
import { bothRunParticipants } from "./run-route";

const MAX_DEPTH = 64;
export const taskOf = (p: string): string | null => p.startsWith("task:") ? p.slice(5) : null;
export function participantKind(p: string): ParticipantKind {
  return p === "human" ? "human" : p === "broker" ? "broker" : p.startsWith("external:") ? "external" : "launched";
}

/** The participant of the planner session this process runs in, from its environment, or null. */
export function plannerParticipant(env: Ctx["env"]): string | null {
  if (env.PACER_PLANNER_SESSION) {
    const match = /^(claude-code|codex):(.*)$/.exec(env.PACER_PLANNER_SESSION);
    if (match) return plannerSessionId(match[1] as PlannerKind, match[2]);
    // A value without a planner prefix stays a plain external identity, as before per-session ids existed.
    const clean = env.PACER_PLANNER_SESSION.replace(/[^A-Za-z0-9._:-]/g, "-").slice(0, 128);
    if (clean) return `external:${clean}`;
  }
  if (env.CLAUDECODE === "1") return "external:claude-code";
  // Only variables a Codex session sets; others such as CODEX_HOME or CODEX_API_KEY merely configure the CLI.
  if (env.CODEX_THREAD_ID || env.CODEX_SANDBOX) return plannerSessionId("codex", env.CODEX_THREAD_ID);
  return null;
}

/** Variables agent harnesses set for the commands they run, where pacer learns no session identity (Cursor, OpenCode, others). */
const AGENT_MARKERS = ["CURSOR_AGENT", "OPENCODE", "AI_AGENT"];

/**
 * The explicit local human path: an interactive terminal that is neither an executor nor a planner session, nor
 * marked as an agent's. An agent whose harness gives it a terminal and marks nothing cannot be told from the person.
 */
export function localHuman(ctx: Ctx, isTTY = !!process.stdin.isTTY): "human" | undefined {
  // Orchestrator turns must never be attributed as the local human (M5).
  if (isOrchestratorSession(ctx) || ctx.env.PACER_RUN_GRANT) return undefined;
  if (AGENT_MARKERS.some(name => ctx.env[name])) return undefined;
  return isTTY && !isExecutorSession(ctx) && !plannerParticipant(ctx.env) ? "human" : undefined;
}

/**
 * The caller's participant id. Never taken from request fields.
 * Executor identity comes from PACER_ROLE and PACER_TASK_ID (an accepted exception, see ADR 0011).
 * An unknown local caller is the non-privileged `external:local`; `human` needs app authentication,
 * an explicit `participant: "human"` from the local human path ({@link localHuman}), or, over HTTP,
 * the TUI's bearer request with an app session it exchanged for (see src/serve/http.ts).
 */
export function callerParticipant(ctx: Ctx, deps: { appAuthenticated?: boolean; participant?: string } = {}): { id: string; grant: WorkNode | null } {
  const token = ctx.env.PACER_WORK_GRANT;
  if (token) { const grant = authorizeWorkGrant(ctx, token); return { id: `task:${grant.taskId}`, grant }; }
  if (isExecutorSession(ctx)) {
    const id = ctx.env.PACER_TASK_ID;
    if (!id) throw new CoreError("not_allowed", "Executor identity is unknown", undefined, { reason: "msg_forbidden", layer: "identity" });
    return { id: `task:${id}`, grant: null };
  }
  // Run-grant / orchestrator turn: always "orchestrator" (S M5) — never honour
  // deps.participant "human" from a TTY path under a grant session.
  if (ctx.env.PACER_RUN_GRANT || ctx.env.PACER_ROLE === "orchestrator") {
    return { id: "orchestrator", grant: null };
  }
  if (deps.appAuthenticated) return { id: "human", grant: null };
  // A planner session keeps its own identity; an explicit participant applies only outside one.
  const planner = plannerParticipant(ctx.env);
  if (planner) return { id: planner, grant: null };
  if (deps.participant) return { id: deps.participant, grant: null };
  return { id: "external:local", grant: null };
}

export function parentOf(ctx: Ctx, p: string): string | null {
  const id = taskOf(p);
  if (!id) return null;
  const work = getWork(ctx, id);
  if (work?.parentId) return `task:${work.parentId}`;
  const task = readTask(ctx, id);
  if (!task) return null;
  return task.origin ?? (task.source === "ui" ? "human" : task.source === "planner" ? "external:planner" : "human");
}
/**
 * Same as `parentOf(ctx, \`task:${t.id}\`)`, for a caller that already holds the task record
 * (a fresh read from the same store, e.g. the one `apiTasks` iterates). Skips the repeat
 * `readTask` -- each one reopens/stats the tasks database, so a loop over many tasks (every
 * pump tick) was paying for a second lookup of the exact record it already had.
 */
export function parentOfTask(ctx: Ctx, t: { id: string; origin?: string | null; source?: string | null }): string | null {
  const work = getWork(ctx, t.id);
  if (work?.parentId) return `task:${work.parentId}`;
  return t.origin ?? (t.source === "ui" ? "human" : t.source === "planner" ? "external:planner" : "human");
}

/**
 * A live interactive root a person started and still owns: a chat from `session.create` (no work
 * registration; `source: "ui"` makes its parent the human) or `pacer delegate --interactive` run by a
 * person. Its terminal stays open until the user ends it. Agent-delegated tasks (a task or planner
 * parent, or a work parent) and headless roots keep today's auto-completion.
 */
export function heldOpenForHuman(ctx: Ctx, t: TaskRecord, parent = parentOf(ctx, `task:${t.id}`)): boolean {
  // An orchestrator turn is never held open: it must settle for the run to move on.
  return t.kind !== "orchestrate" && (t.interactionMode === "conversation" || t.interactive === true) && parent === "human";
}

function ancestors(ctx: Ctx, p: string): string[] {
  const out: string[] = [];
  for (let cur = parentOf(ctx, p); cur && out.length < MAX_DEPTH; cur = parentOf(ctx, cur)) out.push(cur);
  return out;
}

/** The top-most task in the chain, or the participant itself when it is not a task. */
export function rootOf(ctx: Ctx, p: string): string {
  const chain = [p, ...ancestors(ctx, p)].filter(x => taskOf(x));
  return chain.at(-1) ?? p;
}

/**
 * Top-level session: an identified external agent, or a task whose parent is the human.
 * The unidentified `external:local` caller is not top-level (see ADR 0011).
 */
export function isTop(ctx: Ctx, p: string): boolean {
  const kind = participantKind(p);
  if (kind === "external") return p !== "external:local";
  if (kind === "human") return false;
  return parentOf(ctx, p) === "human";
}

export function relation(ctx: Ctx, from: string, to: string): Relation {
  if (from === to) return "self";
  // Ordinary tree/project relations first; run_peer is additive and only widens
  // pairs that ordinary rules would leave as "none" (ADR 0011 amendment).
  const fromParent = parentOf(ctx, from), toParent = parentOf(ctx, to);
  if (fromParent === to) return "parent";
  if (toParent === from) return "child";
  if (isTop(ctx, from) && isTop(ctx, to)) return "top_peer";
  if (fromParent && fromParent === toParent && fromParent !== "human") return "sibling";
  if (ancestors(ctx, to).includes(from)) return "descendant";
  if (ancestors(ctx, from).includes(to)) return "ancestor";
  if (taskOf(from) && taskOf(to) && rootOf(ctx, from) === rootOf(ctx, to)) return "same_tree";
  if (bothRunParticipants(ctx, from, to)) return "run_peer";
  return "none";
}
