// Cross-run reads for a resolved run participant (ADR 0011 amendment / ADR 0029).
// Participation comes from stored rows only. Tree, project and global messaging
// rules that deny the run_peer route narrow the read the same way they narrow
// the message route. Writes stay on the run grant and the person.
import type { Ctx } from "../types";
import { taskDatabase } from "../tasks/store";
import { effectivePolicy } from "../messaging/policy";
import { isTop, rootOf } from "../messaging/participants";
import type { Rule } from "../messaging/types";
import {
  getRun,
  rootRunId,
  runByOrchestratorTaskIfPresent,
  stepByTaskIfPresent,
  workflowSchemaPresent,
} from "./store";

/** Read-only run and workflow operations. `run show` is `run.get`. */
export const RUN_READ_OPS = ["run.get", "run.list", "workflow.list", "workflow.validate"] as const;

export function isRunReadOp(name: string): boolean {
  return (RUN_READ_OPS as readonly string[]).includes(name);
}

const TERMINAL = new Set(["done", "failed", "stopped"]);

export interface RunParticipant {
  taskId: string;
  /** The participant's own run (a step's run, or the run they orchestrate). */
  runId: string;
}

function runIsLive(ctx: Ctx, runId: string): boolean {
  const row = taskDatabase(ctx).query<{ status: string }, [string]>(
    "SELECT status FROM workflow_runs WHERE id = ?",
  ).get(runId);
  return !!row && !TERMINAL.has(row.status);
}

/** Live turn whose task is the orchestrator, without creating the workflow schema. */
function orchestratorRunId(ctx: Ctx, taskId: string): string | null {
  const turns = taskDatabase(ctx).query(
    "SELECT 1 AS ok FROM sqlite_master WHERE type = 'table' AND name = 'workflow_turns'",
  ).get();
  if (!turns) return null;
  const row = taskDatabase(ctx).query<{ run_id: string }, [string]>(
    "SELECT run_id FROM workflow_turns WHERE task_id = ? AND status IN ('starting', 'running') LIMIT 1",
  ).get(taskId);
  if (!row || !runIsLive(ctx, row.run_id)) return null;
  return row.run_id;
}

/**
 * The live run `taskId` participates in, or null. A step row or the run's
 * orchestrator task (column or live turn) counts. A terminal run does not.
 * Fail closed when the workflow tables are absent.
 */
export function runParticipant(ctx: Ctx, taskId: string): RunParticipant | null {
  if (!taskId || !workflowSchemaPresent(ctx)) return null;
  const step = stepByTaskIfPresent(ctx, taskId);
  if (step && runIsLive(ctx, step.runId)) return { taskId, runId: step.runId };
  const owned = runByOrchestratorTaskIfPresent(ctx, taskId);
  if (owned && !TERMINAL.has(owned.status)) return { taskId, runId: owned.id };
  const turnRun = orchestratorRunId(ctx, taskId);
  if (turnRun) return { taskId, runId: turnRun };
  return null;
}

/**
 * Whether the run_peer route is open for this task. First matching messaging
 * rule wins, in tree → project → global → default order. Rules that only
 * constrain a message (kind, repo, executor, grant) do not decide reads.
 */
export function crossRunReadsOpen(ctx: Ctx, taskId: string): boolean {
  const from = `task:${taskId}`;
  const { rules } = effectivePolicy(ctx, { root: rootOf(ctx, from) });
  const position = isTop(ctx, from) ? "top" : "child";
  const matches = (rule: Rule): boolean => {
    if (rule.kinds || rule.repo || rule.executor || rule.grant) return false;
    if (rule.from_kind && rule.from_kind !== "any" && rule.from_kind !== "launched") return false;
    if (rule.to_kind && rule.to_kind !== "any" && rule.to_kind !== "launched") return false;
    if (rule.from_position && rule.from_position !== "any" && rule.from_position !== position) return false;
    if (!rule.relation || rule.relation === "any") return true;
    return rule.relation.includes("run_peer");
  };
  const rule = rules.find(matches);
  return !!rule && rule.effect === "allow";
}

/** True when `targetRunId` exists and this participant may read it. */
export function mayReadRun(ctx: Ctx, reader: RunParticipant, targetRunId: string): boolean {
  if (!getRun(ctx, targetRunId)) return false;
  if (rootRunId(ctx, targetRunId) === rootRunId(ctx, reader.runId)) return true;
  return crossRunReadsOpen(ctx, reader.taskId);
}
