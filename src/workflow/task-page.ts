import { list as listTaskRecords, type ListOptions } from "../core/tasks";
import type { TaskRecord } from "../tasks/types";
import type { Ctx } from "../types";
import { ordinaryVisibilityOfRecord, loadRunStepIndex } from "./ordinary-list";
import { ordinaryVisibility } from "./ordinary-visibility";

/**
 * Newest-first task page with engine-owned and, unless opted in, run-step rows
 * removed before the limit. A page of hidden rows must not hide an older ordinary task.
 */
export function pageVisibleTasks(ctx: Ctx, options: ListOptions & { includeRunSteps?: boolean } = {}): { tasks: TaskRecord[]; next: string | null } {
  const requested = options.limit ?? 20;
  const { includeRunSteps, ...rest } = options;
  const index = includeRunSteps ? null : loadRunStepIndex(ctx);
  const keep = (task: TaskRecord) => {
    if (ordinaryVisibility({ kind: task.kind }) === "engine-owned") return false;
    return !index || ordinaryVisibilityOfRecord(task, index) === "ordinary";
  };
  if (!Number.isFinite(requested)) {
    return { tasks: listTaskRecords(ctx, { ...rest, limit: Infinity }).filter(keep), next: null };
  }
  const visible: TaskRecord[] = [];
  let cursor = rest.before;
  while (visible.length <= requested) {
    const batch = listTaskRecords(ctx, {
      ...rest,
      limit: Math.max(21, requested + 1 - visible.length + 20),
      before: cursor,
    });
    if (!batch.length) break;
    const last = batch[batch.length - 1]!.id;
    if (cursor === last) break;
    for (const task of batch) {
      if (keep(task)) visible.push(task);
      if (visible.length > requested) break;
    }
    cursor = last;
    if (visible.length > requested) break;
  }
  return {
    tasks: visible.slice(0, requested),
    next: visible.length > requested ? visible[requested - 1]!.id : null,
  };
}
