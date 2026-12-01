// Publishing backstop: a run the person approved for publishing is not done until that
// publication happened, whatever the graph or an agent reports. Only the `published`
// decision (recorded after the push, with a pull request) counts. While it is missing
// the engine asks the recorded approval step again, so the person can retry or stop.
import type { Ctx } from "../types";
import { canAutoDecide } from "./auto";
import type { HumanStep } from "./schema";
import {
  getDefinition,
  getRun,
  insertQuestion,
  listDecisions,
  rootRunId,
  stepsOfRun,
  workflowDatabase,
  type DecisionRow,
  type QuestionRow,
  type RunRow,
  type StepRow,
} from "./store";
import { failedBranchActions as failedBranchActionsView } from "../view-model/failed-branch";
import { stepRetriesSpent } from "./retries";
import { chooseStepChildRunId } from "./wakeups";

/** Marks the step rows the backstop opened, for the attention item (mirrored in Rust). */
export const PUBLISH_HOLD_TRIGGER = "publish-hold:";

/** Prefixed to the approval step's own question while the run is held. */
export const PUBLISH_HOLD_PREFACE = "Publishing did not happen, so this run cannot finish. Approve to publish again, or stop the run.";

/** Parse `tip=<sha>` from a publish_approved or published reason. */
export function approvedTipFromReason(reason: string): string | null {
  const m = /\btip=([0-9a-f]{40,64})\b/i.exec(reason);
  return m?.[1]?.toLowerCase() ?? null;
}

// The rule, over the run tree of one root (choose_workflow children only;
// generated children are not part of it):
//
// - Debt. A run owes when the person's latest `publish_approved` on it is not
//   answered by a `published` decision (one recorded after it, or naming its tip).
// - Ownership. The child the latest attempt of a choose step chose always belongs
//   to the parent's tree. A child an earlier attempt chose (superseded) still
//   belongs to it until a later child of the same step is *satisfied*: its own
//   tree owes nothing and some run in that tree (the replacement itself included)
//   has a person approval answered by a publication. Draft opt-in alone, or a
//   replacement that publishes nothing, never discharges a superseded debt.
// - Done. A run never reads done while its tree owes (patchRun guard, finishRun).
// - Stuck. A tree owes and is idle: no live run in the whole root tree has work
//   under way (a running task, a waiting question, a choose step still to be
//   chosen; a generate step counts only while its generated child does). Then every live run in it with an open failed step shows
//   `publish_hold` (Stop run, or retry). While anything in the tree is busy,
//   nothing is shown and nothing is failed for a publish debt.
// - Dead end. In an idle tree, a choose step whose retries are used up, and one of
//   whose own children ended owing, can never be discharged: that run fails with
//   the publish reason. Its parent's choose step then fails, and may retry.

/** Whether the publish approval at `at` is answered by a publication. */
function approvalAnswered(decisions: DecisionRow[], at: number): boolean {
  const tip = approvedTipFromReason(decisions[at]!.reason);
  return decisions.some((d, i) => d.kind === "published"
    && (i > at || (tip !== null && approvedTipFromReason(d.reason) === tip)));
}

const isPersonApproval = (d: DecisionRow) => d.kind === "publish_approved" && d.actor === "person";

/** The person's latest publish approval that no publication answers: none recorded
 *  since it, and none of the tip it approved. Null when nothing is owed. */
export function unpublishedApproval(ctx: Ctx, runId: string): DecisionRow | null {
  const decisions = listDecisions(ctx, runId);
  let at = decisions.length - 1;
  while (at >= 0 && !isPersonApproval(decisions[at]!)) at--;
  if (at < 0) return null;
  return approvalAnswered(decisions, at) ? null : decisions[at]!;
}

/** Whether a person approval on this run was answered by a publication. */
function hasApprovedPublication(ctx: Ctx, runId: string): boolean {
  const decisions = listDecisions(ctx, runId);
  return decisions.some((d, i) => isPersonApproval(d) && approvalAnswered(decisions, i));
}

function definitionOf(ctx: Ctx, run: RunRow) {
  return getDefinition(ctx, `${run.workflow}@${run.version}`) ?? getDefinition(ctx, run.workflow);
}

/** Every child each choose_workflow step of this run chose, oldest attempt first. */
function chosenByStep(ctx: Ctx, run: RunRow): Map<string, string[]> {
  const def = definitionOf(ctx, run);
  const out = new Map<string, string[]>();
  if (!def) return out;
  const rows = stepsOfRun(ctx, run.id)
    .filter(s => def.steps[s.stepId]?.type === "choose_workflow")
    .sort((a, b) => a.attempt - b.attempt);
  for (const s of rows) {
    const id = chooseStepChildRunId(s.result);
    if (!id) continue;
    const list = out.get(s.stepId) ?? [];
    if (!list.includes(id)) list.push(id);
    out.set(s.stepId, list);
  }
  return out;
}

/** The children of one choose step that belong to the parent's tree: the current
 *  one, and each superseded one no later child has satisfied. */
