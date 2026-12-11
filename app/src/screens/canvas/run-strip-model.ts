/**
 * The run strip's reading of one run (board CanvasNewDesign): a chip per step in the definition's order with its state in words,
 * the one step that is "now", and one sentence about where the run is. Pure; it reads only `run.get` data and the run's questions.
 */
import { latestFanoutRows } from "../../../../src/workflow/fanout";
import { liveChildWork, stepAwaitsReview, stepRejected, type ChildSteps } from "../../../../src/view-model/run-tree";
import { controlWaitWords } from "../../../../src/view-model/control-words";

export type ChipState = "done" | "running" | "needs-you" | "waiting" | "failed" | "settled" | "skipped" | "not-started" | "stopped" | "answered";
export type ChipTone = "neutral" | "info" | "good" | "warn" | "bad";
export interface StripChip { id: string; label: string; state: ChipState; word: string; detail?: string; now: boolean; tone: ChipTone; glyph: "check" | "circle" | "alert" | "cross" | "dash" | "dots";
  /** For the step the run is at while it runs: when it started (the step row's startedAt, Unix seconds), so the strip can count up. */
  since?: number }
export interface StripModel {
  chips: StripChip[];
  /** The step the run is at, as its position and label; null before any step has a row. */
  now: StripChip | null;
  sentence: string;
  status: { label: string; tone: ChipTone };
  failedBranches: { branch: string; taskId?: string }[];
  /** While the run goes on: the variants the person did not choose (their work was rejected), and the ones they chose, for the neutral slot. */
  notChosen: { branch: string; taskId?: string }[];
  chose: string[];
  /** While the run goes on: the tasks of its steps that are over (not fan-out branches), which take no more comments. */
  stepsOver: string[];
}

interface Row { stepId: string; attempt: number; branch?: string; taskId?: string; status: string; result?: unknown; error?: string; startedAt: number; trigger?: string }
interface Definition { entry?: string; edges?: { from: string; to: string }[]; steps: Record<string, { type: string; branches?: string[] }> }
interface Question { stepId?: string; attempt?: number; status?: string; answer?: string; answerer?: string }
export interface StripInput { /** A step task's queue detail while it waits (snapshot task.queue.detail). */ waitOf?: (taskId: string) => string | undefined; steps: readonly Row[]; definition?: Definition | undefined; questions?: readonly Question[]; /** The child runs the run's generate steps started: a plan whose child is working reads as running. */ children?: ChildSteps; runStatus: string; /** Why the run failed, as the service recorded it. */ runReason?: string; paused?: boolean;
  /** The strip is shown on the run's own page: the sentence never tells the person to open the page they are on. */
  onRunPage?: boolean }

/** Words for the steps of the design workflow; any other step reads as its id. */
const STEP_LABELS: Record<string, string> = { system: "Design system", variants: "Variants", critique: "Critique", review: "Your review", revise: "Revision", approve_publish: "Approve publishing", open_pr: "Pull request" };
export const stepLabel = (id: string): string => STEP_LABELS[id] ?? (id.replace(/[_-]+/g, " ").replace(/^./, c => c.toUpperCase()));

/** Step ids in the definition's order (breadth first from the entry), the end step left out; without a definition, in the order they started. */
function order(input: StripInput): string[] {
  const def = input.definition;
  if (!def?.entry) return [...new Set([...input.steps].sort((a, b) => a.startedAt - b.startedAt).map(r => r.stepId))];
  const edges = def.edges ?? [];
  const reaches = (from: string, to: string): boolean => { const seen = new Set<string>(), stack = [from]; while (stack.length) { const id = stack.pop()!; for (const e of edges) if (e.from === id && !seen.has(e.to)) { if (e.to === to) return true; seen.add(e.to); stack.push(e.to); } } return false; };
  const seen = new Set<string>(), out: string[] = [], queue = [def.entry];
  while (queue.length) {
    const id = queue.shift()!;
    if (seen.has(id)) continue;
    seen.add(id);
    if (def.steps[id] && def.steps[id]!.type !== "end") out.push(id);
    // A step that loops back to this one (a revision) comes before the way onward.
    const next = edges.filter(e => e.from === id).map(e => e.to);
    queue.push(...next.filter(to => reaches(to, id)), ...next.filter(to => !reaches(to, id)));
  }
  for (const id of Object.keys(def.steps)) if (!seen.has(id) && def.steps[id]!.type !== "end") out.push(id);
  return out;
}

