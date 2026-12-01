import { getWork } from "../dispatch/work";
import { readTask } from "../tasks/store";
import type { Ctx } from "../types";
import { stepByTaskIfPresent } from "./store";

/**
 * Whether a task is a workflow's executor task: one the engine delegated for a step or
 * fan-out branch, a child it delegated, or a retry of either. Such a task always launches
 * headless, whatever the strategy or runner default. Planner turns are not.
 *
 * Only the engine's own records qualify, because a caller chooses its `request_id`: the
 * `workflowStep` mark, or, for a task stored by an older version, the step row that holds it.
 */
export function isWorkflowExecutorTask(ctx: Ctx, taskId: string): boolean {
  const seen = new Set<string>(), pending = [taskId];
  while (pending.length) {
    const id = pending.pop()!;
    if (seen.has(id)) continue;
    seen.add(id);
    const task = readTask(ctx, id);
    if (!task || task.kind === "orchestrate" || task.kind === "workflow-root") continue;
    if (task.workflowStep || stepByTaskIfPresent(ctx, id)) return true;
    const parent = getWork(ctx, id)?.parentId;
    if (task.retryOf) pending.push(task.retryOf);
    if (parent) pending.push(parent);
  }
  return false;
}
