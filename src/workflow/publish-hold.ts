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
} from "./store";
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

/** The person's latest publish approval that no publication answers: none recorded
 *  since it, and none of the tip it approved. Null when nothing is owed. */
export function unpublishedApproval(ctx: Ctx, runId: string): DecisionRow | null {
  const decisions = listDecisions(ctx, runId);
  let at = decisions.length - 1;
  while (at >= 0 && !(decisions[at]!.kind === "publish_approved" && decisions[at]!.actor === "person")) at--;
  if (at < 0) return null;
  const approval = decisions[at]!;
  const tip = approvedTipFromReason(approval.reason);
  const published = decisions.some((d, i) => d.kind === "published"
    && (i > at || (tip !== null && approvedTipFromReason(d.reason) === tip)));
  return published ? null : approval;
}

/** Direct choose_workflow children that currently owe scrutiny, oldest first.
 *  Generated children are excluded. A retry of a choose step supersedes the
 *  earlier attempt's child, so the child stamped on the current (highest
 *  attempt) step row owns the step. A superseded child's owed publication is
 *  discharged only when a later child of the same step has recorded a
 *  publication (and owes nothing itself); until then the superseded debt is
 *  still owed, so the root never reads done with an approval unmet. */
function chooseChildren(ctx: Ctx, parentId: string): RunRow[] {
  const parent = getRun(ctx, parentId);
  if (!parent) return [];
  const def = getDefinition(ctx, `${parent.workflow}@${parent.version}`) ?? getDefinition(ctx, parent.workflow);
  if (!def) return [];
  const owned = new Set<string>();
  for (const stepId of Object.keys(def.steps)) {
    if (def.steps[stepId]?.type !== "choose_workflow") continue;
    // Every child the step chose across attempts, oldest first.
    const chosen: Array<{ attempt: number; id: string }> = [];
    for (const s of stepsOfRun(ctx, parentId)) {
      if (s.stepId !== stepId) continue;
      const id = chooseStepChildRunId(s.result);
      if (id) chosen.push({ attempt: s.attempt, id });
    }
    chosen.sort((a, b) => a.attempt - b.attempt);
    const current = chosen.at(-1);
    if (!current) continue;
    // The current owner always owes. A superseded child is discharged only when
    // a later child of the same step has recorded a publication and owes
    // nothing itself; otherwise its debt is kept so a replacement that
    // publishes nothing, fails, is skipped or is stopped cannot clear it.
    for (let i = 0; i < chosen.length; i++) {
      const c = chosen[i]!;
      if (i === chosen.length - 1) { owned.add(c.id); continue; }
      const discharged = chosen.slice(i + 1).some(l => publishedAndUnencumbered(ctx, l.id));
      if (!discharged) owned.add(c.id);
    }
  }
  return workflowDatabase(ctx).query<{ id: string }, [string]>(
    "SELECT id FROM workflow_runs WHERE parent_run_id = ? ORDER BY created_at, id",
  ).all(parentId)
    .map(({ id }) => getRun(ctx, id))
    .filter((child): child is RunRow => !!child && !!child.parentStep
      && def.steps[child.parentStep]?.type === "choose_workflow"
      && owned.has(child.id));
}

/** Whether this run's choose tree has a publication that answered a person
 *  approval and owes nothing. Draft opt-in alone never discharges a superseded
 *  child's person approval; a nested router's child that published under approval
 *  does. */
function publishedAndUnencumbered(ctx: Ctx, runId: string): boolean {
  return personPublicationSatisfied(ctx, runId);
}

/** A person `publish_approved` answered by a `published` decision on this run or
 *  a chosen descendant, with no unpaid approval left on this run or any owned
 *  chosen child. Every owned child must be unencumbered; one satisfied sibling
 *  does not clear another's debt. */
function personPublicationSatisfied(ctx: Ctx, runId: string): boolean {
  if (unpublishedApproval(ctx, runId) !== null) return false;
  const children = chooseChildren(ctx, runId);
  if (children.length > 0) {
    return children.every(child => personPublicationSatisfied(ctx, child.id));
  }
  const decisions = listDecisions(ctx, runId);
  const hadPerson = decisions.some(d => d.kind === "publish_approved" && d.actor === "person");
  const hasPublished = decisions.some(d => d.kind === "published");
  return hadPerson && hasPublished;
}
/** An owed publish approval on this run or a non-generated chosen descendant.
 *  Used by the done/skip backstop so skipping a choose cannot leave a child owed. */
export function unpublishedApprovalInTree(ctx: Ctx, runId: string): DecisionRow | null {
  const own = unpublishedApproval(ctx, runId);
  if (own) return own;
  for (const child of chooseChildren(ctx, runId)) {
    const found = unpublishedApprovalInTree(ctx, child.id);
    if (found) return found;
  }
  return null;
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

/** Cap on step.retry for a choose (and other) step — mirrored in engine retry. */
export const MAX_STEP_RETRIES = 3;

/** How many times this step has failed (each failed attempt), for the retry cap.
 *  Counting advancedAt rows under-counts when the tick stamps a failure before
 *  retry, which made the documented 3 retries effectively 2. */
export function failedAttemptCount(ctx: Ctx, runId: string, stepId: string, branch?: string): number {
  return stepsOfRun(ctx, runId).filter(s =>
    s.stepId === stepId
    && s.status === "failed"
    && (branch === undefined ? s.branch === undefined : s.branch === branch),
  ).length;
}

/** Open failed choose_workflow steps while the run's root tree still owes a
 *  publication. The debt may sit on a superseded child; the current child need
 *  not owe. A healthy replacement that is waiting or running is not open. */
export function openChoosePublishFailures(ctx: Ctx, runId: string): Array<{ stepId: string; canRetry: boolean }> {
  const run = getRun(ctx, runId);
  if (!run || (run.status !== "running" && run.status !== "waiting")) return [];
  // Superseded debt can sit under the root while this run's own tree looks clear.
  const rootId = rootRunId(ctx, runId);
  if (!unpublishedApprovalInTree(ctx, rootId)) return [];
  const def = getDefinition(ctx, `${run.workflow}@${run.version}`) ?? getDefinition(ctx, run.workflow);
  if (!def) return [];
  const out: Array<{ stepId: string; canRetry: boolean }> = [];
  for (const stepId of Object.keys(def.steps)) {
    if (def.steps[stepId]?.type !== "choose_workflow") continue;
    const rows = stepsOfRun(ctx, runId).filter(s => s.stepId === stepId);
    const latest = rows.reduce<(typeof rows)[number] | null>((best, s) =>
      !best || s.attempt > best.attempt ? s : best, null);
    if (!latest || latest.status !== "failed") continue;
    // Initial failure + MAX_STEP_RETRIES retries ⇒ fail on the next exhaustion.
    out.push({
      stepId,
      canRetry: failedAttemptCount(ctx, runId, stepId) <= MAX_STEP_RETRIES,
    });
  }
  return out;
}