const glyphFor = (state: ChipState): StripChip["glyph"] =>
  state === "done" || state === "answered" ? "check" : state === "running" ? "circle" : state === "needs-you" ? "alert" : state === "failed" || state === "settled" ? "cross" : state === "skipped" ? "dash" : "dots";
const TONES: Record<ChipState, ChipTone> = { done: "good", answered: "good", running: "info", "needs-you": "warn", waiting: "neutral", failed: "bad", settled: "bad", skipped: "neutral", "not-started": "neutral", stopped: "neutral" };
const WORDS: Record<ChipState, string> = { done: "Done", answered: "Answered", running: "Running", "needs-you": "Needs you", waiting: "Waiting", failed: "Failed", settled: "Settled", skipped: "Skipped", "not-started": "Not started", stopped: "Stopped" };

/** An answer in plain words: a revise with a note is stored as `{"answer":"revise","note":...}`, several choices as a list. Never JSON on the strip. */
export function plainAnswer(answer: string): string {
  const text = answer.trim();
  if (!/^[[{]/.test(text)) return text;
  try {
    const value: unknown = JSON.parse(text);
    if (Array.isArray(value)) return value.map(v => String(v)).join(", ");
    if (value && typeof value === "object" && "answer" in value) {
      const inner = (value as { answer: unknown }).answer;
      return Array.isArray(inner) ? inner.map(v => String(v)).join(", ") : String(inner);
    }
  } catch { /* not JSON: the person's own words */ }
  return text;
}

/** The failed branches by name, as the board's slot names them: `branch b failed`, `branches a, b failed`. */
const failedWords = (names: string[]): string => `${names.length === 1 ? "branch" : "branches"} ${names.join(", ")} failed`;

function chipOf(id: string, state: ChipState, detail?: string, word?: string): StripChip {
  return { id, label: stepLabel(id), state, word: word ?? WORDS[state], ...(detail ? { detail } : {}), now: false, tone: TONES[state], glyph: glyphFor(state) };
}

export function stripModel(input: StripInput): StripModel {
  const ids = order(input);
  const questions = input.questions ?? [];
  const failedBranches: StripModel["failedBranches"] = [];
  const chips: StripChip[] = [];
  const startedAt = new Map<string, number>();
  const survivors = new Map<string, string[]>();
  // The branches the person chose, by fan-out step, when the others were rejected: a variant not chosen is a decision, never a failure.
  const chosen = new Map<string, string[]>();
  const notChosen: StripModel["notChosen"] = [];
  for (const id of ids) {
    const rows = input.steps.filter(r => r.stepId === id);
    if (!rows.length) { chips.push(chipOf(id, "not-started")); continue; }
    startedAt.set(id, Math.max(...rows.map(r => r.startedAt)));
    const type = input.definition?.steps[id]?.type;
    if (type === "fanout" || rows.some(r => r.branch !== undefined)) {
      const branchRows = latestFanoutRows(rows).filter(r => r.branch !== undefined);
      const total = Math.max(input.definition?.steps[id]?.branches?.length ?? 0, branchRows.length);
      const reported = branchRows.filter(r => r.status === "done" || stepAwaitsReview(r));
      const rejected = branchRows.filter(stepRejected);
      const failed = branchRows.filter(r => r.status === "failed" && !rejected.includes(r));
      const active = branchRows.filter(r => !reported.includes(r) && !failed.includes(r) && !rejected.includes(r));
      for (const r of failed) failedBranches.push({ branch: r.branch!, ...(r.taskId ? { taskId: r.taskId } : {}) });
      for (const r of rejected) notChosen.push({ branch: r.branch!, ...(r.taskId ? { taskId: r.taskId } : {}) });
      survivors.set(id, reported.map(r => r.branch!));
      const failNote = failed.length ? ` · ${failedWords(failed.map(r => r.branch!))}` : "";
      // Every branch has reported and some wait for the person's accept or reject before the fan-out joins.
      const toReview = branchRows.filter(r => stepAwaitsReview(r));
      const joined = rows.some(r => r.branch === undefined);
      if (active.length || branchRows.length < total) chips.push(chipOf(id, "running", `${reported.length} of ${total} done${failNote}`));
      else if (toReview.length && !joined) chips.push(chipOf(id, "needs-you", `${toReview.length} to review`));
      else if (failed.length === total && total > 0) chips.push(chipOf(id, "failed", `${failed.length} of ${total} failed`));
      else if (rejected.length && !reported.length) chips.push(chipOf(id, "failed", failed.length ? failedWords(failed.map(r => r.branch!)) : "none chosen"));
      else if (failed.length) chips.push(chipOf(id, "settled", failedWords(failed.map(r => r.branch!))));
      else {
        if (rejected.length) chosen.set(id, reported.map(r => r.branch!));
        chips.push(chipOf(id, "done", rejected.length ? `you chose ${reported.map(r => r.branch!).join(", ")}` : undefined));
      }
      continue;
    }
    const row = rows.reduce((a, b) => b.attempt >= a.attempt ? b : a);
    if (type === "human") {
      const open = questions.some(q => q.stepId === id && (q.status === undefined || q.status === "open") && (q.answerer === undefined || q.answerer === "person"));
      if (row.status === "waiting" && open) { chips.push(chipOf(id, "needs-you")); continue; }
      if (row.status === "done") {
        const answered = questions.filter(q => q.stepId === id && q.status === "answered" && q.answer).at(-1);
        chips.push(answered ? chipOf(id, "answered", plainAnswer(answered.answer!), "Answered:") : chipOf(id, "done"));
        continue;
      }
    }
    // A step that reported and waits for the person to accept its work is the person's turn, not done.
    if (stepAwaitsReview(row)) { chips.push(chipOf(id, "needs-you", "accept its work")); continue; }
    // A step the engine settled as done can still report that its work did not happen: a publication that did not publish is a failure.
    const result = row.result as { published?: unknown } | null | undefined;
    if (row.status === "done" && (result?.published === false || (id === "open_pr" && input.runStatus === "failed" && result?.published !== true))) { chips.push(chipOf(id, "failed", "not published")); continue; }
    // A plan (generate step) waiting on its child run reads as running while that child has steps running.
    const working = liveChildWork(row, input.children);
    if (working) { chips.push(chipOf(id, "running", `${working.length} ${working.length === 1 ? "step" : "steps"} running`)); continue; }
    chips.push(chipOf(id, row.status === "running" ? "running" : row.status === "waiting" ? "waiting" : row.status === "done" ? "done"
      : row.status === "failed" ? "failed" : row.status === "stopped" ? "stopped" : "not-started"));
  }
  // A step with no row is skipped only once the run has ended without it. While the run goes on it has not started: a revision the run went
  // past can still come (approving publishing can ask for a revise), and the steps after a failed one wait for its retry.
  const terminal = ["done", "failed", "stopped"].includes(input.runStatus);
  const stuck = chips.some(c => c.state === "failed") && !chips.some(c => c.state === "running" || c.state === "needs-you" || c.state === "waiting");
  chips.forEach(c => { if (c.state === "not-started" && !startedAt.has(c.id) && terminal) Object.assign(c, chipOf(c.id, "skipped")); });

  const live = chips.filter(c => ["running", "needs-you", "waiting"].includes(c.state)).sort((a, b) => (startedAt.get(b.id) ?? 0) - (startedAt.get(a.id) ?? 0))[0];
  const failedNow = chips.filter(c => c.state === "failed").at(-1);
  const started = chips.filter(c => startedAt.has(c.id));
  // Between steps (the next one has no row yet) the run is at the last step that started: never "not started" beside a Done.
  const now = live ?? failedNow ?? started.at(-1) ?? null;
  if (now) now.now = true;
  if (now && now.state === "running" && startedAt.has(now.id)) now.since = startedAt.get(now.id)!;
  if (now && now.state === "running" && input.waitOf && input.steps.some(r => r.stepId === now.id && r.taskId && controlWaitWords(input.waitOf!(r.taskId)))) Object.assign(now, { word: "Waiting", detail: "for an agent's check" });
  // A settled fan-out reads as a problem only while the step after it runs; later it is history (a check, no tint).
  chips.forEach((c, i) => { if (c.state === "settled" && !(now && now.state === "running" && chips.indexOf(now) > i)) Object.assign(c, { glyph: "check", tone: "neutral" }); });
  const total = chips.length, index = now ? chips.indexOf(now) : -1;

  const hasNeed = chips.some(c => c.state === "needs-you");
  const status: StripModel["status"] = input.paused ? { label: "Paused", tone: "neutral" } : input.runStatus === "done" ? { label: "Done", tone: "good" }
    : input.runStatus === "stopped" ? { label: "Stopped", tone: "neutral" }
    : stuck || input.runStatus === "failed" ? { label: "Needs you", tone: "bad" } : hasNeed ? { label: "Needs you", tone: "warn" } : { label: "Running", tone: chips.some(c => c.tone === "bad") ? "warn" : "info" };
  const stepsOver = terminal ? [] : ids.flatMap(id => {
    const rows = input.steps.filter(r => r.stepId === id && r.branch === undefined && r.taskId);
    const row = rows.length ? rows.reduce((a, b) => b.attempt >= a.attempt ? b : a) : null;
    return row && row.status === "done" ? [row.taskId!] : [];
  });
  // Once the run has ended its approved boards are what the canvas shows; a variant set aside is no longer named there.
  const ended = ["done", "failed", "stopped"].includes(input.runStatus);
  const chose = [...chosen.values()].flat();
  return { chips, now, status, failedBranches, notChosen: ended || !chose.length ? [] : notChosen, chose, stepsOver, sentence: sentence({ chips, now, index, total, input, failedBranches, survivors, chosen, status }) };
}

/** A run's failure reason in a sentence: the engine's `cannot publish: ` prefix dropped, a capital and a full stop added. */
function plainReason(reason: string): string {
  const text = reason.trim().replace(/^cannot publish:\s*/i, "");
  return text ? `${text.charAt(0).toUpperCase()}${text.slice(1)}${/[.!?]$/.test(text) ? "" : "."}` : "no reason was recorded.";
}

const terminalRun = (input: StripInput): boolean => ["done", "failed", "stopped"].includes(input.runStatus);

function sentence(c: { chips: StripChip[]; now: StripChip | null; index: number; total: number; input: StripInput; failedBranches: StripModel["failedBranches"]; survivors: Map<string, string[]>; chosen: Map<string, string[]>; status: StripModel["status"] }): string {
  const { chips, now, index, total, input } = c;
  // What the person does in the run: on the canvas, open the run to do it; on the run's own page, do it here.
  const act = (what: string): string => input.onRunPage ? `${what.charAt(0).toUpperCase()}${what.slice(1)} here.` : `Open the run to ${what}.`;
  if (input.paused) return `Paused: steps already running finish; nothing new starts until the run resumes. ${act("resume it")}`;
  if (input.runStatus === "stopped") return "The run was stopped. Work its agents finished stays in Runs; start a new design to try again.";
  if (!now) return "The run has not started a step yet.";
  const names = c.failedBranches.map(b => b.branch);
  if (now.id === "variants" && now.state === "failed" && now.detail === "none chosen") return `You rejected every variant, so there is nothing to critique. ${act("retry the step or stop the run")}`;
  if (now.id === "variants" && now.state === "failed") return `Every branch failed, so there is nothing to critique. ${act("retry the step or stop the run")}`;
  if (input.runStatus === "failed" && input.runReason) return `The run failed: ${plainReason(input.runReason)} ${act("see more")}`;
  if (input.runStatus === "failed" && now.state !== "failed") return `The run failed at step ${index + 1} of ${total}, ${now.label}. ${act("see why")}`;
  // A design run ends at the person's approve: its approved boards are built from the run, and the build's own branch carries them.
  if (input.runStatus === "done" && !input.steps.some(r => (r.result as { published?: unknown } | null | undefined)?.published === true)) return "Done. You approved the design; build its boards from the canvas's Build tab.";
  if (now.id === "open_pr" && now.state === "done" && input.runStatus !== "failed" || input.runStatus === "done") return "Done. The pull request is open; the boards are in the base view after the merge.";
  if (now.id === "review" && now.state === "needs-you") return "Waiting on you: approve these designs, or ask for a revise. Comment on the boards, then answer in the run.";
  if (now.id === "approve_publish" && now.state === "needs-you") return "Waiting on you: approve publishing this run (push and open a pull request).";
  if (now.state === "needs-you" && now.detail === "accept its work") return `Step ${index + 1} of ${total}, ${now.label}: waiting on you to accept its work. ${act("review it")}`;
  if (now.id === "variants" && now.state === "needs-you") return `Step ${index + 1} of ${total}, ${now.label}: waiting on you to accept the variant you choose and reject the others. ${act("review them")}`;
  if (now.id === "revise" && now.state === "running") return "Revision in progress. The boards stay as they are until you accept the revision; your comments went to the revising task.";
  const settled = chips.find(x => x.state === "settled");
  if (settled && now.state === "running" && index > chips.indexOf(settled)) {
    const kept = c.survivors.get(settled.id) ?? [];
    const many = names.length > 1;
    return `${many ? "Branches" : "Branch"} ${names.join(", ")} failed. The ${settled.label.toLowerCase()} step settled with ${kept.length === 1 ? "branch" : "branches"} ${kept.join(", ")}, so the run went on to ${now.label}. ${act(`see why ${names.join(", ")} failed`)}`;
  }
  const where = `Step ${index + 1} of ${total}, ${now.label}`;
  // A running step whose task waits on an agent's check says so, instead of looking busy.
  if (now.state === "running" && input.waitOf) {
    const rows = input.steps.filter(r => r.stepId === now.id && r.taskId);
    const wait = rows.map(r => controlWaitWords(input.waitOf!(r.taskId!))).find(Boolean);
    if (wait) return `${where}: waiting. ${wait.text}.`;
  }
  // The person chose among the variants: the ones not chosen were their decision, and the run went on with the choice.
  const choice = chips.find(x => c.chosen.has(x.id));
  if (choice && now.state === "running" && index === chips.indexOf(choice) + 1) {
    const picked = c.chosen.get(choice.id)!;
    return `You chose ${picked.length === 1 ? "variant" : "variants"} ${picked.map(b => b.length === 1 ? b.toUpperCase() : b).join(", ")}, so the run went on to ${now.label}.`;
  }
  if (now.id === "system" && now.state === "running") return `${where}: opening the project and linking the design system. No boards yet.`;
  if (now.id === "variants" && now.state === "running") {
    const row = input.steps.filter(r => r.stepId === "variants" && r.branch !== undefined);
    const busy = latestFanoutRows(row).filter(r => !["done", "failed"].includes(r.status) && !stepAwaitsReview(r)).map(r => r.branch!);
    return `${where}: ${/^\d+ of \d+/.exec(now.detail ?? "")?.[0] ?? ""} branches done.${busy.length ? ` Branch${busy.length > 1 ? "es" : ""} ${busy.join(", ")} ${busy.length > 1 ? "are" : "is"} still drawing.` : ""}`;
  }
  if (now.state === "running" && now.detail && input.definition?.steps[now.id]?.type === "generate") return `${where}: running. Its plan has ${now.detail}.`;
  if (now.state === "failed") return `${where} failed. ${act("see why, then retry the step or stop the run")}`;
  if (!terminalRun(input) && (now.state === "done" || now.state === "answered" || now.state === "settled" || now.state === "skipped")) return `${where}: done. The next step has not started yet.`;
  return `${where}: ${now.state === "needs-you" ? "waiting on you" : now.state === "running" ? "running" : now.word.toLowerCase()}.`;
}
