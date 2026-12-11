/**
 * What the canvas shows while a new design run is drawing (board CanvasStart, frame 3): a placeholder board per variant until that
 * variant's board arrives, and one status line: how many agents are at work and on which executors, how long the run has taken,
 * and what happens next. Pure; it reads only `run.get` data, the tasks' executors and the boards the canvas already has.
 * Once the variants have all arrived (or the run moved past them) it returns null and the run strip says where the run is.
 */
import { latestFanoutRows } from "../../../../src/workflow/fanout";
import { stepAwaitsReview } from "../../../../src/view-model/run-tree";
import { controlWaitWords, type ControlWait } from "../../../../src/view-model/control-words";

interface Row { stepId: string; attempt: number; branch?: string; taskId?: string; status: string; result?: unknown; startedAt: number }
interface Definition { steps: Record<string, { type: string; branches?: string[] }> }

export interface Placeholder {
  branch: string;
  /** "Variant A": the branch letter, as the run names it. */
  title: string;
  state: "waiting" | "drawing" | "arriving";
  caption: string;
  agent?: string;
}
export interface StartStatus {
  /** "2 agents drawing", "1 agent setting up the design system", "The design system waits for review", "Starting the run". */
  headline: string;
  executors: string[];
  /** The run's start in Unix seconds (the run row's createdAt), to count the elapsed time from. */
  since: number;
  next: string;
  placeholders: Placeholder[];
  /** The run can still be stopped (it is running or waiting). */
  stoppable: boolean;
  /** Why a waiting step's task is not starting, when it is native subagent control: the words and what fixes it. */
  wait?: ControlWait;
}

export interface StartStatusInput {
  runStatus: string;
  createdAt: number;
  steps: readonly Row[];
  definition?: Definition | undefined;
  /** The executor a task runs on, in the person's words; undefined while it is not placed. */
  executorOf: (taskId: string) => string | undefined;
  /** Whether the canvas already shows a board written by this task. */
  hasBoard: (taskId: string) => boolean;
  /** A queued task's queue detail (snapshot task.queue.detail), to say why it waits. */
  waitOf?: (taskId: string) => string | undefined;
  /** The branches whose boards the service already knows of (project.get's run.boardsByBranch). */
  boardsByBranch?: Record<string, readonly string[]> | undefined;
}

/** The fan-out step of the run: the one the definition marks as a fan-out, else the one with branch rows. */
function fanoutStep(input: StartStatusInput): { id: string; branches: string[] } | null {
  const def = input.definition?.steps ?? {};
  const id = Object.keys(def).find(k => def[k]!.type === "fanout") ?? input.steps.find(r => r.branch !== undefined)?.stepId;
  if (!id) return null;
  const named = def[id]?.branches ?? [];
  const seen = [...new Set(input.steps.filter(r => r.stepId === id && r.branch !== undefined).map(r => r.branch!))];
  return { id, branches: [...named, ...seen.filter(b => !named.includes(b))] };
}

const plural = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;
const letter = (branch: string) => branch.length === 1 ? branch.toUpperCase() : branch;
const unique = (items: (string | undefined)[]) => [...new Set(items.filter((x): x is string => !!x))];
/** A variant that reported its result with an empty list of boards: its agent finished without adding one, so none is on its way. */
const reportedNoBoard = (row: Row): boolean => (row.status === "done" || stepAwaitsReview(row))
  && Array.isArray((row.result as { boards?: unknown } | null | undefined)?.boards) && (row.result as { boards: unknown[] }).boards.length === 0;
const noBoardWords = (branch: string) => `Variant ${letter(branch)} finished without a board. Open the run to send it back or reject it.`;

export function startStatus(input: StartStatusInput): StartStatus | null {
  const status = readStatus(input);
  if (!status || !input.waitOf) return status;
  // The first waiting task that names native subagent control says why the run does not move, in words.
  const waiting = input.steps.filter(r => r.taskId && !input.executorOf(r.taskId) && !["done", "failed"].includes(r.status));
  for (const r of waiting) {
    const wait = controlWaitWords(input.waitOf(r.taskId!));
    if (wait) return { ...status, wait, next: `${wait.text}.` };
  }
  return status;
}

