// Cross-run reads for a resolved run participant (ADR 0011 amendment / ADR 0029).
// Participation comes from stored rows only. A foreign run is readable only when
// run_peer is allowed by the reader's messaging policy and by the policy
// messaging would select for the destination: its tree, otherwise the project
// of that tree's root task, then global rules and the default. Writes stay on
// the run grant and the person.
import { readFileSync, statSync } from "node:fs";
import { dirname, resolve } from "node:path";
import type { Ctx } from "../types";
import { repoKey } from "../config/hosts";
import { projectKey } from "../config/project-strategies";
import { registeredRepo, repoFor } from "../core/repos";
import { readTask, taskDatabase } from "../tasks/store";
import { effectivePolicy } from "../messaging/policy";
import { isTop, rootOf, taskOf } from "../messaging/participants";
import type { Rule } from "../messaging/types";
import {
  getRun,
  rootRunId,
  runByOrchestratorTaskIfPresent,
  stepByTaskIfPresent,
  stepsOfRun,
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

function readText(path: string): string | undefined {
  try {
    const info = statSync(path);
    if (!info.isFile() || info.size > 1_000_000) return undefined;
    return readFileSync(path, "utf8");
  } catch { return undefined; }
}

/** `.git` directory for `path`, walking up as `git rev-parse` does, or undefined. */
function gitDirOf(path: string): string | undefined {
  let dir = path;
  for (let i = 0; i < 32; i++) {
    const dot = resolve(dir, ".git");
    try {
      const info = statSync(dot);
      if (info.isDirectory()) return dot;
      if (info.isFile()) {
        const text = readText(dot);
        const match = /^gitdir:\s*(.+)\s*$/m.exec(text ?? "");
        if (!match?.[1]) return undefined;
        return resolve(dir, match[1].trim());
      }
    } catch { /* Not this directory. */ }
    const parent = dirname(dir);
    if (parent === dir) return undefined;
    dir = parent;
  }
  return undefined;
}

function commonGitDir(gitDir: string): string {
  const text = readText(resolve(gitDir, "commondir"));
  if (!text?.trim()) return gitDir;
  return resolve(gitDir, text.trim());
}

function originUrl(gitDir: string): string | undefined {
  const config = readText(resolve(gitDir, "config"));
  if (!config) return undefined;
  const section = /\[remote "origin"\]([\s\S]*?)(?:\n\[|$)/.exec(config);
  const url = /^\s*url\s*=\s*(\S+)/m.exec(section?.[1] ?? "");
  return url?.[1];
}

/**
 * Project-policy key for a repository path. A stored task `repo.key` wins
 * elsewhere. Otherwise this is the origin key `project.messaging.set` stores
 * for the path, or the local key when the path has no supported origin.
 */
function projectKeyForPath(ctx: Ctx, path: string | undefined): string | undefined {
  if (!path) return undefined;
  const registered = registeredRepo(ctx, path);
  if (registered && projectKey(registered.key)) return registered.key;
  const gitDir = gitDirOf(path);
  if (gitDir) {
    const common = commonGitDir(gitDir);
    const key = repoKey(originUrl(common) ?? "");
    if (key && projectKey(key)) return key;
    const local = repoFor(ctx, dirname(common)).key;
    if (projectKey(local)) return local;
  }
  const local = repoFor(ctx, path).key;
  return projectKey(local) ? local : undefined;
}

/**
 * Tree root plus the project key. Engine-created workflow roots store the
 * repository on the run and on `brief.repo`, and leave `repo.key` unset.
 * A run with no root or step yet still has the repository on the run row.
 */
function policyScope(ctx: Ctx, taskId: string | undefined, runRepo: string | undefined): { root?: string; repo?: string } {
  const root = taskId ? rootOf(ctx, `task:${taskId}`) : undefined;
  const rootId = root ? taskOf(root) : null;
  const rootTask = rootId ? readTask(ctx, rootId) : null;
  const repo = rootTask?.repo?.key
    ?? projectKeyForPath(ctx, runRepo)
    ?? projectKeyForPath(ctx, rootTask?.brief.repo);
  return { ...(root ? { root } : {}), ...(repo ? { repo } : {}) };
}

/** Whether the reader's own tree, project and global rules leave run_peer open. */
export function crossRunReadsOpen(ctx: Ctx, taskId: string): boolean {
  const own = runParticipant(ctx, taskId);
  const runRepo = own ? getRun(ctx, own.runId)?.repo : undefined;
  return runPeerAllowed(ctx, taskId, policyScope(ctx, taskId, runRepo));
}

/**
 * Policy scope for a destination run. The root task's tree rules still apply.
 * Its project key is the root's stored identity, otherwise the run's repository.
 */
function destinationPolicyScope(ctx: Ctx, runId: string): { root?: string; repo?: string } {
  const run = getRun(ctx, runId);
  if (!run) return {};
  const taskId = run.rootTaskId
    ?? run.orchestratorTaskId
    ?? stepsOfRun(ctx, runId).find(step => step.taskId)?.taskId;
  return policyScope(ctx, taskId, run.repo);
}

/** True when `targetRunId` exists and this participant may read it. */
export function mayReadRun(ctx: Ctx, reader: RunParticipant, targetRunId: string): boolean {
  if (!getRun(ctx, targetRunId)) return false;
  if (rootRunId(ctx, targetRunId) === rootRunId(ctx, reader.runId)) return true;
  if (!crossRunReadsOpen(ctx, reader.taskId)) return false;
  return runPeerAllowed(ctx, reader.taskId, destinationPolicyScope(ctx, targetRunId));
}
