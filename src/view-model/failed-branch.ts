/** What retry/skip may do with a failed step row. Pure; shared by engine, wakes,
 *  attention, run show and clients (ARCH-1). */
import { fanoutAttempt } from "../workflow/fanout";
import { stepRetriesSpent } from "../workflow/retries";

/** Fields the branch-action rule reads from a step row (wire or store). */
export type FailedBranchRow = {
  stepId: string;
  attempt: number;
  branch?: string;
  status: string;
  advancedAt?: number;
  trigger?: string;
  error?: string;
  /** When true, skip is refused: this choose step's child still owes a publication. */
  skipBlockedByPublish?: boolean;
};

/** Whether the fan-out attempt `row` belongs to already has its join row. */
export function fanoutJoined(rows: readonly FailedBranchRow[], row: FailedBranchRow): boolean {
  const attempt = fanoutAttempt(row);
  return rows.some(j => j.branch === undefined && j.stepId === row.stepId && j.attempt === attempt);
}

/** What the person or planner may do with a failed step row: retry and/or skip.
 *  Single source for ops, wakes, attention, run show and terminal/web views.
 *
 *  - Superseded rows, and fan-out rows whose join has passed or that were
 *    dismissed / join-closed (advancedAt without a later attempt): neither.
 *  - Non-fan-out failures stay actionable even when the tick stamped advancedAt
 *    after handling the settlement (that stamp is not a dismiss).
 *  - Join still open (or a non-fan-out failure), latest failed attempt: skip
 *    unless a choose child's tree still owes a publication; retry while real
 *    retries for this visit are under the cap.
 *  - Skip of a held (review-rejected) fan-out branch goes through the join; skip
 *    of an ordinary failed branch only dismisses it (engine). */
export function failedBranchActions(
  rows: readonly FailedBranchRow[],
  row: FailedBranchRow,
): { retry: boolean; skip: boolean } {
  if (row.status !== "failed") return { retry: false, skip: false };
  if (rows.some(s =>
    s.stepId === row.stepId
    && s.branch === row.branch
    && s.attempt > row.attempt,
  )) {
    return { retry: false, skip: false };
  }
  // Fan-out only: advancedAt without a successor means dismissed or join-closed.
  // Non-fan-out rows get advancedAt from the tick after settlement and stay open.
  if (row.branch !== undefined && row.advancedAt !== undefined) {
    return { retry: false, skip: false };
  }
  if (row.branch !== undefined && fanoutJoined(rows, row)) {
    return { retry: false, skip: false };
  }
  return {
    retry: !stepRetriesSpent(rows, row),
    skip: !row.skipBlockedByPublish,
  };
}

/** True when retry or skip is still open for this failed row. */
export function isActionableFailedStep(rows: readonly FailedBranchRow[], row: FailedBranchRow): boolean {
  const actions = failedBranchActions(rows, row);
  return actions.retry || actions.skip;
}

/** True when skip is allowed for this failed row (see failedBranchActions). */
export function isSkippableFailedStep(rows: readonly FailedBranchRow[], row: FailedBranchRow): boolean {
  return failedBranchActions(rows, row).skip;
}
