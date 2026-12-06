// Cross-run reads for a resolved run participant (ADR 0011 amendment / ADR 0029).
// Participation comes from stored rows only. A foreign run is readable only when
// both runs have a project key recorded at creation and run_peer is allowed by
// the reader's messaging policy and by the destination run's tree or that stored
// project. Unresolved identity fails closed. The read does not probe a checkout.
// Writes stay on the run grant and the person.
import type { Ctx } from "../types";
import { taskDatabase } from "../tasks/store";
import { CoreError } from "../core/errors";
import { projectKey } from "../config/project-strategies";
import { effectivePolicy } from "../messaging/policy";
import { isTop, rootOf } from "../messaging/participants";
import type { Rule } from "../messaging/types";
import {
  getRun,
  rootRunId,
  runByOrchestratorTaskIfPresent,
  stepByTaskIfPresent,
  stepsOfRun,
  workflowSchemaPresent,
  type RunRow,
} from "./store";

/** Hint on a cross-run denial when the reader or destination has no verified project key. */
export const UNRESOLVED_PROJECT_REASON = "Cross-run read denied: project identity is unresolved";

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
 * Whether run_peer is allowed under one messaging policy. First matching rule
 * wins, in tree → project → global → default order. Rules that only constrain
 * a message (kind, repo, executor, grant) do not decide reads.
 */
function runPeerAllowed(ctx: Ctx, taskId: string, scope: { root?: string; repo?: string }): boolean {
  const from = `task:${taskId}`;
  const { rules } = effectivePolicy(ctx, {
    ...(scope.root ? { root: scope.root } : {}),
    ...(scope.repo ? { repo: scope.repo } : {}),
  });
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

/** Verified project key stored on the run, or undefined when it is missing or unresolved. */
export function usableProjectKey(run: RunRow | null | undefined): string | undefined {
  const key = run?.projectKey;
  if (!key || !projectKey(key)) return undefined;
  return key;
}

function scopeOf(ctx: Ctx, taskId: string | undefined, repo: string): { root?: string; repo: string } {
  const root = taskId ? rootOf(ctx, `task:${taskId}`) : undefined;
  return { ...(root ? { root } : {}), repo };
}

function runTaskId(ctx: Ctx, run: RunRow): string | undefined {
  return run.rootTaskId
    ?? run.orchestratorTaskId
    ?? stepsOfRun(ctx, run.id).find(step => step.taskId)?.taskId;
}

/** Whether the reader's stored project, tree and global rules leave run_peer open. */
export function crossRunReadsOpen(ctx: Ctx, taskId: string): boolean {
  const own = runParticipant(ctx, taskId);
  if (!own) return false;
  const key = usableProjectKey(getRun(ctx, own.runId));
  if (!key) return false;
  return runPeerAllowed(ctx, taskId, scopeOf(ctx, taskId, key));
}

/**
 * Why this participant may not read `targetRunId`, or null when the read is allowed.
 * A missing run and a policy denial share one not-found message. Unresolved project
 * identity uses that same message and adds `UNRESOLVED_PROJECT_REASON`. Own-tree
 * reads stay allowed when the stored key is missing.
 */
export function crossRunReadError(ctx: Ctx, reader: RunParticipant, targetRunId: string): CoreError | null {
  const target = getRun(ctx, targetRunId);
  if (!target) return new CoreError("not_found", `unknown run ${targetRunId}`);
  if (rootRunId(ctx, targetRunId) === rootRunId(ctx, reader.runId)) return null;
  const readerKey = usableProjectKey(getRun(ctx, reader.runId));
  const targetKey = usableProjectKey(target);
  if (!readerKey || !targetKey) {
    return new CoreError("not_found", `unknown run ${targetRunId}`, UNRESOLVED_PROJECT_REASON);
  }
  if (!runPeerAllowed(ctx, reader.taskId, scopeOf(ctx, reader.taskId, readerKey))) {
    return new CoreError("not_found", `unknown run ${targetRunId}`);
  }
  if (!runPeerAllowed(ctx, reader.taskId, scopeOf(ctx, runTaskId(ctx, target), targetKey))) {
    return new CoreError("not_found", `unknown run ${targetRunId}`);
  }
  return null;
}

/** True when `targetRunId` exists and this participant may read it. */
export function mayReadRun(ctx: Ctx, reader: RunParticipant, targetRunId: string): boolean {
  return crossRunReadError(ctx, reader, targetRunId) === null;
}
