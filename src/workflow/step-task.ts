import { readTask } from "../tasks/store";
import type { TaskRecord } from "../tasks/types";
import type { Ctx } from "../types";

/**
 * Whether a task was started for a workflow's executor step or fan-out branch
 * (itself, or the task it retries). Planner turns (`orch:` requests) are not.
 * Such a task always launches headless, whatever the strategy or runner default.
 */
export function startedForStep(ctx: Ctx, taskId: string): boolean {
  const seen = new Set<string>();
  for (let id: string | undefined = taskId; id && !seen.has(id);) {
    seen.add(id);
    const task: TaskRecord | null = readTask(ctx, id);
    if (task?.requestId?.startsWith("wf:")) return true;
    id = task?.retryOf;
  }
  return false;
}
