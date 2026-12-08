import { taskDatabase } from "../tasks/store";
import type { Ctx } from "../types";
import { ordinaryVisibility, type OrdinaryVisibility } from "./ordinary-visibility";

/**
 * A run's step task: the `workflowStep` mark, a `workflow_steps` row, a retry of
 * either, or a work-node child of either. Ordinary task lists omit these.
 * The same walk as `isWorkflowExecutorTask` (`src/workflow/step-task.ts`), batched
 * so a list or snapshot does not query once per task. Read-only: missing workflow
 * or work tables mean there are no step rows or parents.
 */
export interface RunStepIndex {
  /** Task ids with a workflowStep mark or a workflow_steps.task_id. */
  direct: ReadonlySet<string>;
  /** Task id to its retryOf id, so a chain is walked without one read per task. */
  retryOf: ReadonlyMap<string, string>;
  /** work_nodes child id to parent id. */
  parentOf: ReadonlyMap<string, string>;
}

type TaskDb = ReturnType<typeof taskDatabase>;

function tableExists(db: TaskDb, name: string): boolean {
  return !!db.query<{ ok: number }, [string]>(
    "SELECT 1 AS ok FROM sqlite_master WHERE type = 'table' AND name = ?",
  ).get(name);
}

function hasColumn(db: TaskDb, table: "workflow_steps" | "work_nodes", column: string): boolean {
  const sql = table === "workflow_steps"
    ? "PRAGMA table_info(workflow_steps)"
    : "PRAGMA table_info(work_nodes)";
  return db.query<{ name: string }, []>(sql).all().some(columnRow => columnRow.name === column);
}

export function loadRunStepIndex(ctx: Ctx): RunStepIndex {
  const db = taskDatabase(ctx);
  const direct = new Set<string>();
  const retryOf = new Map<string, string>();
  if (tableExists(db, "tasks")) {
    const marked = db.query<{ id: string }, []>(
      "SELECT id FROM tasks WHERE json_valid(record) AND json_type(record, '$.workflowStep') = 'true'",
    ).all();
    for (const row of marked) direct.add(row.id);
    const retries = db.query<{ id: string; retry_of: string }, []>(
      "SELECT id, json_extract(record, '$.retryOf') AS retry_of FROM tasks WHERE json_valid(record) AND json_type(record, '$.retryOf') = 'text'",
    ).all();
    for (const row of retries) if (row.retry_of) retryOf.set(row.id, row.retry_of);
  }
  if (tableExists(db, "workflow_steps") && hasColumn(db, "workflow_steps", "task_id")) {
    const steps = db.query<{ task_id: string | null }, []>(
      "SELECT task_id FROM workflow_steps WHERE task_id IS NOT NULL",
    ).all();
    for (const row of steps) if (row.task_id) direct.add(row.task_id);
  }
  const parentOf = new Map<string, string>();
  if (tableExists(db, "work_nodes") && hasColumn(db, "work_nodes", "parent_id")) {
    const links = db.query<{ task_id: string; parent_id: string | null }, []>(
      "SELECT task_id, parent_id FROM work_nodes WHERE parent_id IS NOT NULL",
    ).all();
    for (const row of links) if (row.parent_id) parentOf.set(row.task_id, row.parent_id);
  }
  return { direct, retryOf, parentOf };
}

/** Whether this record is a run step task under `index` (mark, step row, retry, or child). */
export function isRunStepRecord(
  task: { id: string; workflowStep?: boolean; retryOf?: string },
  index: RunStepIndex,
): boolean {
  const seen = new Set<string>();
  const stack: { id: string; workflowStep?: boolean; retryOf?: string }[] = [task];
  while (stack.length) {
    const current = stack.pop()!;
    if (seen.has(current.id)) continue;
    seen.add(current.id);
    if (current.workflowStep || index.direct.has(current.id)) return true;
    const retry = current.retryOf ?? index.retryOf.get(current.id);
    if (retry) stack.push({ id: retry });
    const parent = index.parentOf.get(current.id);
    if (parent) stack.push({ id: parent });
  }
  return false;
}

/** Project a stored record into {@link ordinaryVisibility}. Not a second decision. */
export function ordinaryVisibilityOfRecord(
  task: { id: string; kind?: string | null; workflowStep?: boolean; retryOf?: string },
  index: RunStepIndex,
): OrdinaryVisibility {
  return ordinaryVisibility({ kind: task.kind, runStep: isRunStepRecord(task, index) });
}
