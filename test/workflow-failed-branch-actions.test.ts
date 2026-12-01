import { expect, test } from "bun:test";
import { failedBranchActions } from "../src/view-model/failed-branch";
import { MAX_STEP_RETRIES, realRetriesSpent, stepRetriesSpent } from "../src/workflow/retries";
import type { StepRow } from "../src/workflow/store";

function row(partial: Partial<StepRow> & Pick<StepRow, "stepId" | "attempt" | "status">): StepRow {
  return {
    runId: "r1",
    startedAt: 1,
    ...partial,
  } as StepRow;
}

test("failedBranchActions: superseded, dismissed, joined → none; open → skip always, retry under cap", () => {
  const openOrdinary = row({
    stepId: "check", attempt: 1, branch: "a", status: "failed", error: "boom",
  });
  const openHeld = row({
    stepId: "check", attempt: 1, branch: "b", status: "failed", error: "review rejected",
  });
  const running = row({ stepId: "check", attempt: 1, branch: "c", status: "running" });
  const rows = [openOrdinary, openHeld, running];
  expect(failedBranchActions(rows, openOrdinary)).toEqual({ retry: true, skip: true });
  expect(failedBranchActions(rows, openHeld)).toEqual({ retry: true, skip: true });

  const superseded = row({
    stepId: "check", attempt: 1, branch: "a", status: "failed", error: "boom", advancedAt: 10,
  });
  const later = row({ stepId: "check", attempt: 2, branch: "a", status: "running", trigger: "retry:1:r1/check/a#2" });
  expect(failedBranchActions([superseded, later], superseded)).toEqual({ retry: false, skip: false });

  // Superseded without advancedAt (retry already started) is also closed.
  const supersededBare = row({
    stepId: "check", attempt: 1, branch: "a", status: "failed", error: "boom",
  });
  expect(failedBranchActions([supersededBare, later], supersededBare)).toEqual({ retry: false, skip: false });

  // Non-fan-out superseded by a later attempt is closed even without advancedAt.
  const plainOld = row({ stepId: "work", attempt: 1, status: "failed", error: "boom" });
  const plainNew = row({
    stepId: "work", attempt: 2, status: "running", trigger: "retry:1:r1/work#2",
  });
  expect(failedBranchActions([plainOld, plainNew], plainOld)).toEqual({ retry: false, skip: false });

  const dismissed = row({
    stepId: "check", attempt: 1, branch: "a", status: "failed", error: "boom", advancedAt: 10,
  });
  expect(failedBranchActions([dismissed, openHeld, running], dismissed)).toEqual({ retry: false, skip: false });

  const joinedFail = row({
    stepId: "check", attempt: 1, branch: "a", status: "failed", error: "boom",
  });
  const join = row({ stepId: "check", attempt: 1, status: "done" });
  expect(failedBranchActions([joinedFail, join], joinedFail)).toEqual({ retry: false, skip: false });

  // Non-fan-out: tick may stamp advancedAt; retry/skip remain open.
  const plain = row({
    stepId: "work", attempt: 1, status: "failed", error: "boom", advancedAt: 10,
  });
  expect(failedBranchActions([plain], plain)).toEqual({ retry: true, skip: true });

  // Choose child still owes a publication: skip is refused; retry still follows the cap.
  expect(failedBranchActions([plain], { ...plain, skipBlockedByPublish: true }))
    .toEqual({ retry: true, skip: false });
});

