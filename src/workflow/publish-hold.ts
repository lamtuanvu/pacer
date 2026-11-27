// Publishing backstop: a run the person approved for publishing is not done until that
// publication happened, whatever the graph or an agent reports. Only the `published`
// decision (recorded after the push, with a pull request) counts. While it is missing
// the engine asks the recorded approval step again, so the person can retry or stop.
import type { Ctx } from "../types";
import { listDecisions, stepsOfRun, workflowDatabase, type DecisionRow } from "./store";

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

/** A new waiting attempt of the approval step; null when one is already waiting. */
export function reopenApproval(ctx: Ctx, runId: string, stepId: string): number | null {
  const db = workflowDatabase(ctx);
  return db.transaction((): number | null => {
    const rows = stepsOfRun(ctx, runId).filter(s => s.stepId === stepId);
    if (rows.some(s => s.status === "waiting")) return null;
    const attempt = Math.max(0, ...rows.map(s => s.attempt)) + 1;
    db.query(`INSERT INTO workflow_steps(run_id, step_id, attempt, branch, task_id, status, result, error, started_at, ended_at, "trigger") VALUES (?, ?, ?, '', NULL, 'waiting', NULL, NULL, ?, NULL, ?)`)
      .run(runId, stepId, attempt, ctx.now, `${PUBLISH_HOLD_TRIGGER}${runId}/${stepId}#${attempt}`);
    return attempt;
  }).immediate();
}

export function isPublishHoldStep(ctx: Ctx, runId: string, stepId: string, attempt: number): boolean {
  return stepsOfRun(ctx, runId).some(s => s.stepId === stepId && s.attempt === attempt
    && (s.trigger?.startsWith(PUBLISH_HOLD_TRIGGER) ?? false));
}