function ownedOfStep(ctx: Ctx, chosen: string[]): string[] {
  return chosen.filter((id, i) => i === chosen.length - 1
    || !chosen.slice(i + 1).some(later => satisfied(ctx, later)));
}

/** Owned choose_workflow children of a run, per step. */
function ownedChildren(ctx: Ctx, runId: string): Array<{ stepId: string; id: string }> {
  const run = getRun(ctx, runId);
  if (!run) return [];
  const out: Array<{ stepId: string; id: string }> = [];
  for (const [stepId, chosen] of chosenByStep(ctx, run)) {
    for (const id of ownedOfStep(ctx, chosen)) {
      const child = getRun(ctx, id);
      if (child?.parentRunId === runId) out.push({ stepId, id });
    }
  }
  return out;
}

/** This run and its owned choose descendants. */
function ownedTree(ctx: Ctx, runId: string): string[] {
  return [runId, ...ownedChildren(ctx, runId).flatMap(c => ownedTree(ctx, c.id))];
}

/** A replacement discharges a superseded child's debt: its tree owes nothing and
 *  a run in it (itself included) published under a person approval. */
function satisfied(ctx: Ctx, runId: string): boolean {
  return unpublishedApprovalInTree(ctx, runId) === null
    && ownedTree(ctx, runId).some(id => hasApprovedPublication(ctx, id));
}

/** An owed publish approval on this run or an owned chosen descendant. Used by the
 *  done/skip backstop so neither can leave a publication owed. */
export function unpublishedApprovalInTree(ctx: Ctx, runId: string): DecisionRow | null {
  const own = unpublishedApproval(ctx, runId);
  if (own) return own;
  for (const child of ownedChildren(ctx, runId)) {
    const found = unpublishedApprovalInTree(ctx, child.id);
    if (found) return found;
  }
  return null;
}

/** Whether skipping this failed row is refused because its stamped choose child
 *  still owes a publication (the same gate `skipFailedStep` used to check alone). */
export function chooseSkipBlockedByPublish(ctx: Ctx, row: { result?: unknown }): boolean {
  const childId = chooseStepChildRunId(row.result);
  return !!childId && unpublishedApprovalInTree(ctx, childId) !== null;
}

export type ReopenApprovalHold = { attempt: number; question: QuestionRow };

/** Insert the waiting hold step and its question in one immediate transaction, after
 *  re-checking that the run is still live and the approval is still owed. Null when
 *  a waiting attempt already exists, nothing is owed, or the run is terminal. */
export function reopenApprovalHold(
  ctx: Ctx,
  runId: string,
  stepId: string,
  stepDef: HumanStep,
): ReopenApprovalHold | null {
  const db = workflowDatabase(ctx);
  return db.transaction((): ReopenApprovalHold | null => {
    const runRow = db.query<{ status: string }, [string]>(
      "SELECT status FROM workflow_runs WHERE id = ?",
    ).get(runId);
    if (!runRow || (runRow.status !== "running" && runRow.status !== "waiting")) return null;
    if (!unpublishedApproval(ctx, runId)) return null;
    const rows = stepsOfRun(ctx, runId).filter(s => s.stepId === stepId);
    if (rows.some(s => s.status === "waiting")) return null;
    const attempt = Math.max(0, ...rows.map(s => s.attempt)) + 1;
    db.query(`INSERT INTO workflow_steps(run_id, step_id, attempt, branch, task_id, status, result, error, started_at, ended_at, "trigger") VALUES (?, ?, ?, '', NULL, 'waiting', NULL, NULL, ?, NULL, ?)`)
      .run(runId, stepId, attempt, ctx.now, `${PUBLISH_HOLD_TRIGGER}${runId}/${stepId}#${attempt}`);
    const run = getRun(ctx, runId);
    if (!run) return null;
    const root = getRun(ctx, rootRunId(ctx, run.id)) ?? run;
    const answerer = canAutoDecide(root, stepId, stepDef) ? "orchestrator" : "person";
    const answerType = stepDef.question.kind;
    const options = stepDef.question.options?.map(value => ({ value }));
    const question = insertQuestion(ctx, {
      runId: run.id,
      stepId,
      attempt,
      askerKind: "human_step",
      text: `${PUBLISH_HOLD_PREFACE} ${stepDef.question.text}`,
      answerType,
      ...(options && options.length > 0 ? { options } : {}),
      blocks: "step",
      answerer,
    });
    return { attempt, question };
  }).immediate();
}

export function isPublishHoldStep(ctx: Ctx, runId: string, stepId: string, attempt: number): boolean {
  return stepsOfRun(ctx, runId).some(s => s.stepId === stepId && s.attempt === attempt
    && (s.trigger?.startsWith(PUBLISH_HOLD_TRIGGER) ?? false));
}

const isLive = (run: RunRow | null | undefined): run is RunRow =>
  !!run && (run.status === "running" || run.status === "waiting");

/** Latest attempt of each step (and fan-out branch) whose status is failed. */
function openFailedRows(ctx: Ctx, runId: string): StepRow[] {
  const latest = new Map<string, StepRow>();
  for (const s of stepsOfRun(ctx, runId)) {
    const key = `${s.stepId}\u0000${s.branch ?? ""}`;
    const prior = latest.get(key);
    if (!prior || s.attempt > prior.attempt) latest.set(key, s);
  }
  return [...latest.values()].filter(s => s.status === "failed");
}