test("realRetriesSpent counts only retried failures per fan-out visit; dismiss/join do not spend", () => {
  const visit1Fail = row({
    stepId: "check", attempt: 1, branch: "a", status: "failed", error: "boom", advancedAt: 10,
  });
  const visit1Retry = row({
    stepId: "check", attempt: 2, branch: "a", status: "failed", error: "boom",
    trigger: "retry:1:r1/check/a#2",
  });
  // Dismissed sibling failure in same visit (no later attempt).
  const dismissed = row({
    stepId: "check", attempt: 1, branch: "b", status: "failed", error: "boom", advancedAt: 11,
  });
  // Join-closed failure marked advanced without a successor.
  const joinedClosed = row({
    stepId: "check", attempt: 1, branch: "c", status: "failed", error: "left", advancedAt: 12,
  });
  const join = row({ stepId: "check", attempt: 1, status: "done" });
  const rows = [visit1Fail, visit1Retry, dismissed, joinedClosed, join];
  expect(realRetriesSpent(rows, visit1Retry)).toBe(1);
  expect(stepRetriesSpent(rows, visit1Retry)).toBe(false);

  // Cap: MAX_STEP_RETRIES retried failures in this visit.
  const capped: StepRow[] = [];
  for (let i = 1; i <= MAX_STEP_RETRIES + 1; i++) {
    capped.push(row({
      stepId: "check",
      attempt: i,
      branch: "a",
      status: "failed",
      error: "boom",
      ...(i <= MAX_STEP_RETRIES ? { advancedAt: i } : {}),
      ...(i > 1 ? { trigger: `retry:1:r1/check/a#${i}` } : {}),
    }));
  }
  expect(realRetriesSpent(capped, capped[MAX_STEP_RETRIES]!)).toBe(MAX_STEP_RETRIES);
  expect(stepRetriesSpent(capped, capped[MAX_STEP_RETRIES]!)).toBe(true);
  expect(failedBranchActions(capped, capped[MAX_STEP_RETRIES]!)).toEqual({ retry: false, skip: true });
  expect(failedBranchActions(capped, { ...capped[MAX_STEP_RETRIES]!, skipBlockedByPublish: true }))
    .toEqual({ retry: false, skip: false });

  // Two real retries plus an advanced current non-fan-out row: still under the cap, retry stays open.
  const prior1 = row({
    stepId: "work", attempt: 1, status: "failed", error: "boom", advancedAt: 1,
  });
  const prior2 = row({
    stepId: "work", attempt: 2, status: "failed", error: "boom",
    trigger: "retry:1:r1/work#2", advancedAt: 2,
  });
  const currentAdvanced = row({
    stepId: "work", attempt: 3, status: "failed", error: "boom",
    trigger: "retry:1:r1/work#3", advancedAt: 3,
  });
  const underCap = [prior1, prior2, currentAdvanced];
  expect(realRetriesSpent(underCap, currentAdvanced)).toBe(2);
  expect(stepRetriesSpent(underCap, currentAdvanced)).toBe(false);
  expect(failedBranchActions(underCap, currentAdvanced)).toEqual({ retry: true, skip: true });

  // Prior visit's retries do not spend the new visit's budget.
  const prior = row({
    stepId: "check", attempt: 1, branch: "a", status: "failed", error: "old", advancedAt: 1,
  });
  const priorRetry = row({
    stepId: "check", attempt: 2, branch: "a", status: "failed", error: "old",
    trigger: "retry:1:r1/check/a#2", advancedAt: 2,
  });
  const visit2 = row({
    stepId: "check", attempt: 3, branch: "a", status: "failed", error: "new",
  });
  const across = [prior, priorRetry, visit2];
  expect(realRetriesSpent(across, visit2)).toBe(0);
  expect(failedBranchActions(across, visit2)).toEqual({ retry: true, skip: true });
});

test("one open branch at the retry cap stays skippable while a sibling may still retry", () => {
  const capped: StepRow[] = [];
  for (let i = 1; i <= MAX_STEP_RETRIES + 1; i++) {
    capped.push(row({
      stepId: "check",
      attempt: i,
      branch: "a",
      status: "failed",
      error: "boom",
      ...(i <= MAX_STEP_RETRIES ? { advancedAt: i } : {}),
      ...(i > 1 ? { trigger: `retry:1:r1/check/a#${i}` } : {}),
    }));
  }
  const openB = row({
    stepId: "check", attempt: 1, branch: "b", status: "failed", error: "boom",
  });
  const rows = [...capped, openB];
  expect(failedBranchActions(rows, capped[MAX_STEP_RETRIES]!)).toEqual({ retry: false, skip: true });
  expect(failedBranchActions(rows, openB)).toEqual({ retry: true, skip: true });
});
