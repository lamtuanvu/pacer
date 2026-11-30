/** Run actions offered by an attention item, read again just before they are sent. Framework-free. */
import type { Action } from "../attention/types";

/** Attention operations that carry the run's revision. */
const RUN_REV_OPS = new Set(["step.retry", "step.skip", "run.retry_orchestrator", "run.stop", "run.set_planner", "run.set_budget", "run.sync_base"]);
const FAILED_STEP = /^step_failed:[^:]+:(.+)#(\d+)(?:\/(.+))?$/;
type Run = { rev?: unknown; status?: string; planner?: string; orchestrator?: { state?: string } };
type Step = { stepId?: string; attempt?: number; branch?: string; status?: string };

/** Whether what the item offered the action for is still so. */
function stillOffered(itemId: string, action: Action, run: Run, steps: Step[]): boolean {
  if (action.op === "step.retry" || action.op === "step.skip") {
    const named = FAILED_STEP.exec(itemId);
    if (!named) return false;
    const [, stepId, attempt, branch] = named;
    const rows = steps.filter(s => s.stepId === stepId && (s.branch || undefined) === branch);
    return rows.some(s => s.attempt === Number(attempt) && s.status === "failed") && !rows.some(s => (s.attempt ?? 0) > Number(attempt));
  }
  if (action.op === "run.retry_orchestrator") return run.orchestrator?.state === "blocked";
  if (action.op === "run.set_planner") return run.planner !== action.params.planner;
  return !["done", "failed", "stopped"].includes(run.status ?? "");
}

/**
 * An attention action carries the run's revision as last published, which trails the service by up to one pass of
 * its pump (opening a run alone moves the revision), so the first press would be refused. This reads the run just
 * before sending and takes its revision. When what the item offered has moved on, or the run cannot be read, the
 * action is sent as offered and the service refuses it if it is stale.
 */
export async function freshRunAction(itemId: string, action: Action, call: (op: string, params: Record<string, unknown>) => Promise<unknown>): Promise<Action> {
  const { id, expect_rev } = action.params;
  if (!RUN_REV_OPS.has(action.op) || typeof id !== "string" || typeof expect_rev !== "number") return action;
  let read: { run?: Run; steps?: Step[] } | null;
  try { read = await call("run.get", { id }) as typeof read; }
  catch { return action; }
  const rev = read?.run?.rev;
  if (typeof rev !== "number" || !stillOffered(itemId, action, read!.run!, read!.steps ?? [])) return action;
  return { ...action, params: { ...action.params, expect_rev: rev } };
}
