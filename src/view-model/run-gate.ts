/** Workflow review-gate items and verdict results, in the words every surface uses. Framework-free. */
import type { AttentionItem } from "../attention/types";
import { awaitsVerdict } from "./runs";
import { mergeConflictStatus, stepReviewStatus, taskStatus, type Status, type TaskStatusInput } from "./words";

/** What accepting does: an ordinary task, and a workflow code step. */
export const RECORD_ONLY_WORDS = "Accept records the verdict; you merge the branch.";
export const MERGE_ON_ACCEPT_WORDS = "Accepting merges the changes into the run branch.";

type Items = readonly AttentionItem[] | undefined;
/** The gate item about this task: a step under review or in conflict, or a branch conflict's record. */
export const gateFor = (attention: Items, taskId: string): AttentionItem | undefined =>
  attention?.find(item => item.gate && item.taskId === taskId);
/** The gate item whose conflict this task records. A record is not work: nothing runs it and it asks nothing. */
export const conflictRecordFor = (attention: Items, taskId: string): AttentionItem | undefined =>
  attention?.find(item => item.gate?.recordId === taskId);
/** A task a gate holds, itself or as its conflict record: it cannot be dismissed. */
export const holdsTask = (attention: Items, taskId: string): boolean =>
  !!gateFor(attention, taskId) || !!conflictRecordFor(attention, taskId);
/** Whether an attention item may be dismissed: not a gate, and not about a held task. */
export const canDismiss = (attention: Items, item: { id: string; taskId?: string }): boolean =>
  !isReviewGate(item.id) && !(item.taskId && holdsTask(attention, item.taskId));
/** What a gate says about a task, when one holds it: a conflict record asks nothing. */
export function gateStatus(attention: Items, task: TaskStatusInput & { id: string }): Status | undefined {
  if (conflictRecordFor(attention, task.id) && task.state === "needs_input") return mergeConflictStatus;
  const gate = task.review ? undefined : gateFor(attention, task.id)?.gate?.kind;
  return gate === "step_conflict" ? mergeConflictStatus : gate === "step_review" ? stepReviewStatus : undefined;
}
/** A task's status in its lists and pages: what a gate holds up beats "completed". */
export const taskStatusIn = (attention: Items, task: TaskStatusInput & { id: string }): Status =>
  gateStatus(attention, task) ?? taskStatus(task);
const VERDICT_SAID: Record<string, string> = { accept: "Accepted.", reject: "Rejected.", send_back: "Sent back." };
/** What to announce once a verdict is recorded; null for any other action. */
export function verdictAnnouncement(action: { label?: string; op: string; params: Record<string, unknown> }): string | null {
  if (action.op === "dispatch.review") return action.params.accepted === true ? VERDICT_SAID.accept! : VERDICT_SAID.reject!;
  const verdict = action.op === "task.review" ? String(action.params.verdict) : "";
  return Object.hasOwn(VERDICT_SAID, verdict) ? VERDICT_SAID[verdict]! : null;
}
/** What to announce for Needs-you / run-view actions after they take effect (R2). */
export function actionAnnouncement(action: { label?: string; op: string; params: Record<string, unknown> }): string | null {
  const verdict = verdictAnnouncement(action);
  if (verdict) return verdict;
  if (action.op === "question.answer") {
    const answer = String(action.params.answer ?? "").trim();
    return answer ? `Answered ${answer}.` : "Answer submitted.";
  }
  if (action.op === "step.retry") return "Retrying the step.";
  if (action.op === "step.skip") {
    const step = typeof action.params.step === "string" ? action.params.step : "";
    const branch = typeof action.params.branch === "string" ? action.params.branch : "";
    const named = step ? (branch ? `${step}/${branch}` : step) : "";
    const dismiss = /dismiss/i.test(action.label ?? "");
    if (dismiss) return named ? `Failure dismissed: ${named}.` : "Failure dismissed.";
    return "Skipping the step.";
  }
  if (action.op === "run.retry_orchestrator") return "Retrying the planner.";
  if (action.op === "run.stop") return "Stopped the run.";
  return null;
}
/** The tasks of a run's steps whose merge conflicted. */
export const conflictedTasks = (attention: Items): Set<string> =>
  new Set((attention ?? []).flatMap(item => item.gate?.kind === "step_conflict" && item.taskId ? [item.taskId] : []));
/** What a run's gates ask of the person, short enough for the board's two-line note;
 *  null when none is open. */