function readStatus(input: StartStatusInput): StartStatus | null {
  if (!["running", "waiting"].includes(input.runStatus)) return null;
  const fan = fanoutStep(input);
  if (!fan || !fan.branches.length) return null;
  const rows = input.steps.filter(r => r.stepId === fan.id && r.branch !== undefined);
  const latest = latestFanoutRows(rows);
  const before = input.steps.filter(r => r.stepId !== fan.id && r.branch === undefined && r.startedAt < (rows[0]?.startedAt ?? Infinity));
  // A step after the fan-out has started: the variants are history, the strip says where the run is.
  const fanStart = rows.length ? Math.min(...rows.map(r => r.startedAt)) : Infinity;
  if (input.steps.some(r => r.stepId !== fan.id && r.startedAt > fanStart)) return null;
  const arrived = (branch: string, taskId?: string) => !!(taskId && input.hasBoard(taskId)) || (input.boardsByBranch?.[branch]?.length ?? 0) > 0;

  const placeholders: Placeholder[] = [];
  for (const branch of fan.branches) {
    const row = latest.find(r => r.branch === branch);
    const title = `Variant ${letter(branch)}`;
    if (row?.status === "failed") continue; // the failed slot says so
    if (arrived(branch, row?.taskId)) continue;
    const agent = row?.taskId ? input.executorOf(row.taskId) : undefined;
    if (!row) placeholders.push({ branch, title, state: "waiting", caption: `Variant ${letter(branch)} starts when the design system is ready.` });
    else if (reportedNoBoard(row)) placeholders.push({ branch, title, state: "waiting", caption: noBoardWords(branch), ...(agent ? { agent } : {}) });
    else if (row.status === "done" || stepAwaitsReview(row)) placeholders.push({ branch, title, state: "arriving", caption: `Variant ${letter(branch)} is drawn; its board is on its way.`, ...(agent ? { agent } : {}) });
    else if (agent) placeholders.push({ branch, title, state: "drawing", caption: `Agent drawing variant ${letter(branch)}…`, agent });
    else placeholders.push({ branch, title, state: "waiting", caption: `Variant ${letter(branch)} starts when an agent is free.` });
  }
  if (!placeholders.length) return null;

  // An agent is at work only once its task is placed on an executor; a step whose task waits in the queue says so.
  const placed = (r: Row) => !!(r.taskId && input.executorOf(r.taskId));
  const active = latest.filter(r => !["done", "failed"].includes(r.status) && !stepAwaitsReview(r));
  const drawing = active.filter(placed), queued = active.length - drawing.length;
  const n = fan.branches.length;
  if (active.length && !drawing.length) {
    return { headline: `Waiting for ${active.length === 1 ? "an agent" : "agents"} to draw ${plural(active.length, "variant", "variants")}`, executors: [], since: input.createdAt, placeholders, stoppable: true,
      next: "Next: each variant is drawn as soon as an agent is free, and appears here when it is ready." };
  }
  if (drawing.length) {
    return {
      headline: `${plural(drawing.length, "agent", "agents")} drawing${queued ? `, ${queued} waiting for an agent` : ""}`,
      executors: unique(drawing.map(r => input.executorOf(r.taskId!))),
      since: input.createdAt, placeholders, stoppable: true,
      next: "Next: each variant appears here when it is ready. Then you can comment, pick one and approve it.",
    };
  }
  const setup = before.filter(r => !["done", "failed"].includes(r.status)).at(-1);
  // The design system's agent finished; its changes wait for a review (the person's or the planner's): no agent is at work on it.
  if (!rows.length && setup && stepAwaitsReview(setup)) {
    return {
      headline: "The design system waits for review", executors: [], since: input.createdAt, placeholders, stoppable: true,
      next: `Next: once its changes are accepted (by you or the planner), ${plural(n, "agent draws the variant", "agents draw a variant each")}.`,
    };
  }
  if (!rows.length && setup && !placed(setup)) {
    return {
      headline: "Waiting for an agent to set up the design system", executors: [], since: input.createdAt, placeholders, stoppable: true,
      next: `Next: it starts as soon as an agent is free, then ${plural(n, "agent draws the variant", "agents draw a variant each")}.`,
    };
  }
  if (!rows.length && setup) {
    return {
      headline: "1 agent setting up the design system",
      executors: unique([setup.taskId ? input.executorOf(setup.taskId) : undefined]),
      since: input.createdAt, placeholders, stoppable: true,
      next: `Next: ${plural(n, "agent draws the variant", "agents draw a variant each")}; each appears here when it is ready.`,
    };
  }
  if (!rows.length && before.some(r => r.status === "done")) {
    return { headline: `Starting ${plural(n, "agent", "agents")}`, executors: [], since: input.createdAt, placeholders, stoppable: true,
      next: `Next: ${n === 1 ? "it draws the variant" : "each draws a variant"}; it appears here when it is ready.` };
  }
  if (!rows.length) {
    return { headline: "Starting the run", executors: [], since: input.createdAt, placeholders, stoppable: true,
      next: `Next: an agent sets up the design system, then ${plural(n, "agent draws the variant", "agents draw a variant each")}.` };
  }
  // Every variant has reported. One that finished without a board never sends one: what is next is the person's.
  const empty = latest.find(r => r.branch !== undefined && reportedNoBoard(r) && !arrived(r.branch, r.taskId));
  if (empty) return { headline: "The variants are drawn", executors: [], since: input.createdAt, placeholders, stoppable: true, next: noBoardWords(empty.branch!) };
  return { headline: "The variants are drawn", executors: [], since: input.createdAt, placeholders, stoppable: true, next: "Next: their boards appear here in a moment." };
}

/** Elapsed seconds as the status line says them: 0:42, 3:05, 1:02:09. */
export function elapsed(seconds: number): string {
  const s = Math.max(0, Math.floor(seconds)), h = Math.floor(s / 3600), m = Math.floor((s % 3600) / 60), sec = s % 60;
  const two = (x: number) => String(x).padStart(2, "0");
  return h ? `${h}:${two(m)}:${two(sec)}` : `${m}:${two(sec)}`;
}
