// A step marked `review: person` (a design run's variants and revisions): only the person accepts, rejects or sends back its work.
// Every entry that records a verdict on a task checks here first: the task.review and dispatch.review operations, `pacer review`,
// and the orchestrator's run grant. The person is the `human` participant (an app session, or a local terminal outside planner,
// executor and orchestrator sessions); anyone else is refused before anything is recorded or merged.
import type { Ctx } from "../types";
import { CoreError } from "../core/errors";
import { callerParticipant } from "../messaging/participants";
import { personReviewedStep } from "./review";

export const PERSON_REVIEW_REFUSAL = "Accepting, rejecting or sending back this step's work is the person's choice (the step says review: person). Agents, planners and the run's orchestrator cannot decide it; the person does, in the app or in their own terminal (pacer review <task> --accept|--reject).";

/** Whether the caller is the person. Never true for an orchestrator turn, a planner or an executor. */
export function callerIsPerson(ctx: Ctx, deps: { appAuthenticated?: boolean; participant?: string } = {}): boolean {
  try { return callerParticipant(ctx, deps).id === "human"; } catch { return false; }
}

/** Refuses a verdict on a `review: person` step's task from anyone but the person. */
export function assertPersonReview(ctx: Ctx, taskId: string, deps: { appAuthenticated?: boolean; participant?: string } = {}): void {
  if (!personReviewedStep(ctx, taskId)) return;
  if (!callerIsPerson(ctx, deps)) throw new CoreError("not_allowed", PERSON_REVIEW_REFUSAL);
}