export function runGateNote(runId: string, attention: readonly { run?: { id: string }; gate?: { kind: string } }[] | undefined): string | null {
  const kinds = new Set((attention ?? []).flatMap(item => item.gate && item.run?.id === runId ? [item.gate.kind] : []));
  if (kinds.has("step_conflict") || kinds.has("branch_conflict")) return "A conflict waits for you";
  if (kinds.has("adoption")) return "The run is blocked";
  return kinds.has("step_review") ? "A review waits for you" : null;
}
/** What the run-level words read of an attention item. */
type RunItems = readonly { id: string; kind: string; run?: { id: string }; gate?: { kind: string; reviewer?: string }; question?: unknown }[] | undefined;
/** An item of the run that only the person's action moves, besides its questions and reviews. */
const needsPerson = (item: NonNullable<RunItems>[number]) =>
  item.kind === "orchestrator_failed" || item.kind === "publish_hold"
  || item.gate?.kind === "branch_conflict" || item.id.startsWith("budget_spent:");
/**
 * What a run waits on, for every surface: an open question for the person, then a review, then anything else only
 * the person can move (a failed step, a blocked planner, a conflict, a spent budget), then the service's own word.
 * `openQuestion` is the screen's own reading of the run's questions; without it the attention items speak.
 */
export function runWaitsOn(run: { id: string; status?: string; waitsOn?: string }, attention: RunItems, openQuestion = false): string {
  const own = (attention ?? []).filter(item => item.run?.id === run.id);
  if (openQuestion || own.some(item => item.kind === "question" && item.question)) return "you";
  // A verdict only the person may give (a `review: person` step, such as choosing a design variant) waits on the person, not on the planner.
  if (awaitsVerdict(run.id, attention)) return own.some(item => item.gate?.kind === "step_review" && item.gate.reviewer !== "person") || own.some(item => item.gate?.kind === "step_conflict") ? "review" : "you";
  if (own.some(needsPerson)) return "you";
  if (run.waitsOn && run.waitsOn !== "nothing") return run.waitsOn;
  if (run.status === "waiting") return "orchestrator";
  return run.waitsOn ?? "-";
}
/** What the Live board's You station says; it never says nothing waits where `waitsOn` names the person. */
export function runPersonNote(runId: string, attention: RunItems, waitsOn?: string, openQuestion = false): string {
  const own = (attention ?? []).filter(item => item.run?.id === runId);
  if (openQuestion || own.some(item => item.kind === "question" && item.question)) return "A question waits for you";
  const gate = runGateNote(runId, attention);
  if (gate) return gate;
  if (own.some(item => item.id.startsWith("step_failed:") || item.id.startsWith("missing_tool:"))) return "A failed step waits for you";
  if (own.some(item => item.id.startsWith("budget_spent:"))) return "The planning budget waits for you";
  if (own.some(item => item.kind === "orchestrator_failed")) return "The planner waits for you";
  return waitsOn === "you" || waitsOn === "person" ? "This run waits for you" : "Nothing waits on you";
}
/** Said when an accepted action's row never changes and its choices work again. */
export const UNCHANGED_WORDS = "Nothing has changed yet. You can try again.";
/** Said when a refused action's row is still waiting: nothing handled it, so the person can press again. */
export const NOT_APPLIED_WORDS = "That wasn't applied. You can try again.";
export const acceptWords = (item: AttentionItem | undefined): string => item?.gate ? MERGE_ON_ACCEPT_WORDS : RECORD_ONLY_WORDS;
export const isConflictGate = (item: AttentionItem | undefined): boolean =>
  item?.gate?.kind === "step_conflict" || item?.gate?.kind === "branch_conflict";

/**
 * A review gate is not dismissible and cannot be snoozed: hiding it would take away
 * the only offer to accept, send back or resolve, and dismissing its item would
 * dismiss the task under review. It clears when the work is decided.
 */
export const isReviewGate = (id: string): boolean => id.startsWith("run_review:");
export const REVIEW_GATE_STAYS = "This item stays until the work is decided: it cannot be dismissed or snoozed.";

/** A call that succeeded without doing what was asked, such as an accept that conflicts. */
export class OutcomeError extends Error {}

/** Why a call that answered successfully did nothing; null when it did what was asked. */
export function outcomeProblem(op: string, result: unknown): string | null {
  const r = result as { merge?: unknown; ok?: unknown } | null | undefined;
  if (!r || r.merge !== "conflict") return null;
  if (op === "task.review" || op === "dispatch.review") {
    return "Not accepted: the changes conflict with the run branch, so nothing was merged and no verdict was recorded. Send the task back to resolve it, or merge the run branch in its worktree and commit, then accept.";
  }
  if (op === "run.sync_base") {
    return "The update still conflicts, so nothing was merged. Resolve it with the commands on the conflict item, then accept the resolution.";
  }
  return null;
}

const SHORT: Record<string, string> = {
  "Send back to resolve": "Send back", "Try the update again": "Try again",
  "Accept the resolution": "Accept", "Open run": "Details",
};
/** A narrow surface's wording for a gate action, never a cut-off phrase. */
export const shortActionLabel = (label: string): string | undefined => Object.hasOwn(SHORT, label) ? SHORT[label] : undefined;