/** Every run under this root (choose and generated children), live or not. */
function treeRuns(ctx: Ctx, rootId: string): RunRow[] {
  const db = workflowDatabase(ctx);
  const out: RunRow[] = [];
  const queue = [rootId];
  while (queue.length > 0) {
    const run = getRun(ctx, queue.shift()!);
    if (!run) continue;
    out.push(run);
    for (const { id } of db.query<{ id: string }, [string]>(
      "SELECT id FROM workflow_runs WHERE parent_run_id = ? ORDER BY created_at, id",
    ).all(run.id)) queue.push(id);
  }
  return out;
}

/** A live run has work under way: a running or waiting step, other than a choose
 *  step whose chosen child is still live (that child is judged itself) and a
 *  generate step whose live generated child has nothing under way (that child is
 *  not in the tree, so it is judged here). A live run with no such step and no
 *  failed step is between steps, which also counts. An open planner question on
 *  any step of this run (including a failed one) also counts, so a publish dead
 *  end does not withdraw it. */
function busy(ctx: Ctx, run: RunRow): boolean {
  const def = definitionOf(ctx, run);
  const open = stepsOfRun(ctx, run.id).filter(s => s.status === "running" || s.status === "waiting");
  const work = open.filter(s => {
    const type = def?.steps[s.stepId]?.type;
    if (type !== "choose_workflow" && type !== "generate") return true;
    const childId = chooseStepChildRunId(s.result);
    const child = childId ? getRun(ctx, childId) : null;
    if (!child || !isLive(child)) return true;
    // A failure the engine has not advanced yet may be about to be handed to a replan.
    return type === "generate" && (busy(ctx, child)
      || stepsOfRun(ctx, child.id).some(r => r.status === "failed" && !r.advancedAt));
  });
  if (work.length > 0) return true;
  // Planner-answered questions (answerer=orchestrator) and the planner's own
  // blocking asks to the person (asker_kind=orchestrator) both count as work, so
  // a publish dead end does not withdraw them.
  const openPlannerAsk = workflowDatabase(ctx).query(
    `SELECT 1 FROM workflow_questions
     WHERE run_id = ? AND status = 'open'
       AND (answerer = 'orchestrator'
            OR (asker_kind = 'orchestrator' AND blocks IN ('step', 'branch')))
     LIMIT 1`,
  ).get(run.id);
  if (openPlannerAsk) return true;
  return open.length === 0 && openFailedRows(ctx, run.id).length === 0;
}

/** Whether nothing in the root's tree is under way and the tree owes a publication. */
function stuckTree(ctx: Ctx, rootId: string): RunRow[] | null {
  const live = treeRuns(ctx, rootId).filter(isLive);
  if (live.length === 0 || live.some(run => busy(ctx, run))) return null;
  return unpublishedApprovalInTree(ctx, rootId) ? live : null;
}

export type PublishHold = { run: RunRow; failed: StepRow[]; retryable: boolean };

/** The `publish_hold` items: in each stuck root tree, every live run with an open
 *  failed step. Empty while anything in that tree is under way. */
export function publishHolds(ctx: Ctx, live: RunRow[]): PublishHold[] {
  const roots = new Set(live.map(run => rootRunId(ctx, run.id)));
  const out: PublishHold[] = [];
  for (const rootId of roots) {
    for (const run of stuckTree(ctx, rootId) ?? []) {
      const failed = openFailedRows(ctx, run.id);
      if (failed.length === 0) continue;
      const rows = stepsOfRun(ctx, run.id);
      // Same shared rule as engine skip/retry: joined/dismissed/cap-spent rows are not retryable.
      const retryable = failed.some(s => failedBranchActionsView(rows, {
        ...s,
        skipBlockedByPublish: chooseSkipBlockedByPublish(ctx, s),
      }).retry);
      out.push({ run, failed, retryable });
    }
  }
  return out;
}

/** Choose steps of this run that are dead ends: the tree is stuck, the step's
 *  latest attempt failed with its retries used up, and one of its own children
 *  ended owing, which only a later attempt of this step could discharge. */
export function choosePublishDeadEnds(ctx: Ctx, runId: string): string[] {
  const run = getRun(ctx, runId);
  if (!isLive(run)) return [];
  const def = definitionOf(ctx, run);
  if (!def) return [];
  const rows = stepsOfRun(ctx, runId);
  const failed = openFailedRows(ctx, runId)
    .filter(s => def.steps[s.stepId]?.type === "choose_workflow" && stepRetriesSpent(rows, s));
  if (failed.length === 0 || !stuckTree(ctx, rootRunId(ctx, runId))) return [];
  const owned = ownedChildren(ctx, runId);
  return failed.map(s => s.stepId).filter(stepId => owned.some(c => {
    if (c.stepId !== stepId) return false;
    const child = getRun(ctx, c.id);
    return !isLive(child) && unpublishedApprovalInTree(ctx, c.id) !== null;
  }));
}
