import { fanoutAttempt } from "./fanout";
import type { StepRow } from "./store";

/** Retries a step and branch allow before only a skip is left. */
export const MAX_STEP_RETRIES = 3;

/** Failed rows of this step/branch that were actually retried (a later attempt exists).
 *  Joined or dismissed failures set advancedAt without a successor and do not count.
 *  Fan-out retries are scoped to the same fan-out visit. */
export function realRetriesSpent(rows: readonly StepRow[], failed: StepRow): number {
  const visit = failed.branch !== undefined ? fanoutAttempt(failed) : undefined;
  return rows.filter(s => {
    if (s.stepId !== failed.stepId || s.branch !== failed.branch) return false;
    if (s.status !== "failed" || s.advancedAt === undefined) return false;
    if (visit !== undefined && fanoutAttempt(s) !== visit) return false;
    return rows.some(later =>
      later.stepId === s.stepId
      && later.branch === s.branch
      && later.attempt > s.attempt
      && (visit === undefined || fanoutAttempt(later) === visit),
    );
  }).length;
}

/** Whether this failed row's step and branch already used every real retry. */
export function stepRetriesSpent(rows: StepRow[], failed: StepRow): boolean {
  return realRetriesSpent(rows, failed) >= MAX_STEP_RETRIES;
}
